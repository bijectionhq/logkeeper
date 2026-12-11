//! Lineage keys: one per fork family, wrapped by KMS and stored in the key home. A fork shares its parent's lineage key
//! and keyrings, so a change to a keyring reaches every member of the family with nothing running.

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::{BootClock, Error, Key32, KeyHome, L_KEY, LeaseClock, Result, custody, leases::Leases};

/// Wraps and unwraps key material under one KMS key; `context` binds the wrapping to what it wraps.
pub trait Kms: Send + Sync {
    fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>>;
    fn unwrap<'a>(&'a self, context: &'a [u8], wrapped: &'a [u8]) -> BoxFuture<'a, Result<Key32>>;
}

/// A fork family: the database at its root names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineageId(pub [u8; 16]);

impl LineageId {
    pub(crate) fn hex(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn path(self) -> String {
        format!("lineage/{}", self.hex())
    }

    /// The create-only marker a destruction writes before deleting the key, so that no create recreates a destroyed
    /// lineage's key. It sits under the key's path, where IAM denies every delete, and is never deleted.
    fn destroyed(self) -> String {
        format!("lineage/{}/destroyed", self.hex())
    }

    fn context(self) -> Vec<u8> {
        [&b"rtdb/keyhome/lineage/v1/"[..], &self.0].concat()
    }
}

pub struct LineageSecrets {
    home: Arc<KeyHome>,
    kms: Arc<dyn Kms>,
    leases: Leases<LineageId, Key32>,
}

impl LineageSecrets {
    pub fn new(home: Arc<KeyHome>, kms: Arc<dyn Kms>) -> Self {
        Self::with_clock(home, kms, Arc::new(BootClock))
    }

    pub fn with_clock(home: Arc<KeyHome>, kms: Arc<dyn Kms>, clock: Arc<dyn LeaseClock>) -> Self {
        Self {
            home,
            kms,
            leases: Leases::new(clock),
        }
    }

    pub(crate) fn home(&self) -> &Arc<KeyHome> {
        &self.home
    }

    /// Creates `lineage`'s key, or keeps the one a concurrent creator stored first; refuses [`Error::Destroyed`] for a
    /// lineage whose destruction has begun, checking the marker before and after its write, a key already stored
    /// included. Every refusal on the marker deletes the key from both buckets before it returns: a destruction that
    /// began while it wrote may have deleted before the write landed, and one that stopped between its marker and its
    /// delete left the key behind, so no refused create leaves a key in either bucket. A key already stored, by this
    /// create's earlier attempt or a concurrent creator, is brought into the secondary before this succeeds.
    pub async fn create(&self, lineage: LineageId) -> Result<()> {
        if let Err(refused) = self.require_live(lineage).await {
            return self.refuse(lineage, refused).await;
        }
        if self.home.settle(&lineage.path()).await?.is_none() {
            let key = Key32::random()?;
            let wrapped = self.kms.wrap(&lineage.context(), &key).await?;
            match self.home.write(&lineage.path(), None, &wrapped).await {
                Ok(()) => {}
                // A concurrent creator stored its key first, and may have failed to follow it; a destruction may since
                // have deleted it, which the marker check below refuses.
                Err(Error::Conflict) => {
                    self.home.settle(&lineage.path()).await?;
                }
                Err(error) => return Err(error),
            }
        }
        if let Err(refused) = self.require_live(lineage).await {
            return self.refuse(lineage, refused).await;
        }
        Ok(())
    }

    /// Refuses a create with `refused`, first deleting the key of a destroyed lineage from both buckets.
    async fn refuse(&self, lineage: LineageId, refused: Error) -> Result<()> {
        if refused == Error::Destroyed {
            self.home.delete(&lineage.path()).await?;
        }
        Err(refused)
    }

    async fn require_live(&self, lineage: LineageId) -> Result<()> {
        match self.home.read(&lineage.destroyed()).await {
            Ok(None) => Ok(()),
            Ok(Some(_)) | Err(Error::Punctured) => Err(Error::Destroyed),
            Err(error) => Err(error),
        }
    }

    /// `lineage`'s key, unwrapped at most [`L_KEY`] ago on the lease clock; concurrent callers share one unwrap. It
    /// never leaves the crate.
    pub(crate) async fn key(&self, lineage: LineageId) -> Result<Key32> {
        let slot = self.leases.slot(lineage);
        let _guard = slot.lock().await;
        if let Some((key, _)) = slot.live() {
            return Ok(key);
        }
        let started = self.leases.now();
        let Some(stored) = self.home.read(&lineage.path()).await? else {
            self.require_live(lineage).await?;
            return Err(Error::NotFound(lineage.path()));
        };
        // A key a racing create wrote after a destruction's marker is not served while it waits to be deleted.
        self.require_live(lineage).await?;
        let key = self.kms.unwrap(&lineage.context(), &stored.payload).await?;
        slot.store(key.clone(), started + L_KEY)
            .ok_or_else(|| Error::Busy("lineage key lease elapsed during unwrap".into()))?;
        Ok(key)
    }

    /// A secret shared by every database of `lineage`'s family, derived from its lineage key, for keyed hashes such as
    /// row iids. It is underivable once the lineage key is deleted.
    pub async fn lineage_secret(&self, lineage: LineageId) -> Result<Key32> {
        Ok(crate::page::expand(
            b"rtdb/keyhome/lineage-secret/v1",
            self.key(lineage).await?.as_bytes(),
            &[&lineage.0[..]],
        ))
    }

    /// Destroys `lineage`'s key once nothing of the family remains, which crypto-erases every keyring and keyed iid of
    /// the family. It writes the create-only `destroyed` marker first, so the lineage is never created again, then
    /// deletes the key from both buckets by a plain delete: an overwrite would need If-Match on the key, which would
    /// let the disposing role replace a live family's key. A create that read no marker before this wrote it may land
    /// its key after the delete, so the key is read again and deleted again; that create itself refuses and deletes
    /// the key on reading the marker after its write. A repeat is a completed retry.
    pub async fn delete(&self, lineage: LineageId) -> Result<()> {
        let slot = self.leases.slot(lineage);
        let _guard = slot.lock().await;
        slot.clear();
        match self.home.write(&lineage.destroyed(), None, b"").await {
            Ok(()) => {}
            // An earlier attempt, or a concurrent destruction, wrote the marker and may have failed to follow it.
            Err(Error::Conflict) => match self.home.settle(&lineage.destroyed()).await {
                Ok(_) | Err(Error::Punctured) => {}
                Err(error) => return Err(error),
            },
            Err(error) => return Err(error),
        }
        self.home.delete(&lineage.path()).await?;
        if self.home.read(&lineage.path()).await?.is_some() {
            self.home.delete(&lineage.path()).await?;
        }
        Ok(())
    }

    /// Creates `group`'s key, or keeps the one a concurrent creator stored first; refuses [`Error::Punctured`] for a
    /// revoked group. A key already stored is brought into the secondary before this succeeds.
    pub async fn create_custody(
        &self,
        lineage: LineageId,
        origin: [u8; 16],
        group: [u8; 16],
    ) -> Result<()> {
        let path = custody::path(&lineage.hex(), origin, group);
        if self.home().settle(&path).await?.is_some() {
            return Ok(());
        }
        let lineage_key = self.key(lineage).await?;
        let sealed = crate::seal(
            &lineage_key,
            &custody::context(lineage.0, origin, group),
            Key32::random()?.as_bytes(),
        )?;
        match self.home().write(&path, None, &sealed).await {
            Ok(()) => Ok(()),
            Err(Error::Conflict) => self.home().settle(&path).await?.map(drop).ok_or_else(|| {
                Error::Busy(format!("custody key {path} vanished as it was created"))
            }),
            Err(error) => Err(error),
        }
    }

    /// `group`'s key; [`Error::Punctured`] once it was revoked, and `None` where it was never created.
    pub async fn custody_key(
        &self,
        lineage: LineageId,
        origin: [u8; 16],
        group: [u8; 16],
    ) -> Result<Option<Key32>> {
        let Some(stored) = self
            .home()
            .read(&custody::path(&lineage.hex(), origin, group))
            .await?
        else {
            return Ok(None);
        };
        let lineage_key = self.key(lineage).await?;
        let bytes = crate::open(
            &lineage_key,
            &custody::context(lineage.0, origin, group),
            &stored.payload,
        )?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::Corrupt("a custody key is 32 bytes".into()))?;
        Ok(Some(Key32::new(bytes)))
    }

    /// Revokes `group`: its key is overwritten by a tombstone in both buckets. Revoking a revoked group succeeds.
    pub async fn revoke_custody(
        &self,
        lineage: LineageId,
        origin: [u8; 16],
        group: [u8; 16],
    ) -> Result<()> {
        self.home()
            .tombstone(&custody::path(&lineage.hex(), origin, group))
            .await
    }
}

/// A KMS that wraps under a key held in memory, for tests and single-process tools.
pub struct MemoryKms(Key32);

impl MemoryKms {
    pub fn new(key: Key32) -> Self {
        Self(key)
    }
}

impl Kms for MemoryKms {
    fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move { crate::seal(&self.0, context, key.as_bytes()) })
    }

    fn unwrap<'a>(&'a self, context: &'a [u8], wrapped: &'a [u8]) -> BoxFuture<'a, Result<Key32>> {
        Box::pin(async move {
            let bytes = crate::open(&self.0, context, wrapped)?;
            Ok(Key32::new(bytes.try_into().map_err(|_| {
                Error::Corrupt("a wrapped key is not 32 bytes".into())
            })?))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_proto::Bucket;

    use crate::MemoryKeyBucket;

    #[tokio::test]
    async fn the_lineage_secret_is_stable_per_lineage_and_is_not_the_lineage_key() {
        let (a, b): (Arc<dyn Bucket>, Arc<dyn Bucket>) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("d", a, b).await.unwrap());
        let keys = LineageSecrets::new(home, Arc::new(MemoryKms::new(Key32::new([5; 32]))));
        let (one, two) = (LineageId([1; 16]), LineageId([2; 16]));
        keys.create(one).await.unwrap();
        keys.create(two).await.unwrap();
        let secret = keys.lineage_secret(one).await.unwrap();
        assert_eq!(keys.lineage_secret(one).await.unwrap(), secret);
        assert_ne!(keys.lineage_secret(two).await.unwrap(), secret);
        assert_ne!(keys.key(one).await.unwrap(), secret);
    }

    #[tokio::test]
    async fn a_destroyed_lineage_is_deleted_from_both_buckets_and_is_never_created_again() {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("d", a.clone(), b.clone()).await.unwrap());
        let keys = LineageSecrets::new(home, Arc::new(MemoryKms::new(Key32::new([5; 32]))));
        let lineage = LineageId([3; 16]);
        keys.create(lineage).await.unwrap();
        keys.delete(lineage).await.unwrap();
        keys.delete(lineage).await.unwrap();
        let key = format!("keys/d/lineage/{}", lineage.hex());
        for bucket in [&a, &b] {
            assert!(
                !bucket.paths().contains(&key),
                "a plain delete leaves no copy in {}",
                bucket.name()
            );
            assert!(
                bucket.paths().contains(&format!("{key}/destroyed")),
                "the marker stays in {}",
                bucket.name()
            );
        }
        assert!(matches!(keys.create(lineage).await, Err(Error::Destroyed)));
        assert!(matches!(keys.key(lineage).await, Err(Error::Destroyed)));
        assert!(matches!(
            keys.lineage_secret(lineage).await,
            Err(Error::Destroyed)
        ));
        assert!(!a.paths().contains(&key), "a refused create writes no key");
    }

    #[tokio::test]
    async fn a_create_that_finds_the_destroyed_marker_after_its_write_refuses_and_takes_its_key_with_it()
     {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("d", a.clone(), b.clone()).await.unwrap());
        let keys = LineageSecrets::new(
            Arc::clone(&home),
            Arc::new(MemoryKms::new(Key32::new([5; 32]))),
        );
        let lineage = LineageId([4; 16]);
        keys.create(lineage).await.unwrap();
        home.write(&lineage.destroyed(), None, b"").await.unwrap();

        assert!(
            matches!(keys.create(lineage).await, Err(Error::Destroyed)),
            "a stored key does not let a create past the marker"
        );
        assert!(
            matches!(keys.key(lineage).await, Err(Error::Destroyed)),
            "nor is it served"
        );
        let key = format!("keys/d/lineage/{}", lineage.hex());
        for bucket in [&a, &b] {
            assert!(
                !bucket.paths().contains(&key),
                "the refused create deleted the key from {}",
                bucket.name()
            );
        }
    }

    #[tokio::test]
    async fn a_destruction_deletes_a_key_a_racing_create_wrote_after_its_marker() {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("d", a.clone(), b.clone()).await.unwrap());
        let keys = LineageSecrets::new(
            Arc::clone(&home),
            Arc::new(MemoryKms::new(Key32::new([5; 32]))),
        );
        let lineage = LineageId([6; 16]);
        home.write(&lineage.destroyed(), None, b"").await.unwrap();
        home.write(&lineage.path(), None, b"a racing create's key")
            .await
            .unwrap();

        keys.delete(lineage).await.unwrap();
        let key = format!("keys/d/lineage/{}", lineage.hex());
        for bucket in [&a, &b] {
            assert!(
                !bucket.paths().contains(&key),
                "no key is left in {}",
                bucket.name()
            );
        }
    }
}
