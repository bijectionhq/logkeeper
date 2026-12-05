use logkeeper_contract::{ColdImage, Cut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    Clock, DbRef, Ending, FetchedRoot, Head, Heads, HeadVersion, Lsn, Maintenance, Next, NoRoots,
    HeadReads, SegmentReads, Record, ResealFailed, RootFetch, Sealed, SegmentRef, Versioned, WriteError, Writer,
    root_digest,
};

/// A source of handles for one world.
pub trait LogHarness {
    type Log: Heads + HeadReads + SegmentReads + Maintenance + Clock + 'static;

    /// Node `n`'s handle, with no root store (`NoRoots`: every root fetch
    /// fails closed).
    fn node(&self, n: u8) -> Self::Log {
        self.node_with(n, Arc::new(NoRoots))
    }
    /// Node `n`'s handle over `roots`, fixed for the handle's life.
    fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> Self::Log;
    fn outsider(&self) -> Self::Log;
    fn db(&self, n: u128) -> DbRef;
    fn quiet(&self) -> Duration;
    fn key(&self, n: u8) -> [u8; 32];
    fn verifier(&self) -> Arc<dyn logkeeper_contract::IdentityVerifier>;
    /// HEADS-v1, "Equivocation reaches the writer": a second holder of
    /// `segment`'s writer key (the writer `log` holds) gets to every member
    /// first. The writer's next append of at least two records finds each
    /// member holding the same records under the impostor's seals, split
    /// after the first record, so every member refuses the writer's seal
    /// `Equivocated` with the impostor's seal at the batch's `last` as
    /// evidence. Logkeeper's harness steals the key (`Log::writer_signer`,
    /// `testing` feature) for `MemoryKeepers::forge_appends`; the
    /// reference's is `MemoryLogWorld::forge_resign`.
    fn forge_resign(&self, log: &Self::Log, segment: &SegmentRef);
}

pub(super) fn record(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes), [0; 32])
}

/// Shared mutable root store implementing [`RootFetch`].
#[derive(Clone, Default)]
pub(super) struct Roots(Arc<Mutex<Vec<FetchedRoot>>>);

impl Roots {
    pub(super) fn put(&self, root: FetchedRoot) {
        self.0.lock().unwrap().push(root);
    }

    pub(super) fn record_head(&self, db: &DbRef, head: &Head) {
        if let Head::Cold(ColdImage {
            root,
            basis,
            cut: Cut { through, chain, .. },
        }) = head
        {
            self.put(FetchedRoot {
                bytes: root.clone(),
                db: db.clone(),
                through: *through,
                chain: *chain,
                basis: basis.clone(),
            });
        } else if let Head::End {
            root: Some(root),
            end,
            chain,
            basis,
            ..
        } = head
        {
            self.put(FetchedRoot {
                bytes: root.clone(),
                db: db.clone(),
                through: *end,
                chain: *chain,
                basis: basis.clone(),
            });
        }
    }
}

impl RootFetch for Roots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        let guard = self.0.lock().unwrap();
        guard
            .iter()
            .find(|r| r.db == *db && root_digest(&r.bytes) == *digest)
            .or_else(|| guard.iter().find(|r| root_digest(&r.bytes) == *digest))
            .cloned()
    }
}

/// The head and the writer a `Next::Hot` seal installed.
pub(super) fn parts(sealed: Sealed) -> (Versioned<Head>, Box<dyn Writer>) {
    match sealed.into_parts() {
        (head, Some(writer)) => (head, writer),
        (head, None) => panic!("expected a hot seal with a writer, got {head:?}"),
    }
}

/// Seals `db` `Next::Hot` from `version` on `log`: the new head and the only
/// writer of its segment.
pub(super) async fn hot_seal<L: Heads + ?Sized>(
    log: &L,
    db: &DbRef,
    version: HeadVersion,
) -> (Versioned<Head>, Box<dyn Writer>) {
    parts(
        log.seal(db, version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    )
}

/// The writer a successful reseal returned.
pub(super) fn resealed(result: Result<Box<dyn Writer>, ResealFailed>) -> Box<dyn Writer> {
    match result {
        Ok(writer) => writer,
        Err(failed) => panic!("reseal failed: {failed:?}"),
    }
}

/// A reseal refused before any fence: its error, and the writer it handed
/// back (still able to write its segment).
pub(super) fn kept(result: Result<Box<dyn Writer>, ResealFailed>) -> (WriteError, Box<dyn Writer>) {
    match result {
        Err(ResealFailed {
            error,
            writer: Some(writer),
        }) => (error, writer),
        other => panic!("expected a refusal that returns the writer, got {other:?}"),
    }
}

pub(super) fn hot(head: &Versioned<Head>) -> SegmentRef {
    match &head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
        other => panic!("expected a hot head, got {other:?}"),
    }
}

/// Wakes `db` on `log`, appends `records` at 1 and returns the hot head, its
/// writer, its segment and the append.
pub(super) async fn hot_with<L: Heads + ?Sized>(
    log: &L,
    db: &DbRef,
    records: Vec<Record>,
) -> (
    Versioned<Head>,
    Box<dyn Writer>,
    SegmentRef,
    logkeeper_contract::Appended,
) {
    let cold = log.birth(db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (woke, writer) = hot_seal(log, db, cold.version).await;
    let segment = hot(&woke);
    let app = writer.append(Lsn(1), records).await.unwrap();
    (woke, writer, segment, app)
}

pub(super) fn terminal(expected_end: u64, memo: &'static [u8]) -> Next {
    Next::End(Ending::Terminal {
        expected_end: Lsn(expected_end),
        memo: Bytes::from_static(memo),
    })
}
