//! Two unversioned buckets holding the same key objects.
//!
//! - The primary decides every conditional write. The secondary follows by revision: each object carries a revision
//!   that only grows, and the secondary takes a write only over a lower revision, so a slow writer never rolls it back
//!   to a key a later puncture removed.
//! - An operation that succeeds leaves the secondary holding the primary's revision of its path, or a later one. A
//!   write or tombstone follows what it wrote. One that finds its change already made, a keyring update that changes
//!   nothing or a create that finds the object stored, follows what the primary holds (`KeyHome::settle`). So an
//!   operation whose follow failed is not acknowledged, and its retry finishes it, although the primary already holds
//!   its change.
//! - A tombstone overwrites the key material and stays, so a name once retired is never created again. It carries
//!   the highest revision, so no write can follow it into the secondary.
//! - A read prefers the primary and falls back to the secondary only while the primary is unreachable. It never
//!   repairs the secondary, so a valid primary copy is served whatever the secondary holds. A fallback read serves a
//!   revision at or past every one an acknowledged operation wrote, so it never brings back a key whose puncture or
//!   tombstone was acknowledged. Until its retry finishes, an unacknowledged one can still be read there: a key is
//!   destroyed only once the operation destroying it succeeds, or a settle of its path does.
//! - A corrupt secondary copy is replaced by a conditional overwrite, which IAM grants a role only on keyrings, custody
//!   keys and per-segment keys. Elsewhere, a lineage key for one, the repair is refused and stays with an
//!   operator: it is logged and counted as `keyhome_secondary_repair_stuck_total`, and the write that found it fails.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use bytes::{BufMut, Bytes, BytesMut};

use logkeeper_proto::{Bucket, Condition, RegisterError, Tag, Versioning};

use crate::{Error, Result};

/// How many times a key-home write re-reads and retries before refusing [`Error::Busy`]: a keyring write
/// (`Keyrings`), and a secondary copy's repair here. It lives with the home, the lower module, so the keyring
/// names the home and not the other way round (no module cycle, CRATE-GRAPH R8b).
pub(crate) const RETRIES: u32 = 8;

const MAGIC: &[u8; 4] = b"RKH1";
const TOMBSTONE: &[u8; 4] = b"RKX1";
const HEADER: usize = MAGIC.len() + 8;

pub struct KeyHome {
    domain: String,
    prefix: String,
    primary: Arc<dyn Bucket>,
    secondary: Arc<dyn Bucket>,
    /// How many repairs of a corrupt secondary copy the secondary refused.
    stuck_repairs: AtomicU64,
}

/// A key object as read and the evidence required to conditionally replace it.
pub struct StoredKey<'a> {
    home: &'a KeyHome,
    path: String,
    pub(crate) payload: Bytes,
    revision: u64,
    tag: Tag,
    primary: bool,
}

impl StoredKey<'_> {
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

fn envelope(revision: u64, payload: &[u8]) -> Bytes {
    let mut bytes = BytesMut::with_capacity(HEADER + payload.len());
    bytes.put_slice(MAGIC);
    bytes.put_u64(revision);
    bytes.put_slice(payload);
    bytes.freeze()
}

fn tombstone() -> Bytes {
    let mut bytes = BytesMut::with_capacity(HEADER);
    bytes.put_slice(TOMBSTONE);
    bytes.put_u64(u64::MAX);
    bytes.freeze()
}

/// A stored object's revision and payload, or `None` for a tombstone.
fn unwrap_envelope(bytes: &Bytes) -> Result<(u64, Option<Bytes>)> {
    if bytes.len() < HEADER {
        return Err(Error::Corrupt("a key object lacks its envelope".into()));
    }
    let revision = u64::from_be_bytes(bytes[MAGIC.len()..HEADER].try_into().expect("eight bytes"));
    match &bytes[..MAGIC.len()] {
        magic if magic == MAGIC && revision < u64::MAX => {
            Ok((revision, Some(bytes.slice(HEADER..))))
        }
        magic if magic == TOMBSTONE && revision == u64::MAX && bytes.len() == HEADER => {
            Ok((revision, None))
        }
        _ => Err(Error::Corrupt("a key object lacks its envelope".into())),
    }
}

impl KeyHome {
    /// The key home of `domain` over `primary` and `secondary`, two distinct buckets that keep no versions.
    pub async fn open(
        domain: &str,
        primary: Arc<dyn Bucket>,
        secondary: Arc<dyn Bucket>,
    ) -> Result<Self> {
        if !valid_path(domain) || domain.contains('/') {
            return Err(Error::Invalid(format!(
                "the key-home domain {domain:?} is not one path segment"
            )));
        }
        if primary.name() == secondary.name() {
            return Err(Error::Invalid(
                "the key home needs two distinct buckets".into(),
            ));
        }
        for bucket in [&primary, &secondary] {
            match bucket.versioning().await? {
                Versioning::Unversioned => {}
                Versioning::Versioned => return Err(Error::Versioned(bucket.name().to_owned())),
                Versioning::Unknown => {
                    return Err(Error::Invalid(format!(
                        "key-home bucket {} has no unversioned guarantee",
                        bucket.name(),
                    )));
                }
            }
        }
        Ok(Self {
            domain: domain.to_owned(),
            prefix: format!("keys/{domain}/"),
            primary,
            secondary,
            stuck_repairs: AtomicU64::new(0),
        })
    }

    /// The domain, or the cell, whose keys this home keeps.
    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// How many repairs of a corrupt secondary copy the secondary has refused since this home opened.
    pub fn stuck_secondary_repairs(&self) -> u64 {
        self.stuck_repairs.load(Ordering::Relaxed)
    }

    fn path(&self, relative: &str) -> Result<String> {
        if !valid_path(relative) {
            return Err(Error::Invalid(format!("key-home path {relative:?}")));
        }
        Ok(format!("{}{relative}", self.prefix))
    }

    /// The object at `relative`, or [`Error::Punctured`] where a tombstone retired it.
    pub async fn read(&self, relative: &str) -> Result<Option<StoredKey<'_>>> {
        let path = self.path(relative)?;
        let (found, primary) = match self.primary.get(&path).await {
            Ok(found) => (found, true),
            Err(RegisterError::Busy) => (self.secondary.get(&path).await?, false),
            Err(error) => return Err(error.into()),
        };
        let Some((bytes, tag)) = found else {
            return Ok(None);
        };
        match unwrap_envelope(&bytes)? {
            (revision, Some(payload)) => Ok(Some(StoredKey {
                home: self,
                path,
                payload,
                revision,
                tag,
                primary,
            })),
            (_, None) => Err(Error::Punctured),
        }
    }

    /// Brings the secondary up to the primary's copy of `relative`, and returns that copy as [`Self::read`] would: a
    /// tombstone is followed and then refused [`Error::Punctured`]. Success means the secondary holds the primary's
    /// revision, as read here, or a later one. It reads the primary only: while the primary is unreachable nothing can
    /// be confirmed. Where the primary holds nothing it follows nothing and
    /// returns `None`.
    pub async fn settle(&self, relative: &str) -> Result<Option<StoredKey<'_>>> {
        let path = self.path(relative)?;
        let Some((bytes, tag)) = self.primary.get(&path).await? else {
            return Ok(None);
        };
        let (revision, payload) = unwrap_envelope(&bytes)?;
        self.follow(&path, revision, bytes).await?;
        match payload {
            Some(payload) => Ok(Some(StoredKey {
                home: self,
                path,
                payload,
                revision,
                tag,
                primary: true,
            })),
            None => Err(Error::Punctured),
        }
    }

    /// Brings the secondary up to `stored`, which [`Self::read`] returned for `relative`, where the caller acknowledges
    /// that state without writing it. Only the primary's revision confirms anything, so a copy the secondary served is
    /// settled from the primary instead ([`Self::settle`]).
    pub(crate) async fn follow_stored(&self, relative: &str, stored: &StoredKey<'_>) -> Result<()> {
        if !stored.primary {
            return self.settle(relative).await.map(drop);
        }
        self.follow(
            &self.path(relative)?,
            stored.revision,
            envelope(stored.revision, &stored.payload),
        )
        .await
    }

    /// Writes `payload` over `current` (`None`: only where nothing is stored), in both buckets: success means the
    /// secondary holds this revision or a later one. A write that loses to a tombstone refuses [`Error::Punctured`].
    /// One that fails after the primary took it leaves the change there: whoever retries finds it made, and settles it
    /// with [`Self::settle`] rather than writing it again. `current` must be from this object's primary copy.
    /// A secondary copy may lag and its tag belongs to the secondary, so it is refused [`Error::Unavailable`].
    pub async fn write(
        &self,
        relative: &str,
        current: Option<&StoredKey<'_>>,
        payload: &[u8],
    ) -> Result<()> {
        let path = self.path(relative)?;
        if current.is_some_and(|current| !std::ptr::eq(self, current.home) || current.path != path)
        {
            return Err(Error::Invalid(
                "key revision belongs to another object".into(),
            ));
        }
        if current.is_some_and(|current| !current.primary) {
            return Err(Error::Unavailable(format!(
                "{path} was read from the secondary, which decides no write"
            )));
        }
        let revision = current.map_or(1, |current| current.revision + 1);
        if revision == u64::MAX {
            return Err(Error::Invalid("key revision exhausted".into()));
        }
        let condition = match current {
            None => Condition::Absent,
            Some(current) => Condition::Matches(current.tag.clone()),
        };
        let bytes = envelope(revision, payload);
        match self.primary.put_if(&path, bytes.clone(), condition).await {
            Ok(_) => {}
            Err(RegisterError::Lost) => {
                self.read(relative).await?;
                return Err(Error::Conflict);
            }
            Err(error) => return Err(error.into()),
        }
        self.follow(&path, revision, bytes)
            .await
            .map_err(after_primary)
    }

    /// Brings the secondary up to `revision`, unless it already holds that revision or a later one.
    async fn follow(&self, path: &str, revision: u64, bytes: Bytes) -> Result<()> {
        for _ in 0..RETRIES {
            let (condition, corrupt) = match self.secondary.get(path).await? {
                None => (Condition::Absent, false),
                Some((held, tag)) => match unwrap_envelope(&held) {
                    Ok((held, _)) if held >= revision => return Ok(()),
                    Ok(_) => (Condition::Matches(tag), false),
                    // A corrupt secondary copy is replaced rather than trusted.
                    Err(_) => (Condition::Matches(tag), true),
                },
            };
            match self.secondary.put_if(path, bytes.clone(), condition).await {
                Ok(_) => return Ok(()),
                Err(RegisterError::Lost) => continue,
                Err(error) => {
                    let error = Error::from(error);
                    if corrupt {
                        self.stuck_repairs.fetch_add(1, Ordering::Relaxed);
                        tracing::error!(metric = "keyhome_secondary_repair_stuck_total", path, %error,
                            "The secondary key-home bucket refused the repair of its corrupt copy; an operator must replace it");
                    }
                    return Err(error);
                }
            }
        }
        Err(Error::Busy(format!(
            "the secondary key-home bucket kept changing under {path}"
        )))
    }

    /// The paths, relative to the home and under `relative_prefix`, of the objects the primary holds there (the
    /// secondary while the primary is unreachable), tombstones included. Lists that prefix only.
    pub async fn list(&self, relative_prefix: &str) -> Result<Vec<String>> {
        let relative = relative_prefix.strip_suffix('/').ok_or_else(|| {
            Error::Invalid(format!(
                "key-home prefix {relative_prefix:?} requires a trailing slash"
            ))
        })?;
        let prefix = format!("{}/", self.path(relative)?);
        let paths = match self.primary.list(&prefix).await {
            Ok(paths) => paths,
            Err(RegisterError::Busy) => self.secondary.list(&prefix).await?,
            Err(error) => return Err(error.into()),
        };
        Ok(paths
            .into_iter()
            .filter_map(|path| path.strip_prefix(&self.prefix).map(str::to_owned))
            .collect())
    }

    /// Destroys `relative` in both buckets by a plain delete, primary first; a missing object is destroyed already.
    /// Unlike a tombstone it leaves nothing that keeps the name from being created again, so its caller guards that.
    pub(crate) async fn delete(&self, relative: &str) -> Result<()> {
        let path = self.path(relative)?;
        self.primary.delete(&path).await?;
        self.secondary
            .delete(&path)
            .await
            .map_err(|error| after_primary(error.into()))
    }

    /// Retires `relative` in both buckets: its key material is overwritten, and no later write or create succeeds.
    /// Retiring a retired object succeeds once the secondary holds the tombstone too, so a retry finishes a retirement
    /// whose follow failed.
    pub async fn tombstone(&self, relative: &str) -> Result<()> {
        let path = self.path(relative)?;
        for _ in 0..RETRIES {
            let condition = match self.primary.get(&path).await? {
                None => Condition::Absent,
                Some((held, tag)) => match unwrap_envelope(&held) {
                    Ok((_, None)) => {
                        return self
                            .follow(&path, u64::MAX, tombstone())
                            .await
                            .map_err(after_primary);
                    }
                    _ => Condition::Matches(tag),
                },
            };
            match self.primary.put_if(&path, tombstone(), condition).await {
                Ok(_) => {
                    return self
                        .follow(&path, u64::MAX, tombstone())
                        .await
                        .map_err(after_primary);
                }
                Err(RegisterError::Lost) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::Busy(format!(
            "{path} kept changing while it was retired"
        )))
    }
}

// A bucket refusal at the replica can be definite while the custody write is
// incomplete. The caller must settle from the primary after a partial effect.
fn after_primary(error: Error) -> Error {
    Error::Unavailable(format!(
        "primary changed before replica settlement: {error}"
    ))
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0']) && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemoryKeyBucket, bucket::FlakyBucket};
    use logkeeper_proto::Objects;

    #[tokio::test]
    async fn the_key_home_requires_two_distinct_unversioned_buckets() {
        let versioned: Arc<dyn Bucket> =
            Arc::new(MemoryKeyBucket::with_versioning("b", Versioning::Versioned));
        let unknown: Arc<dyn Bucket> = Arc::new(MemoryKeyBucket::with_versioning(
            "unknown",
            Versioning::Unknown,
        ));
        let plain: Arc<dyn Bucket> = Arc::new(MemoryKeyBucket::new("a"));
        assert!(
            matches!(KeyHome::open("d", Arc::clone(&plain), versioned).await, Err(Error::Versioned(name)) if name == "b")
        );
        assert!(matches!(
            KeyHome::open("d", Arc::clone(&plain), unknown).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            KeyHome::open("d", Arc::clone(&plain), Arc::clone(&plain)).await,
            Err(Error::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn a_write_reaches_both_buckets_and_a_stale_writer_never_rolls_the_secondary_back() {
        let (primary, secondary) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = KeyHome::open("d", primary.clone(), secondary.clone())
            .await
            .unwrap();
        home.write("k", None, b"one").await.unwrap();
        let first = home.read("k").await.unwrap().unwrap();
        assert!(matches!(
            home.write("other", Some(&first), b"wrong path").await,
            Err(Error::Invalid(_))
        ));
        home.write("k", Some(&first), b"two").await.unwrap();
        assert_eq!(secondary.paths(), ["keys/d/k"]);
        home.follow("keys/d/k", first.revision, envelope(first.revision, b"one"))
            .await
            .unwrap();
        let (held, _) = secondary.get("keys/d/k").await.unwrap().unwrap();
        assert_eq!(
            &unwrap_envelope(&held).unwrap().1.unwrap()[..],
            b"two",
            "the later revision stays"
        );
        assert!(matches!(
            home.write("k", Some(&first), b"stale").await,
            Err(Error::Conflict)
        ));
    }

    /// A secondary that refuses every overwrite, as IAM refuses If-Match outside the paths it grants it on.
    struct NoOverwrite(MemoryKeyBucket);

    impl Objects for NoOverwrite {
        fn get<'a>(
            &'a self,
            path: &'a str,
        ) -> futures::future::BoxFuture<'a, std::result::Result<Option<(Bytes, Tag)>, RegisterError>>
        {
            self.0.get(path)
        }
        fn put_if<'a>(
            &'a self,
            path: &'a str,
            bytes: Bytes,
            condition: Condition,
        ) -> futures::future::BoxFuture<'a, std::result::Result<Tag, RegisterError>> {
            match condition {
                Condition::Matches(_) => {
                    Box::pin(async { Err(RegisterError::Failed("AccessDenied".into())) })
                }
                condition => self.0.put_if(path, bytes, condition),
            }
        }
    }

    impl Bucket for NoOverwrite {
        fn name(&self) -> &str {
            self.0.name()
        }
        fn versioning(
            &self,
        ) -> futures::future::BoxFuture<'_, std::result::Result<Versioning, RegisterError>>
        {
            self.0.versioning()
        }
        fn delete<'a>(
            &'a self,
            path: &'a str,
        ) -> futures::future::BoxFuture<'a, std::result::Result<(), RegisterError>> {
            self.0.delete(path)
        }

        fn list<'a>(
            &'a self,
            prefix: &'a str,
        ) -> futures::future::BoxFuture<'a, std::result::Result<Vec<String>, RegisterError>>
        {
            self.0.list(prefix)
        }
    }

    #[tokio::test]
    async fn a_refused_repair_of_a_corrupt_secondary_is_counted_and_the_valid_primary_is_still_read()
     {
        let primary = Arc::new(MemoryKeyBucket::new("a"));
        let secondary = Arc::new(NoOverwrite(MemoryKeyBucket::new("b")));
        secondary
            .0
            .put_if(
                "keys/d/k",
                Bytes::from_static(b"garbage"),
                Condition::Absent,
            )
            .await
            .unwrap();
        let home = KeyHome::open("d", primary.clone(), secondary.clone())
            .await
            .unwrap();
        assert!(
            home.write("k", None, b"key").await.is_err(),
            "the write that finds the corrupt copy is not acknowledged"
        );
        assert_eq!(home.stuck_secondary_repairs(), 1);
        // Process-wide, so other tests may count too: at least this one.
        let read = home
            .read("k")
            .await
            .unwrap()
            .expect("the primary took the write");
        assert_eq!(
            &read.payload[..],
            b"key",
            "a stuck repair never fails a read of the valid primary"
        );
    }

    #[tokio::test]
    async fn a_tombstone_overwrites_the_key_in_both_buckets_and_nothing_writes_over_it() {
        let (primary, secondary) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = KeyHome::open("d", primary.clone(), secondary.clone())
            .await
            .unwrap();
        home.write("k", None, b"key").await.unwrap();
        let live = home.read("k").await.unwrap().unwrap();
        home.tombstone("k").await.unwrap();
        home.tombstone("k").await.unwrap();
        for bucket in [&primary, &secondary] {
            let (held, _) = bucket.get("keys/d/k").await.unwrap().unwrap();
            assert_eq!(held, tombstone(), "{}", bucket.name());
        }
        assert!(matches!(home.read("k").await, Err(Error::Punctured)));
        assert!(matches!(
            home.write("k", None, b"again").await,
            Err(Error::Punctured)
        ));
        assert!(matches!(
            home.write("k", Some(&live), b"again").await,
            Err(Error::Punctured)
        ));
        home.follow(
            "keys/d/k",
            live.revision + 1,
            envelope(live.revision + 1, b"late"),
        )
        .await
        .unwrap();
        assert_eq!(
            secondary.get("keys/d/k").await.unwrap().unwrap().0,
            tombstone(),
            "a late follower cannot revive it"
        );
        home.tombstone("never-written").await.unwrap();
        assert!(matches!(
            home.read("never-written").await,
            Err(Error::Punctured)
        ));
    }

    #[tokio::test]
    async fn an_unknown_key_home_envelope_magic_is_refused() {
        let (primary, secondary) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = KeyHome::open("d", primary.clone(), secondary.clone())
            .await
            .unwrap();
        for (index, magic) in [b"RKH0", b"RKH2", b"RKX2"].into_iter().enumerate() {
            let relative = format!("bad/{index}");
            let mut bad = Vec::with_capacity(HEADER + 4);
            bad.extend_from_slice(magic);
            bad.extend_from_slice(&1u64.to_be_bytes());
            bad.extend_from_slice(b"data");
            primary
                .put_if(
                    &home.path(&relative).unwrap(),
                    Bytes::from(bad),
                    Condition::Absent,
                )
                .await
                .unwrap();
            assert!(
                matches!(home.read(&relative).await, Err(Error::Corrupt(_))),
                "magic {magic:?} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn a_fallback_read_serves_every_acknowledged_write_and_only_the_primary_settles() {
        let (primary, secondary) = (
            Arc::new(FlakyBucket::new("a")),
            Arc::new(FlakyBucket::new("b")),
        );
        let home = KeyHome::open("d", primary.clone(), secondary.clone())
            .await
            .unwrap();
        home.write("k", None, b"one").await.unwrap();
        let first = home.read("k").await.unwrap().unwrap();
        home.write("k", Some(&first), b"two").await.unwrap();
        primary.set_down(true);
        let fallback = home.read("k").await.unwrap().unwrap();
        assert!(!fallback.primary, "the secondary served it");
        assert_eq!(
            &fallback.payload[..],
            b"two",
            "the fallback serves the acknowledged write"
        );
        assert!(
            matches!(home.settle("k").await, Err(Error::Busy(_))),
            "nothing is confirmed without the primary"
        );
        assert!(
            matches!(
                home.follow_stored("k", &fallback).await,
                Err(Error::Unavailable(_))
            ),
            "nor by a copy the secondary served"
        );
        primary.set_down(false);
        assert!(
            matches!(
                home.write("k", Some(&fallback), b"stale").await,
                Err(Error::Unavailable(_))
            ),
            "a copy the secondary served is no base for a write"
        );

        let second = home.read("k").await.unwrap().unwrap();
        secondary.set_refuse_puts(true);
        assert!(
            matches!(
                home.write("k", Some(&second), b"three").await,
                Err(Error::Unavailable(_))
            ),
            "not acknowledged"
        );
        secondary.set_refuse_puts(false);
        primary.set_down(true);
        assert_eq!(
            &home.read("k").await.unwrap().unwrap().payload[..],
            b"two",
            "the unacknowledged write is not there yet"
        );
        primary.set_down(false);
        assert_eq!(
            &home.settle("k").await.unwrap().unwrap().payload[..],
            b"three",
            "a settle follows what the primary holds"
        );
        primary.set_down(true);
        assert_eq!(
            &home.read("k").await.unwrap().unwrap().payload[..],
            b"three",
            "and the fallback serves it from then on"
        );
    }

    #[tokio::test]
    async fn a_retry_of_a_tombstone_whose_follow_failed_retires_the_secondary_copy() {
        let (primary, secondary) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(FlakyBucket::new("b")),
        );
        let home = KeyHome::open("d", primary.clone(), secondary.clone())
            .await
            .unwrap();
        home.write("k", None, b"key").await.unwrap();
        secondary.set_refuse_puts(true);
        assert!(
            matches!(home.tombstone("k").await, Err(Error::Unavailable(_))),
            "not acknowledged"
        );
        assert_eq!(
            primary.get("keys/d/k").await.unwrap().unwrap().0,
            tombstone(),
            "the primary took the tombstone"
        );
        assert_ne!(
            secondary.inner.get("keys/d/k").await.unwrap().unwrap().0,
            tombstone(),
            "the secondary still holds the key"
        );
        assert!(
            matches!(home.settle("k").await, Err(Error::Busy(_))),
            "not settled"
        );
        secondary.set_refuse_puts(false);
        home.tombstone("k").await.unwrap();
        assert_eq!(
            secondary.inner.get("keys/d/k").await.unwrap().unwrap().0,
            tombstone(),
            "the retry retired the secondary copy"
        );
        let puts = secondary.puts();
        home.tombstone("k").await.unwrap();
        assert!(
            matches!(home.settle("k").await, Err(Error::Punctured)),
            "settled, and retired"
        );
        assert_eq!(
            secondary.puts(),
            puts,
            "a retirement both buckets hold writes nothing more"
        );
    }
}
