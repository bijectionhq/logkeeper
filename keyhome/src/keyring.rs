//! Keyrings: one per publication, sealed under its lineage key in the key home.
//!
//! A keyring holds the publication's GGM cover, the successors that replace pages an erase rewrote, and the subtrees
//! it punctured. Every change is a set addition, so writers merge by re-reading: [`Keyrings::update`] applies its
//! change to the state it has just read, never to a copy held across a conflict, and a seed a concurrent puncture
//! removed cannot come back.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use ring::rand::{SecureRandom, SystemRandom};

use crate::{
    Error, Key32, Leaf, LineageId, LineageSecrets, PageKey, Result,
    ggm::{Cover, Subtree},
    home::RETRIES,
};

mod format;
mod rotation;

pub use format::{KEYRING_FORMAT, Keyring, Successor};

/// A keyring's name within its lineage: one path segment.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyringName(String);

impl KeyringName {
    pub fn new(name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        let valid = !name.is_empty()
            && name.len() <= 200
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if valid {
            Ok(Self(name))
        } else {
            Err(Error::Invalid(format!("keyring name {name:?}")))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Keyring {
    /// A keyring with a fresh root seed.
    pub fn new() -> Result<Self> {
        let mut seed = [0; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| Error::Unavailable("no system randomness".into()))?;
        Ok(Self {
            cover: Cover::new(Key32::new(seed)),
            punctures: BTreeSet::new(),
            successors: BTreeMap::new(),
            names: BTreeMap::new(),
        })
    }

    /// `leaf`'s page key, or [`Error::Punctured`].
    pub fn page_key(&self, leaf: Leaf) -> Result<PageKey> {
        Ok(PageKey::derive(&self.cover.leaf(leaf)?, leaf))
    }

    pub fn is_punctured(&self, leaf: Leaf) -> bool {
        rotation::is_punctured(self, leaf)
    }

    pub fn successors(&self, leaf: Leaf) -> impl Iterator<Item = &Successor> {
        rotation::successors(self, leaf)
    }

    /// The successor of `leaf` a reader follows: the one recorded for the nearest of `lineage`, the reading database
    /// first and then its ancestors nearest first. A database outside every successor's scope reads the page itself.
    pub fn successor_for(&self, leaf: Leaf, lineage: &[[u8; 16]]) -> Option<&Successor> {
        rotation::successor_for(self, leaf, lineage)
    }

    pub fn add_successor(&mut self, leaf: Leaf, successor: Successor) -> Result<()> {
        rotation::add_successor(self, leaf, successor)
    }

    /// Records `name` as object `object`'s; refuses [`Error::Invalid`] where the ordinal already names another object.
    pub fn name_object(&mut self, object: u32, name: &str) -> Result<()> {
        Leaf { object, page: 0 }.index()?;
        if name.is_empty() || name.len() > usize::from(u16::MAX) {
            return Err(Error::Invalid("an object name".into()));
        }
        match self.names.get(&object) {
            Some(held) if held != name => {
                Err(Error::Invalid(format!("object {object} is already {held}")))
            }
            Some(_) => Ok(()),
            None => {
                self.names.insert(object, name.to_owned());
                Ok(())
            }
        }
    }

    pub fn object_name(&self, object: u32) -> Option<&str> {
        self.names.get(&object).map(String::as_str)
    }

    /// The ordinal and name of every object the keyring names, in ordinal order.
    pub fn objects(&self) -> impl Iterator<Item = (u32, &str)> {
        self.names
            .iter()
            .map(|(object, name)| (*object, name.as_str()))
    }

    pub fn puncture_page(&mut self, leaf: Leaf) -> Result<()> {
        rotation::puncture(self, Subtree::page(leaf)?)
    }

    /// Punctures every page of `object`, as when the whole object is deleted.
    pub fn puncture_object(&mut self, object: u32) -> Result<()> {
        rotation::puncture(self, Subtree::object(object)?)
    }
}

/// The keyrings of the key home, opened under their lineage keys.
pub struct Keyrings {
    lineages: Arc<LineageSecrets>,
}

fn path(lineage: LineageId, name: &KeyringName) -> String {
    format!("keyrings/{}/{}", lineage.hex(), name.as_str())
}

impl Keyrings {
    pub fn new(lineages: Arc<LineageSecrets>) -> Self {
        Self { lineages }
    }

    async fn seal(
        &self,
        lineage: LineageId,
        name: &KeyringName,
        keyring: &Keyring,
    ) -> Result<Vec<u8>> {
        let key = self.lineages.key(lineage).await?;
        let path = path(lineage, name);
        format::seal(&key, &path, keyring)
    }

    async fn open(
        &self,
        lineage: LineageId,
        name: &KeyringName,
        payload: &[u8],
    ) -> Result<Keyring> {
        let sealed = format::sealed_payload(payload)?;
        let key = self.lineages.key(lineage).await?;
        format::open(&key, &path(lineage, name), sealed)
    }

    /// Stores `keyring` as `name`'s in both buckets, refusing [`Error::Conflict`] where one is already stored and
    /// [`Error::Punctured`] where the name was retired. A conflict confirms nothing about the stored keyring's
    /// secondary copy, which an earlier create may have failed to follow: [`Self::settle`] brings it there.
    pub async fn create(
        &self,
        lineage: LineageId,
        name: &KeyringName,
        keyring: &Keyring,
    ) -> Result<()> {
        let sealed = self.seal(lineage, name, keyring).await?;
        self.lineages
            .home()
            .write(&path(lineage, name), None, &sealed)
            .await
    }

    pub async fn read(&self, lineage: LineageId, name: &KeyringName) -> Result<Option<Keyring>> {
        match self.lineages.home().read(&path(lineage, name)).await? {
            None => Ok(None),
            Some(stored) => Ok(Some(self.open(lineage, name, &stored.payload).await?)),
        }
    }

    /// Applies `change` to `name`'s keyring as freshly read, and writes it by compare-and-swap, re-reading on every
    /// conflict; refuses [`Error::Busy`] after [`RETRIES`] conflicts. Returns the keyring as written. Success means both
    /// buckets hold the change: where it is already made, as when a retry finds the primary holding the puncture an
    /// earlier attempt wrote before its follow failed, nothing is written but the secondary is still brought up to the
    /// primary's revision.
    pub async fn update(
        &self,
        lineage: LineageId,
        name: &KeyringName,
        mut change: impl FnMut(&mut Keyring) -> Result<()>,
    ) -> Result<Keyring> {
        let home = self.lineages.home();
        for attempt in 0..RETRIES {
            let stored = home
                .read(&path(lineage, name))
                .await?
                .ok_or_else(|| Error::NotFound(name.as_str().to_owned()))?;
            let current = self.open(lineage, name, &stored.payload).await?;
            let mut next = current.clone();
            change(&mut next)?;
            if next == current {
                // A GET of the secondary where it already holds this revision; a write where an earlier follow failed.
                home.follow_stored(&path(lineage, name), &stored).await?;
                return Ok(next);
            }
            let sealed = self.seal(lineage, name, &next).await?;
            match home
                .write(&path(lineage, name), Some(&stored), &sealed)
                .await
            {
                Ok(()) => return Ok(next),
                Err(Error::Conflict) => tokio::time::sleep(jitter(attempt)).await,
                Err(error) => return Err(error),
            }
        }
        Err(Error::Busy(format!(
            "keyring {} kept changing",
            name.as_str()
        )))
    }

    /// Retires `name`'s keyring in both buckets, once every object it covers is gone: its seeds are overwritten, and
    /// the name is never created again. Retiring a retired keyring succeeds once the secondary holds the tombstone too.
    pub async fn retire(&self, lineage: LineageId, name: &KeyringName) -> Result<()> {
        self.lineages.home().tombstone(&path(lineage, name)).await
    }

    /// Brings the secondary bucket's copy of `name`'s keyring up to the primary's, and answers once it holds the
    /// primary's revision or a later one. Every revision of a keyring holds every puncture of the revisions before it,
    /// so a puncture read in the keyring before this call is then in both buckets: an erase is complete in the key home
    /// once its punctures are read in the keyring and this succeeds afterwards. It reads no key material.
    ///
    /// It needs the primary: while the primary is unreachable, or the secondary refuses the copy, it refuses
    /// [`Error::Unavailable`] (or [`Error::Busy`] under contention), and the keyring may still be behind in the
    /// secondary. A keyring the key home does not hold refuses [`Error::NotFound`].
    pub async fn settle(&self, lineage: LineageId, name: &KeyringName) -> Result<Settled> {
        match self.lineages.home().settle(&path(lineage, name)).await {
            Ok(Some(_)) => Ok(Settled::Live),
            Ok(None) => Err(Error::NotFound(name.as_str().to_owned())),
            Err(Error::Punctured) => Ok(Settled::Retired),
            Err(error) => Err(error),
        }
    }
}

/// What [`Keyrings::settle`] found both buckets of the key home holding for a keyring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// The secondary holds the primary's revision of the keyring, or a later one: every puncture the primary held is
    /// in both.
    Live,
    /// Both buckets hold the keyring's tombstone: its seeds are gone from both.
    Retired,
}

/// A random wait below `2^attempt` milliseconds, capped at 128.
fn jitter(attempt: u32) -> Duration {
    let mut byte = [0; 2];
    let _ = SystemRandom::new().fill(&mut byte);
    let bound = 1u64 << attempt.min(7);
    Duration::from_millis(u64::from(u16::from_be_bytes(byte)) % bound + 1)
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;

    use super::*;
    use logkeeper_proto::{Bucket, Condition, Objects, RegisterError, Tag, Versioning};

    use crate::{KeyHome, MemoryKeyBucket, MemoryKms, bucket::FlakyBucket};

    const LINEAGE: LineageId = LineageId([4; 16]);

    async fn keyrings(primary: Arc<dyn Bucket>, secondary: Arc<dyn Bucket>) -> Keyrings {
        let home = Arc::new(KeyHome::open("d", primary, secondary).await.unwrap());
        let lineages = Arc::new(LineageSecrets::new(
            home,
            Arc::new(MemoryKms::new(Key32::new([9; 32]))),
        ));
        lineages.create(LINEAGE).await.unwrap();
        Keyrings::new(lineages)
    }

    #[tokio::test]
    async fn a_keyring_round_trips_through_the_key_home_and_a_later_format_is_refused() {
        let rings = keyrings(
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        )
        .await;
        let name = KeyringName::new("pub-1").unwrap();
        let mut keyring = Keyring::new().unwrap();
        keyring
            .add_successor(
                Leaf { object: 0, page: 2 },
                Successor {
                    patch: "p".into(),
                    page: 0,
                    scope: [1; 16],
                    segment: 3,
                },
            )
            .unwrap();
        keyring.puncture_page(Leaf { object: 0, page: 2 }).unwrap();
        keyring.name_object(0, "~objects/a/0").unwrap();
        assert!(
            matches!(
                keyring.name_object(0, "~objects/a/1"),
                Err(Error::Invalid(_))
            ),
            "an ordinal names one object"
        );
        rings.create(LINEAGE, &name, &keyring).await.unwrap();
        assert_eq!(
            rings.read(LINEAGE, &name).await.unwrap(),
            Some(keyring.clone())
        );
        assert_eq!(
            rings
                .read(LINEAGE, &name)
                .await
                .unwrap()
                .unwrap()
                .object_name(0),
            Some("~objects/a/0")
        );
        assert!(matches!(
            rings.create(LINEAGE, &name, &keyring).await,
            Err(Error::Conflict)
        ));
        let mut later = (KEYRING_FORMAT + 1).to_be_bytes().to_vec();
        later.extend([0; 40]);
        assert!(matches!(
            rings.open(LINEAGE, &name, &later).await,
            Err(Error::Unsupported(_))
        ));
        rings.retire(LINEAGE, &name).await.unwrap();
        assert!(matches!(
            rings.read(LINEAGE, &name).await,
            Err(Error::Punctured)
        ));
        assert!(
            matches!(
                rings.create(LINEAGE, &name, &keyring).await,
                Err(Error::Punctured)
            ),
            "a retired name stays retired"
        );
    }

    /// A bucket that runs another writer's whole update just before the first compare-and-swap that replaces a value.
    struct Interleave {
        inner: Arc<MemoryKeyBucket>,
        before: parking_lot::Mutex<Option<BoxFuture<'static, ()>>>,
    }

    impl Objects for Interleave {
        fn get<'a>(
            &'a self,
            path: &'a str,
        ) -> BoxFuture<'a, std::result::Result<Option<(bytes::Bytes, Tag)>, RegisterError>>
        {
            self.inner.get(path)
        }
        fn put_if<'a>(
            &'a self,
            path: &'a str,
            bytes: bytes::Bytes,
            condition: Condition,
        ) -> BoxFuture<'a, std::result::Result<Tag, RegisterError>> {
            Box::pin(async move {
                let before = matches!(condition, Condition::Matches(_))
                    .then(|| self.before.lock().take())
                    .flatten();
                if let Some(before) = before {
                    before.await;
                }
                self.inner.put_if(path, bytes, condition).await
            })
        }
    }

    impl Bucket for Interleave {
        fn name(&self) -> &str {
            self.inner.name()
        }
        fn versioning(&self) -> BoxFuture<'_, std::result::Result<Versioning, RegisterError>> {
            self.inner.versioning()
        }
        fn delete<'a>(
            &'a self,
            path: &'a str,
        ) -> BoxFuture<'a, std::result::Result<(), RegisterError>> {
            self.inner.delete(path)
        }

        fn list<'a>(
            &'a self,
            prefix: &'a str,
        ) -> BoxFuture<'a, std::result::Result<Vec<String>, RegisterError>> {
            self.inner.list(prefix)
        }
    }

    #[tokio::test]
    async fn a_puncture_and_a_concurrent_successor_both_survive_and_the_punctured_seed_never_returns()
     {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let other = Arc::new(keyrings(a.clone(), b.clone()).await);
        let name = KeyringName::new("pub-2").unwrap();
        other
            .create(LINEAGE, &name, &Keyring::new().unwrap())
            .await
            .unwrap();
        let (gone, kept) = (Leaf { object: 1, page: 1 }, Leaf { object: 1, page: 2 });
        let successor = Successor {
            patch: "patch".into(),
            page: 0,
            scope: [2; 16],
            segment: 1,
        };
        let concurrent = {
            let (other, name, successor) = (Arc::clone(&other), name.clone(), successor.clone());
            Box::pin(async move {
                other
                    .update(LINEAGE, &name, |keyring| {
                        keyring.add_successor(kept, successor.clone())
                    })
                    .await
                    .unwrap();
            }) as BoxFuture<'static, ()>
        };
        let interleaved = Arc::new(Interleave {
            inner: a.clone(),
            before: parking_lot::Mutex::new(Some(concurrent)),
        });
        let puncturer = keyrings(interleaved, b.clone()).await;
        puncturer
            .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
            .await
            .unwrap();

        let stored = other.read(LINEAGE, &name).await.unwrap().unwrap();
        assert!(
            stored.is_punctured(gone),
            "the puncture survived the conflict"
        );
        assert_eq!(
            stored.successors(kept).cloned().collect::<Vec<_>>(),
            [successor],
            "the concurrent successor survived"
        );
        other
            .update(LINEAGE, &name, |keyring| {
                keyring.add_successor(
                    kept,
                    Successor {
                        patch: "later".into(),
                        page: 1,
                        scope: [2; 16],
                        segment: 2,
                    },
                )
            })
            .await
            .unwrap();
        assert!(
            other
                .read(LINEAGE, &name)
                .await
                .unwrap()
                .unwrap()
                .is_punctured(gone),
            "a later writer cannot restore the seed"
        );
    }

    async fn held(bucket: &MemoryKeyBucket, key: &str) -> bytes::Bytes {
        bucket.get(key).await.unwrap().unwrap().0
    }

    /// Keyrings over two buckets the test can take out of reach, a keyring `name` created in both, and its object path.
    async fn flaky(
        name: &str,
    ) -> (
        Arc<FlakyBucket>,
        Arc<FlakyBucket>,
        Keyrings,
        KeyringName,
        String,
    ) {
        let (primary, secondary) = (
            Arc::new(FlakyBucket::new("a")),
            Arc::new(FlakyBucket::new("b")),
        );
        let rings = keyrings(primary.clone(), secondary.clone()).await;
        let name = KeyringName::new(name).unwrap();
        rings
            .create(LINEAGE, &name, &Keyring::new().unwrap())
            .await
            .unwrap();
        let key = format!("keys/d/{}", path(LINEAGE, &name));
        (primary, secondary, rings, name, key)
    }

    #[tokio::test]
    async fn a_rerun_of_an_update_whose_follow_failed_brings_the_secondary_up_to_date() {
        let (primary, secondary, rings, name, key) = flaky("pub-3").await;
        let gone = Leaf { object: 2, page: 1 };
        secondary.set_refuse_puts(true);
        assert!(matches!(
            rings
                .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
                .await,
            Err(Error::Unavailable(_))
        ));
        assert!(
            rings
                .read(LINEAGE, &name)
                .await
                .unwrap()
                .unwrap()
                .is_punctured(gone),
            "the primary took the puncture"
        );
        assert_ne!(
            held(&secondary.inner, &key).await,
            held(&primary.inner, &key).await,
            "the secondary missed it"
        );
        secondary.set_refuse_puts(false);

        let rerun = rings
            .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
            .await
            .unwrap();
        assert!(rerun.is_punctured(gone));
        assert_eq!(
            held(&secondary.inner, &key).await,
            held(&primary.inner, &key).await,
            "the rerun found the puncture made and still followed it"
        );
        primary.set_down(true);
        assert!(
            rings
                .read(LINEAGE, &name)
                .await
                .unwrap()
                .unwrap()
                .is_punctured(gone),
            "a fallback read serves the puncture"
        );
    }

    #[tokio::test]
    async fn a_no_op_update_writes_nothing_where_both_buckets_agree_and_acknowledges_nothing_without_the_primary()
     {
        let (primary, secondary, rings, name, _) = flaky("pub-4").await;
        let gone = Leaf { object: 3, page: 0 };
        rings
            .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
            .await
            .unwrap();
        let puts = secondary.puts();
        rings
            .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
            .await
            .unwrap();
        assert_eq!(
            secondary.puts(),
            puts,
            "a no-op update over agreeing buckets reads the secondary and writes nothing"
        );
        primary.set_down(true);
        assert!(
            matches!(
                rings
                    .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
                    .await,
                Err(Error::Unavailable(_))
            ),
            "a no-op update read from the secondary confirms nothing about the primary"
        );
    }

    #[tokio::test]
    async fn a_rerun_of_a_retirement_whose_follow_failed_retires_the_secondary_copy() {
        let (primary, secondary, rings, name, key) = flaky("pub-5").await;
        secondary.set_refuse_puts(true);
        assert!(matches!(
            rings.retire(LINEAGE, &name).await,
            Err(Error::Unavailable(_))
        ));
        assert!(
            matches!(rings.read(LINEAGE, &name).await, Err(Error::Punctured)),
            "the primary took the tombstone"
        );
        assert_ne!(
            held(&secondary.inner, &key).await,
            held(&primary.inner, &key).await,
            "the secondary still holds the seeds"
        );
        assert!(
            matches!(
                rings.settle(LINEAGE, &name).await,
                Err(Error::Unavailable(_))
            ),
            "not settled"
        );
        secondary.set_refuse_puts(false);
        rings.retire(LINEAGE, &name).await.unwrap();
        assert_eq!(
            held(&secondary.inner, &key).await,
            held(&primary.inner, &key).await,
            "the rerun retired the secondary copy"
        );
        assert_eq!(
            rings.settle(LINEAGE, &name).await.unwrap(),
            Settled::Retired
        );
    }

    #[tokio::test]
    async fn settle_answers_only_once_the_secondary_holds_the_primarys_punctures() {
        let (primary, secondary, rings, name, key) = flaky("pub-6").await;
        let gone = Leaf { object: 4, page: 7 };
        secondary.set_refuse_puts(true);
        assert!(
            rings
                .update(LINEAGE, &name, |keyring| keyring.puncture_page(gone))
                .await
                .is_err()
        );
        assert!(
            matches!(
                rings.settle(LINEAGE, &name).await,
                Err(Error::Unavailable(_))
            ),
            "the secondary refuses the copy"
        );
        secondary.set_refuse_puts(false);
        primary.set_down(true);
        assert!(
            matches!(
                rings.settle(LINEAGE, &name).await,
                Err(Error::Unavailable(_))
            ),
            "nothing is confirmed without the primary"
        );
        primary.set_down(false);

        assert_eq!(rings.settle(LINEAGE, &name).await.unwrap(), Settled::Live);
        assert_eq!(
            held(&secondary.inner, &key).await,
            held(&primary.inner, &key).await,
            "settle followed the puncture"
        );
        let puts = secondary.puts();
        assert_eq!(rings.settle(LINEAGE, &name).await.unwrap(), Settled::Live);
        assert_eq!(secondary.puts(), puts, "a settled keyring is only read");
        let missing = KeyringName::new("never-created").unwrap();
        assert!(matches!(
            rings.settle(LINEAGE, &missing).await,
            Err(Error::NotFound(name)) if name == missing.as_str()
        ));
    }
}
