//! Deterministic, seeded fault-injection simulation driving real `Log` clients,
//! real `Segments` keeper state machines (`MemoryKeepers`), fault-injecting
//! head registers (`ChaosRegisters`), and fault-injecting key home
//! (`ChaosSegmentKeys`, backed by real `keyhome::KeyHome` + `keyhome::SegmentKeys`
//! under `--features key-home`, or `MemorySegmentKeys` under default features).
//!
//! Faults & scenarios exercised:
//! - Keeper crashes, restarts with and without single-keeper WAL loss,
//!   asymmetric partitions, artificial delays, beacon drops, negative/positive
//!   clock skews, and two-keeper permanent declared loss.
//! - (a) Head register faults: ambiguous CAS (both write-succeeded-then-errored
//!   and write-failed-then-errored), transient 5xx on GET/PUT, and S3 strong
//!   consistency verification (no stale GETs).
//! - (b) Key-home faults: `K_S` create failing or timing out ambiguously before
//!   Hot CAS, `K_S` delete failing mid-drop (fail-closed + retry), KMS
//!   unavailable (cached KEK keeps serving; uncached refuses), and secondary
//!   key bucket failing (reads fall back to primary; writes/deletes fail closed).
//! - (c) Parked databases: park (`Hot -> Cold`), wake on another node, and
//!   stale writer from before the park resuming.
//! - (d) Fork and reroot bases: `RootBasis::Fork { parent, cap }`,
//!   `RootBasis::Reroot { prev, leaves }`, and `RootBasis::Lost` with
//!   `durable` equal to the birth basis (`Empty` or `Fork`) for never-flushed
//!   databases.
//! - (e) Writer seals (HEADS-v1): clients read seals mid-run and after healing,
//!   and a rogue holder of a writer key sends equivocating seals to keepers.
//! - (f) Keeper hints (SCALE-v1, v1.1): a second, hint-placed cell with
//!   keepers joining, withdrawing, draining, crashing and splitting buckets.
//!
//! Invariants asserted on every seed:
//! 1. Durability: no acknowledged append is lost unless a declared loss names it.
//! 2. Linearizability: fresh reads are linearizable against acknowledged appends
//!    (checked directly and via `conformance::check`).
//! 3. Single writer: at most one writer per segment is ever acknowledged.
//! 4. Checkpoint fidelity: every verified `Checkpoint` matches the exact sealed
//!    ciphertext bytes held by keepers (`chain` and `last_masking`).
//! 5. Drop erasure: every dropped segment's `K_S` is deleted and its records
//!    refuse `Punctured`.
//! 6. Witness monotonicity: each keeper's signed witness time never decreases
//!    (across restarts and negative clock skews), and `Witnessed.time.lo` equals
//!    the minimum answering keeper time.
//! 7. No premature `K_S` deletion: no `K_S` of a segment that ever became head
//!    (including via an ambiguous CAS) is deleted before a verified covering
//!    `Checkpoint` (`through >= E(S)`) exists.
//! 8. Single head per version: an ambiguous CAS never yields two heads (strictly
//!    linearizable `1, 2, ...` version sequence; strong read-after-write GETs).
//! 9. One data key per `K_S` (KEYREUSE-v1): every data key handed to the key
//!    home names one segment only, so an orphan `K_S` decrypts nothing.
//! 10. (H-a) Seal chain (HEADS-v1 H3, H4, H7, H9): every writer seal a client is
//!     handed (`latest_seal`, `seals_after`, `seal_holding`,
//!     `Writer::committed_seal_holding`, a `Committed` checkpoint's seal)
//!     verifies under its segment's writer key with a valid span, consecutive
//!     seals of a page link (`BatchSeal::links_onto`), and no two seals observed
//!     for one segment, nor one of them and an acknowledged batch, equivocate
//!     (`BatchSeal::equivocates`); none of those reads answers `Corrupted`. Only
//!     a segment whose equivocation was injected on purpose (H-b) is exempt.
//! 11. (H-b) Equivocation is refused (HEADS-v1 H1, H2): on one seed in three a
//!     misbehaving holder of a segment writer key, on a raw `KeeperPort`,
//!     re-signs a held batch end with another `previous`, `previous_last` or
//!     `chain`, or appends a batch whose `previous` forks the chain; every keeper
//!     holding the batch refuses it `Equivocated { held: Some(_) }`, the evidence
//!     and the forged seal equivocate, and no keeper's state or WAL changes.
//! 12. (H-c) Exact-batch anchoring (HEADS-v1 H6, H8, H9): at random committed
//!     positions `T` above the trim base, `Writer::committed_seal_holding(T)`,
//!     `seal_holding(T)` and `seals_after(T - 1, 1)` name the exact acknowledged
//!     batch holding `T` (`previous_last`, `last`, `previous`, `chain`).
//! 13. (S-a) Placement under hint churn (SCALE-v1.1 S6, S7): in a second cell
//!     whose keepers join, withdraw, drain (advertised, or behind a stale
//!     `Active` summary), crash and restart between placements, with more than
//!     `MAX_BUCKET_MEMBERS` keepers per zone on one seed in eight so buckets
//!     split mid-seed, no keeper draining at placement holds the placed segment,
//!     none the node read `Draining` is chosen, a quorum of members holds it,
//!     and every member of every placed segment whose hint is live resolves
//!     through a fresh `MemberLookup` (a node that never sampled its bucket).
//! 14. (S-b) Per-operation cost (SCALE-v1 S5), counted by testkit `CountingPort`
//!     and `CountingRegisters`: a hint refresh only GETs (zero LISTs or writes), at
//!     most `NODE_BUCKETS × zones × MAX_BUCKET_READS` after churn and exactly
//!     `NODE_BUCKETS × zones` when repeated, with at most `NODE_BUCKETS ×
//!     MAX_BUCKET_MEMBERS` hints per zone; placement scores at most `2 × zones`
//!     candidates; every witness round, in both cells, sends at most
//!     `2 × (QUORUM + 1)` requests; a member lookup GETs at most
//!     `MEMBER_LOOKUP_READS` per zone, then nothing until the hint's TTL.
//!
//! Each invariant is checked by a named helper whose panic message starts with
//! the seed and the invariant (`seed N: H-a violation — ...`).
//!
//! `LOGKEEPER_CHAOS_SEEDS` (default 64) sets the number of seeds and
//! `LOGKEEPER_CHAOS_FIRST_SEED` (default 0) the first.
//!
//! Run 1,000,000 seeds in release mode with real `keyhome`:
//!   CARGO_INCREMENTAL=0 LOGKEEPER_CHAOS_SEEDS=1000000 \
//!     cargo test --release --locked --features key-home --test chaos_log -- --nocapture

use logkeeper_contract::Zone;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use logkeeper::{
    BucketDepths, KeeperPort, MemberLookup, RankedHint, keeper_set_ranked, node_hints,
};
use logkeeper::{Condition, MemoryRegisters, Objects, RegisterError, Tag};
use logkeeper::{KeeperSet, Log, LogConfig};
use logkeeper_contract::BoxFuture;
use logkeeper_contract::{
    BatchSeal, Birth, CellId, Checkpoint, CheckpointEvidence, ColdImage, Cut, DbId, DbRef,
    Digest32, DurablePoint, EndCause, Ending, FeedKey, FetchedRoot, Fresh, Head, HeadRecord,
    HeadVersion, KeeperId, Key32, KeyDigest, LOG_FORMAT, ListedSegmentKey, LossEvidence, Lsn,
    MAX_WITNESS_STEP, Member, Next, NoRoots, NodeId, PoolId, Predecessor, QUORUM, Record, Refusal,
    RootBasis, RootFetch, Scope, Sealed, SegmentGenesis, SegmentHeader, SegmentId, SegmentKey,
    SegmentKeyError, SegmentKeys, SegmentRef, Signature, Signer, Versioned, WriteError, Writer,
    chain_base, chain_fold, chain_fold_leaves, chain_step, fork_chain, root_digest,
};
use logkeeper_proto::Event;
use logkeeper_proto::{
    HintState, KeeperHint, MAX_BUCKET_MEMBERS, MAX_BUCKET_READS, SegRefusal, SegReply, SegRequest,
};
#[cfg(not(feature = "key-home"))]
use logkeeper_testkit::MemorySegmentKeys;
use logkeeper_testkit::conformance::{self, Call, Op, Outcome};
use logkeeper_testkit::{CountingPort, CountingRegisters, MemoryHints, MemoryKeepers};
use parking_lot::Mutex;

const Q: Duration = Duration::from_millis(60);

#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn chance(&mut self, num: u64, den: u64) -> bool {
        (self.next_u64() % den) < num
    }

    fn nonce32(&mut self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for chunk in out.as_chunks_mut::<8>().0 {
            *chunk = self.next_u64().to_le_bytes();
        }
        out
    }
}

struct MapRoots(Mutex<HashMap<(DbRef, Digest32), FetchedRoot>>);

impl MapRoots {
    fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    fn put(&self, root: Bytes, db: DbRef, through: Lsn, chain: Digest32, basis: RootBasis) {
        let dig = root_digest(&root);
        self.0.lock().insert(
            (db.clone(), dig),
            FetchedRoot {
                bytes: root,
                db,
                through,
                chain,
                basis,
            },
        );
    }
}

impl RootFetch for MapRoots {
    fn fetch_root(&self, db: &DbRef, digest: &Digest32) -> Option<FetchedRoot> {
        self.0.lock().get(&(db.clone(), *digest)).cloned()
    }
}

// ---- Shared ground-truth ledger for I7 & I8 --------------------------------

/// Ground-truth registry updated synchronously on every committed register write
/// and every verified checkpoint, so `ChaosSegmentKeys::delete` can enforce I7
/// even after ambiguous CAS writes that the caller did not see succeed.
#[derive(Default)]
struct TruthLedger {
    /// Every segment that ever became `Head::Hot` in the register -> `(db, min_end)`.
    ever_head: HashMap<SegmentId, (DbRef, Lsn)>,
    /// Highest verified checkpoint `through` per database.
    verified_cp: HashMap<DbRef, Lsn>,
    /// Authoritative head history per database (`version -> HeadRecord`) for I8.
    heads: HashMap<DbRef, BTreeMap<HeadVersion, HeadRecord>>,
    /// Latest committed raw bytes per register key (S3 strong consistency check).
    latest_raw: HashMap<String, Bytes>,
}

impl TruthLedger {
    fn note_head_commit(&mut self, seed: u64, key: &str, bytes: &Bytes) {
        let rec = HeadRecord::decode(bytes)
            .unwrap_or_else(|| panic!("seed {seed}: register committed undecodable HeadRecord"));
        let versions = self.heads.entry(rec.db.clone()).or_default();
        if let Some((&last_ver, _)) = versions.last_key_value() {
            assert_eq!(
                rec.version,
                HeadVersion(last_ver.0 + 1),
                "seed {seed}: I8 violation — non-sequential head version {:?} after {:?}",
                rec.version,
                last_ver
            );
        } else {
            assert_eq!(
                rec.version,
                HeadVersion(1),
                "seed {seed}: I8 violation — initial head version {:?} != 1",
                rec.version
            );
        }
        assert!(
            versions.insert(rec.version, rec.clone()).is_none(),
            "seed {seed}: I8 violation — two heads committed at version {:?}",
            rec.version
        );
        self.latest_raw.insert(key.to_owned(), bytes.clone());

        match &rec.head {
            Head::Hot {
                segment, genesis, ..
            } => {
                self.ever_head
                    .entry(*segment)
                    .or_insert_with(|| (rec.db.clone(), genesis.predecessor_end()));
                if let Predecessor::Segment { id, end, .. } = &genesis.predecessor
                    && let Some((_, prev_end)) = self.ever_head.get_mut(id)
                {
                    *prev_end = (*prev_end).max(*end);
                }
            }
            Head::Cold(ColdImage {
                basis: RootBasis::Checkpoint(_),
                cut: Cut { through, .. },
                ..
            }) => {
                let entry = self.verified_cp.entry(rec.db.clone()).or_insert(Lsn(0));
                *entry = (*entry).max(*through);
            }
            Head::End {
                end,
                basis: RootBasis::Checkpoint(_),
                ..
            } => {
                let entry = self.verified_cp.entry(rec.db.clone()).or_insert(Lsn(0));
                *entry = (*entry).max(*end);
            }
            _ => {}
        }
    }

    fn note_append(&mut self, seg: SegmentId, end: Lsn) {
        if let Some((_, cur)) = self.ever_head.get_mut(&seg) {
            *cur = (*cur).max(end);
        }
    }

    fn note_verified_checkpoint(&mut self, db: &DbRef, through: Lsn) {
        let entry = self.verified_cp.entry(db.clone()).or_insert(Lsn(0));
        *entry = (*entry).max(through);
    }

    fn assert_strong_get(&self, seed: u64, key: &str, got: Option<&Bytes>) {
        match (self.latest_raw.get(key), got) {
            (Some(expected), Some(actual)) => {
                assert_eq!(
                    actual, expected,
                    "seed {seed}: I8/S3 strong consistency violation: stale GET on {key}"
                );
            }
            (Some(_), None) => {
                panic!("seed {seed}: I8/S3 strong consistency violation: committed {key} vanished");
            }
            (None, Some(_)) => {
                panic!("seed {seed}: I8/S3 strong consistency violation: uncommitted {key} read");
            }
            (None, None) => {}
        }
    }

    /// Invariant 7: no `K_S` of a segment that ever became head is deleted
    /// before a verified covering `Checkpoint` (`through >= E(S)`) exists.
    fn check_delete_allowed(&self, seed: u64, seg: SegmentId) {
        if let Some((db, end)) = self.ever_head.get(&seg) {
            let Some(&cp_through) = self.verified_cp.get(db) else {
                panic!(
                    "seed {seed}: I7 violation — deleted K_S for ever-head segment {seg:?} (end={end:?}) with NO verified checkpoint"
                );
            };
            assert!(
                cp_through >= *end,
                "seed {seed}: I7 violation — deleted K_S for ever-head segment {seg:?} (end={end:?}) with only checkpoint through {cp_through:?}"
            );
        }
    }
}

// ---- (a) Head register fault injector --------------------------------------

#[derive(Clone, Copy, Debug, Default)]
enum PutFault {
    #[default]
    None,
    /// Commit succeeds in the register, then reply is lost (`Ambiguous`).
    AmbiguousSucceeded,
    /// Write does NOT take effect in the register, reply is `Ambiguous`.
    AmbiguousFailed,
    /// Transient 5xx (`Busy`) without writing.
    Transient5xx,
}

#[derive(Default)]
struct RegFaultState {
    next_put: PutFault,
    next_get_5xx: u32,
}

struct ChaosRegisters {
    seed: u64,
    inner: MemoryRegisters,
    ledger: Arc<Mutex<TruthLedger>>,
    faults: Mutex<RegFaultState>,
}

impl ChaosRegisters {
    fn new(seed: u64, ledger: Arc<Mutex<TruthLedger>>) -> Self {
        Self {
            seed,
            inner: MemoryRegisters::new(),
            ledger,
            faults: Mutex::default(),
        }
    }

    fn arm_put(&self, fault: PutFault) {
        self.faults.lock().next_put = fault;
    }

    fn arm_get_5xx(&self, n: u32) {
        self.faults.lock().next_get_5xx = n;
    }

    fn clear_faults(&self) {
        let mut f = self.faults.lock();
        f.next_put = PutFault::None;
        f.next_get_5xx = 0;
    }
}

impl Objects for ChaosRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        Box::pin(async move {
            {
                let mut f = self.faults.lock();
                if f.next_get_5xx > 0 {
                    f.next_get_5xx -= 1;
                    return Err(RegisterError::Busy);
                }
            }
            let res = self.inner.get(key).await?;
            self.ledger
                .lock()
                .assert_strong_get(self.seed, key, res.as_ref().map(|(b, _)| b));
            Ok(res)
        })
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            let fault = {
                let mut f = self.faults.lock();
                std::mem::take(&mut f.next_put)
            };
            match fault {
                PutFault::Transient5xx => return Err(RegisterError::Busy),
                PutFault::AmbiguousFailed => return Err(RegisterError::Ambiguous),
                PutFault::AmbiguousSucceeded => {
                    let tag = self.inner.put_if(key, bytes.clone(), condition).await?;
                    let _ = tag;
                    self.ledger.lock().note_head_commit(self.seed, key, &bytes);
                    return Err(RegisterError::Ambiguous);
                }
                PutFault::None => {}
            }
            let tag = self.inner.put_if(key, bytes.clone(), condition).await?;
            self.ledger.lock().note_head_commit(self.seed, key, &bytes);
            Ok(tag)
        })
    }
}

// ---- (b) Key-home fault injector (real `keyhome` under `key-home` feature) -

#[cfg(feature = "key-home")]
mod keyhome_backend {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use keyhome::{
        Error as KhError, Key32 as KhKey32, KeyBucket, KeyHome, Kms, MemoryKeyBucket, MemoryKms,
        Precondition, SegmentKeys as KhSegmentKeys, Tag as KhTag, Versioning,
    };

    pub struct FaultyKeyBucket {
        inner: MemoryKeyBucket,
        fail: AtomicBool,
    }

    impl FaultyKeyBucket {
        pub fn new(name: &str) -> Self {
            Self {
                inner: MemoryKeyBucket::new(name),
                fail: AtomicBool::new(false),
            }
        }

        pub fn set_fail(&self, fail: bool) {
            self.fail.store(fail, Ordering::Relaxed);
        }
    }

    impl KeyBucket for FaultyKeyBucket {
        fn name(&self) -> &str {
            self.inner.name()
        }

        fn versioning(&self) -> BoxFuture<'_, keyhome::Result<Versioning>> {
            self.inner.versioning()
        }

        fn get<'a>(
            &'a self,
            path: &'a str,
        ) -> BoxFuture<'a, keyhome::Result<Option<(Bytes, KhTag)>>> {
            if self.fail.load(Ordering::Relaxed) {
                return Box::pin(async { Err(KhError::Unavailable("bucket down".into())) });
            }
            self.inner.get(path)
        }

        fn put<'a>(
            &'a self,
            path: &'a str,
            bytes: Bytes,
            condition: Option<Precondition>,
        ) -> BoxFuture<'a, keyhome::Result<KhTag>> {
            if self.fail.load(Ordering::Relaxed) {
                return Box::pin(async { Err(KhError::Unavailable("bucket down".into())) });
            }
            self.inner.put(path, bytes, condition)
        }

        fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, keyhome::Result<()>> {
            if self.fail.load(Ordering::Relaxed) {
                return Box::pin(async { Err(KhError::Unavailable("bucket down".into())) });
            }
            self.inner.delete(path)
        }

        fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, keyhome::Result<Vec<String>>> {
            if self.fail.load(Ordering::Relaxed) {
                return Box::pin(async { Err(KhError::Unavailable("bucket down".into())) });
            }
            self.inner.list(prefix)
        }
    }

    pub struct FaultyKms {
        inner: MemoryKms,
        fail: AtomicBool,
    }

    impl FaultyKms {
        pub fn new(seed: u64) -> Self {
            let mut key = [0u8; 32];
            key[..8].copy_from_slice(&seed.to_le_bytes());
            Self {
                inner: MemoryKms::new(KhKey32::new(key)),
                fail: AtomicBool::new(false),
            }
        }

        pub fn set_fail(&self, fail: bool) {
            self.fail.store(fail, Ordering::Relaxed);
        }
    }

    impl Kms for FaultyKms {
        fn wrap<'a>(
            &'a self,
            context: &'a [u8],
            key: &'a KhKey32,
        ) -> BoxFuture<'a, keyhome::Result<Vec<u8>>> {
            if self.fail.load(Ordering::Relaxed) {
                return Box::pin(async { Err(KhError::Unavailable("kms unavailable".into())) });
            }
            self.inner.wrap(context, key)
        }

        fn unwrap<'a>(
            &'a self,
            context: &'a [u8],
            blob: &'a [u8],
        ) -> BoxFuture<'a, keyhome::Result<KhKey32>> {
            if self.fail.load(Ordering::Relaxed) {
                return Box::pin(async { Err(KhError::Unavailable("kms unavailable".into())) });
            }
            self.inner.unwrap(context, blob)
        }
    }

    pub struct Backend {
        pub secondary: Arc<FaultyKeyBucket>,
        pub kms: Arc<FaultyKms>,
        pub home: Arc<KeyHome>,
        pub seg_keys: Arc<KhSegmentKeys>,
    }

    impl Backend {
        pub async fn new(seed: u64) -> Self {
            let primary = Arc::new(FaultyKeyBucket::new("primary"));
            let secondary = Arc::new(FaultyKeyBucket::new("secondary"));
            let kms = Arc::new(FaultyKms::new(seed));
            let home = Arc::new(
                KeyHome::open("chaos", primary, secondary.clone())
                    .await
                    .expect("open KeyHome"),
            );
            let seg_keys = Arc::new(KhSegmentKeys::new(home.clone(), kms.clone()));
            Self {
                secondary,
                kms,
                home,
                seg_keys,
            }
        }

        pub fn fresh_uncached(&self) -> KhSegmentKeys {
            KhSegmentKeys::new(self.home.clone(), self.kms.clone())
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum KeyCreateFault {
    #[default]
    None,
    Fail,
    /// Writes K_S to key home, then returns `SegmentKeyError::Unavailable` (ambiguous timeout).
    AmbiguousTimeout,
}

#[derive(Default)]
struct KeyFaultState {
    next_create: KeyCreateFault,
    fail_delete: bool,
    secondary_down: bool,
    kms_down: bool,
    #[cfg(not(feature = "key-home"))]
    kek_cached: bool,
}

struct ChaosSegmentKeys {
    seed: u64,
    #[cfg(feature = "key-home")]
    backend: keyhome_backend::Backend,
    #[cfg(not(feature = "key-home"))]
    inner: MemorySegmentKeys,
    ledger: Arc<Mutex<TruthLedger>>,
    faults: Mutex<KeyFaultState>,
    deleted: Mutex<HashSet<SegmentId>>,
    live: Mutex<HashSet<SegmentId>>,
    data_keys: Mutex<HashMap<[u8; 32], SegmentId>>,
}

impl ChaosSegmentKeys {
    async fn new(seed: u64, ledger: Arc<Mutex<TruthLedger>>) -> Self {
        Self {
            seed,
            #[cfg(feature = "key-home")]
            backend: keyhome_backend::Backend::new(seed).await,
            #[cfg(not(feature = "key-home"))]
            inner: MemorySegmentKeys::new(),
            ledger,
            faults: Mutex::default(),
            deleted: Mutex::default(),
            live: Mutex::default(),
            data_keys: Mutex::default(),
        }
    }

    fn arm_create(&self, fault: KeyCreateFault) {
        self.faults.lock().next_create = fault;
    }

    fn set_fail_delete(&self, fail: bool) {
        self.faults.lock().fail_delete = fail;
    }

    fn set_secondary_down(&self, down: bool) {
        self.faults.lock().secondary_down = down;
        #[cfg(feature = "key-home")]
        self.backend.secondary.set_fail(down);
    }

    fn set_kms_down(&self, down: bool) {
        self.faults.lock().kms_down = down;
        #[cfg(feature = "key-home")]
        self.backend.kms.set_fail(down);
    }

    fn clear_faults(&self) {
        {
            let mut f = self.faults.lock();
            f.next_create = KeyCreateFault::None;
            f.fail_delete = false;
            f.secondary_down = false;
            f.kms_down = false;
        }
        #[cfg(feature = "key-home")]
        {
            self.backend.secondary.set_fail(false);
            self.backend.kms.set_fail(false);
        }
    }

    fn is_deleted(&self, seg: SegmentId) -> bool {
        self.deleted.lock().contains(&seg)
    }

    fn has_live(&self, seg: SegmentId) -> bool {
        self.live.lock().contains(&seg) && !self.deleted.lock().contains(&seg)
    }

    /// Exercises an uncached key-home client attempting to unwrap a segment key
    /// while KMS is unavailable: MUST refuse.
    async fn assert_uncached_refuses_when_kms_down(&self, db: &DbRef, seg: SegmentId) {
        assert!(self.faults.lock().kms_down);
        #[cfg(feature = "key-home")]
        {
            let uncached = self.backend.fresh_uncached();
            let res = uncached.get(db, seg).await;
            assert!(
                matches!(res, Err(SegmentKeyError::Unavailable(_))),
                "seed {}: uncached keyhome client must refuse when KMS is unavailable, got {res:?}",
                self.seed
            );
        }
        #[cfg(not(feature = "key-home"))]
        {
            let _ = (db, seg);
        }
    }
}

impl SegmentKeys for ChaosSegmentKeys {
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
        expected: HeadVersion,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        Box::pin(async move {
            if let Some(other) = self.data_keys.lock().insert(*key.as_bytes(), segment)
                && other != segment
            {
                panic!(
                    "seed {}: invariant 9: segments {other:?} and {segment:?} share a data key",
                    self.seed
                );
            }
            let fault = {
                let mut f = self.faults.lock();
                std::mem::take(&mut f.next_create)
            };
            match fault {
                KeyCreateFault::Fail => {
                    return Err(SegmentKeyError::Unavailable(
                        "injected create failure".into(),
                    ));
                }
                KeyCreateFault::AmbiguousTimeout => {
                    // Actually write K_S to key home, then report a timeout through SegmentKeyError::Unavailable.
                    #[cfg(feature = "key-home")]
                    let _ = self
                        .backend
                        .seg_keys
                        .create(db, segment, expected, key)
                        .await;
                    #[cfg(not(feature = "key-home"))]
                    let _ = self.inner.create(db, segment, expected, key).await;
                    self.live.lock().insert(segment);
                    return Err(SegmentKeyError::Unavailable(
                        "ambiguous create timeout".into(),
                    ));
                }
                KeyCreateFault::None => {}
            }
            #[cfg(not(feature = "key-home"))]
            {
                let mut f = self.faults.lock();
                if f.secondary_down {
                    return Err(SegmentKeyError::Unavailable("secondary bucket down".into()));
                }
                if f.kms_down && !f.kek_cached {
                    return Err(SegmentKeyError::Unavailable(
                        "kms down (uncached KEK)".into(),
                    ));
                }
                f.kek_cached = true;
            }
            #[cfg(feature = "key-home")]
            let res = self
                .backend
                .seg_keys
                .create(db, segment, expected, key)
                .await;
            #[cfg(not(feature = "key-home"))]
            let res = self.inner.create(db, segment, expected, key).await;
            if res.is_ok() {
                self.live.lock().insert(segment);
            }
            res
        })
    }

    fn get<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
        Box::pin(async move {
            #[cfg(not(feature = "key-home"))]
            {
                let f = self.faults.lock();
                if f.kms_down && !f.kek_cached {
                    return Err(SegmentKeyError::Unavailable(
                        "kms down (uncached KEK)".into(),
                    ));
                }
            }
            #[cfg(feature = "key-home")]
            let res = self.backend.seg_keys.get(db, segment).await;
            #[cfg(not(feature = "key-home"))]
            let res = self.inner.get(db, segment).await;
            res
        })
    }

    fn delete<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        Box::pin(async move {
            // Invariant 7: NEVER allow deleting K_S of a segment that ever
            // became head before a verified covering checkpoint exists!
            self.ledger.lock().check_delete_allowed(self.seed, segment);

            if self.faults.lock().fail_delete {
                return Err(SegmentKeyError::Unavailable(
                    "injected delete failure".into(),
                ));
            }
            #[cfg(not(feature = "key-home"))]
            if self.faults.lock().secondary_down {
                return Err(SegmentKeyError::Unavailable("secondary bucket down".into()));
            }
            #[cfg(feature = "key-home")]
            let res = self.backend.seg_keys.delete(db, segment).await;
            #[cfg(not(feature = "key-home"))]
            let res = self.inner.delete(db, segment).await;
            if res.is_ok() {
                self.deleted.lock().insert(segment);
                self.live.lock().remove(&segment);
            }
            res
        })
    }

    fn list<'a>(
        &'a self,
        db: &'a DbRef,
    ) -> BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
        // A listing reads the primary (the secondary while it is down), so
        // the injected secondary outage fails no listing.
        Box::pin(async move {
            #[cfg(feature = "key-home")]
            let res = self.backend.seg_keys.list(db).await;
            #[cfg(not(feature = "key-home"))]
            let res = self.inner.list(db).await;
            res
        })
    }
}

// ---- Helpers & Counters ----------------------------------------------------

fn key_of(node: u8) -> KeyDigest {
    let mut k = [0u8; 32];
    k[0] = node;
    k
}

fn cell() -> CellId {
    CellId::new("c").expect("cell")
}

fn pool() -> PoolId {
    PoolId::new("p").expect("pool")
}

/// Keeps the writer a seal returned (the only capability to append to its
/// segment), by segment, and gives back the head the seal installed.
fn keep_writer(
    writers: &mut HashMap<SegmentId, Box<dyn Writer>>,
    sealed: Sealed,
) -> Versioned<Head> {
    let (head, writer) = sealed.into_parts();
    if let Some(writer) = writer {
        writers.insert(writer.segment().id, writer);
    }
    head
}

fn hot_seg(head: &Head) -> Option<SegmentRef> {
    match head {
        Head::Hot { genesis, .. } => Some(SegmentRef::new(genesis.clone())),
        _ => None,
    }
}

#[derive(Default)]
struct ChaosTotals {
    seeds: AtomicU64,
    appends_ok: AtomicU64,
    fresh_ok: AtomicU64,
    seals_ok: AtomicU64,
    concurrent_races: AtomicU64,
    stale_writer_attempts: AtomicU64,
    crashes: AtomicU64,
    wal_wipes: AtomicU64,
    partitions: AtomicU64,
    checkpoints_verified: AtomicU64,
    drops_ok: AtomicU64,
    witnesses_ok: AtomicU64,
    declared_losses: AtomicU64,
    reg_ambig_ok: AtomicU64,
    reg_ambig_fail: AtomicU64,
    reg_5xx: AtomicU64,
    key_create_faults: AtomicU64,
    key_delete_fail_closed: AtomicU64,
    kms_outages: AtomicU64,
    secondary_outages: AtomicU64,
    parks_and_wakes: AtomicU64,
    forks_ok: AtomicU64,
    reroots_ok: AtomicU64,
    birth_lost_ok: AtomicU64,
    seals_observed: AtomicU64,
    holding_agreed: AtomicU64,
    equivocations_refused: AtomicU64,
    scale_refreshes: AtomicU64,
    scale_placements: AtomicU64,
    scale_placements_failed: AtomicU64,
    scale_lookups: AtomicU64,
    scale_witness_rounds: AtomicU64,
}

impl ChaosTotals {
    fn merge(&self, l: &LocalCounts) {
        self.seeds.fetch_add(1, Ordering::Relaxed);
        self.appends_ok.fetch_add(l.appends_ok, Ordering::Relaxed);
        self.fresh_ok.fetch_add(l.fresh_ok, Ordering::Relaxed);
        self.seals_ok.fetch_add(l.seals_ok, Ordering::Relaxed);
        self.concurrent_races
            .fetch_add(l.concurrent_races, Ordering::Relaxed);
        self.stale_writer_attempts
            .fetch_add(l.stale_writer_attempts, Ordering::Relaxed);
        self.crashes.fetch_add(l.crashes, Ordering::Relaxed);
        self.wal_wipes.fetch_add(l.wal_wipes, Ordering::Relaxed);
        self.partitions.fetch_add(l.partitions, Ordering::Relaxed);
        self.checkpoints_verified
            .fetch_add(l.checkpoints_verified, Ordering::Relaxed);
        self.drops_ok.fetch_add(l.drops_ok, Ordering::Relaxed);
        self.witnesses_ok
            .fetch_add(l.witnesses_ok, Ordering::Relaxed);
        self.declared_losses
            .fetch_add(l.declared_losses, Ordering::Relaxed);
        self.reg_ambig_ok
            .fetch_add(l.reg_ambig_ok, Ordering::Relaxed);
        self.reg_ambig_fail
            .fetch_add(l.reg_ambig_fail, Ordering::Relaxed);
        self.reg_5xx.fetch_add(l.reg_5xx, Ordering::Relaxed);
        self.key_create_faults
            .fetch_add(l.key_create_faults, Ordering::Relaxed);
        self.key_delete_fail_closed
            .fetch_add(l.key_delete_fail_closed, Ordering::Relaxed);
        self.kms_outages.fetch_add(l.kms_outages, Ordering::Relaxed);
        self.secondary_outages
            .fetch_add(l.secondary_outages, Ordering::Relaxed);
        self.parks_and_wakes
            .fetch_add(l.parks_and_wakes, Ordering::Relaxed);
        self.forks_ok.fetch_add(l.forks_ok, Ordering::Relaxed);
        self.reroots_ok.fetch_add(l.reroots_ok, Ordering::Relaxed);
        self.birth_lost_ok
            .fetch_add(l.birth_lost_ok, Ordering::Relaxed);
        self.seals_observed
            .fetch_add(l.seals_observed, Ordering::Relaxed);
        self.holding_agreed
            .fetch_add(l.holding_agreed, Ordering::Relaxed);
        self.equivocations_refused
            .fetch_add(l.equivocations_refused, Ordering::Relaxed);
        self.scale_refreshes
            .fetch_add(l.scale_refreshes, Ordering::Relaxed);
        self.scale_placements
            .fetch_add(l.scale_placements, Ordering::Relaxed);
        self.scale_placements_failed
            .fetch_add(l.scale_placements_failed, Ordering::Relaxed);
        self.scale_lookups
            .fetch_add(l.scale_lookups, Ordering::Relaxed);
        self.scale_witness_rounds
            .fetch_add(l.scale_witness_rounds, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct LocalCounts {
    appends_ok: u64,
    fresh_ok: u64,
    seals_ok: u64,
    concurrent_races: u64,
    stale_writer_attempts: u64,
    crashes: u64,
    wal_wipes: u64,
    partitions: u64,
    checkpoints_verified: u64,
    drops_ok: u64,
    witnesses_ok: u64,
    declared_losses: u64,
    reg_ambig_ok: u64,
    reg_ambig_fail: u64,
    reg_5xx: u64,
    key_create_faults: u64,
    key_delete_fail_closed: u64,
    kms_outages: u64,
    secondary_outages: u64,
    parks_and_wakes: u64,
    forks_ok: u64,
    reroots_ok: u64,
    birth_lost_ok: u64,
    /// H-a: seals a client was handed and checked.
    seals_observed: u64,
    /// H-c: `seal_holding` or `seals_after` answers checked against the exact batch.
    holding_agreed: u64,
    /// H-b: equivocating seals a keeper refused with evidence.
    equivocations_refused: u64,
    /// S-b: hint refreshes counted.
    scale_refreshes: u64,
    /// S-a: segments placed in the hint-churn cell.
    scale_placements: u64,
    /// S-a: placements that failed under churn (not a violation).
    scale_placements_failed: u64,
    /// S-a: member lookups from a node that never sampled the member's bucket.
    scale_lookups: u64,
    /// S-b: witness rounds whose fan-out was counted.
    scale_witness_rounds: u64,
}

/// Checks Invariant 4: a verified `Checkpoint` matches the exact sealed bytes
/// held in keepers' WALs for its segment (`chain` and `last_masking`), and no
/// two keepers ever persisted different bytes at the same position.
fn verify_checkpoint_matches_keeper_bytes(
    seed: u64,
    keepers: &MemoryKeepers,
    cp: &Checkpoint,
    wal_archive: &HashMap<(SegmentId, Lsn), Record>,
) {
    let header = cp.genesis();
    let seg_id = header.id();
    let mut held: BTreeMap<Lsn, Record> = BTreeMap::new();
    for m in &header.members {
        for event in keepers.wal(m.keeper) {
            if let Event::Accepted {
                segment,
                at,
                records,
                ..
            } = event
                && segment == seg_id
            {
                for (i, rec) in records.into_iter().enumerate() {
                    let pos = Lsn(at.0 + i as u64);
                    if let Some(prev) = held.insert(pos, rec.clone()) {
                        assert_eq!(
                            prev, rec,
                            "seed {seed}: K3 violation across keepers at ({seg_id:?}, {pos:?})"
                        );
                    }
                }
            }
        }
    }
    let mut chain = chain_base(seg_id);
    let mut masking = header.masking_base;
    if cp.through >= header.base {
        for p in header.base.0..=cp.through.0 {
            let pos = Lsn(p);
            let rec = held
                .get(&pos)
                .or_else(|| wal_archive.get(&(seg_id, pos)))
                .unwrap_or_else(|| {
                    panic!(
                        "seed {seed}: verified checkpoint through {:?} missing keeper bytes at ({seg_id:?}, {pos:?})",
                        cp.through
                    )
                });
            chain = chain_step(&chain, rec);
            if rec.masking {
                masking = pos;
            }
        }
    }
    assert_eq!(
        chain, cp.chain,
        "seed {seed}: verified checkpoint chain does not match keeper ciphertext bytes at {seg_id:?}..={:?}",
        cp.through
    );
    assert_eq!(
        masking, cp.last_masking,
        "seed {seed}: verified checkpoint last_masking does not match keeper bytes at {seg_id:?}..={:?}",
        cp.through
    );
}

fn snapshot_keeper_wals(
    seed: u64,
    keepers: &MemoryKeepers,
    archive: &mut HashMap<(SegmentId, Lsn), Record>,
    wal_writers: &mut HashMap<SegmentId, KeyDigest>,
) {
    for m in keepers.members() {
        for event in keepers.wal(m.keeper) {
            match event {
                Event::Created { genesis } => {
                    let seg_id = genesis.id();
                    if let Some(&prev) = wal_writers.get(&seg_id) {
                        assert_eq!(
                            prev, genesis.writer,
                            "seed {seed}: segment {seg_id:?} created with two writer keys"
                        );
                    } else {
                        wal_writers.insert(seg_id, genesis.writer);
                    }
                }
                Event::Accepted {
                    segment,
                    at,
                    records,
                    ..
                } => {
                    for (i, rec) in records.into_iter().enumerate() {
                        let pos = Lsn(at.0 + i as u64);
                        if let Some(prev) = archive.insert((segment, pos), rec.clone()) {
                            assert_eq!(
                                prev, rec,
                                "seed {seed}: K3 violation in WAL archive at ({segment:?}, {pos:?})"
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

// ---- HEADS-v1 seals: ledger and checks (H-a, H-b, H-c) ----------------------

/// One batch an honest writer of this seed had acknowledged by a quorum:
/// `(previous_last, last]` (its `last` is the ledger's key) and the chain
/// digest at `last`.
#[derive(Clone, Copy, Debug)]
struct TruthBatch {
    previous_last: Lsn,
    chain: Digest32,
}

/// The most distinct seals kept per segment for the pairwise H-a check.
const MAX_OBSERVED_SEALS: usize = 512;

/// HEADS-v1 ground truth (the acknowledged batches) and every distinct writer
/// seal a client was handed, by segment.
#[derive(Default)]
struct SealLedger {
    /// Per segment: its `genesis.base` and its acknowledged batches by `last`.
    truth: HashMap<SegmentId, (Lsn, BTreeMap<Lsn, TruthBatch>)>,
    /// Every distinct seal a client read, by segment.
    observed: HashMap<SegmentId, Vec<BatchSeal>>,
    /// Segments whose equivocation this seed injected on purpose (H-b).
    injected: HashSet<SegmentId>,
    /// The highest checkpoint each segment was trimmed with: H-c picks above it.
    trimmed: HashMap<SegmentId, Lsn>,
}

impl SealLedger {
    /// A quorum acknowledged `(at - 1, end]` of `segment` with chain `chain`.
    fn note_batch(&mut self, segment: &SegmentRef, at: Lsn, end: Lsn, chain: Digest32) {
        let (_, batches) = self
            .truth
            .entry(segment.id)
            .or_insert_with(|| (segment.genesis.base, BTreeMap::new()));
        batches.insert(
            end,
            TruthBatch {
                previous_last: Lsn(at.0 - 1),
                chain,
            },
        );
    }

    fn note_trim(&mut self, segment: SegmentId, through: Lsn) {
        let floor = self.trimmed.entry(segment).or_insert(Lsn(0));
        *floor = (*floor).max(through);
    }

    /// The chain of `segment` at `previous_last`, when known: `chain_base` at
    /// `base - 1`, else the acknowledged batch ending there.
    fn previous_of(&self, segment: SegmentId, previous_last: Lsn) -> Option<Digest32> {
        let (base, batches) = self.truth.get(&segment)?;
        if previous_last.0.checked_add(1) == Some(base.0) {
            return Some(chain_base(segment));
        }
        batches.get(&previous_last).map(|batch| batch.chain)
    }

    /// The acknowledged batch of `segment` holding `at`: its `last`, the
    /// batch, and its `previous` when known.
    fn holding(&self, segment: SegmentId, at: Lsn) -> Option<(Lsn, TruthBatch, Option<Digest32>)> {
        let (_, batches) = self.truth.get(&segment)?;
        let (&last, &batch) = batches.range(at..).next()?;
        (batch.previous_last < at)
            .then(|| (last, batch, self.previous_of(segment, batch.previous_last)))
    }

    /// The highest acknowledged batch end of `segment`.
    fn top(&self, segment: SegmentId) -> Option<Lsn> {
        self.truth
            .get(&segment)
            .and_then(|(_, batches)| batches.keys().next_back().copied())
    }

    /// The acknowledged batches whose `previous` is known, as the seals an
    /// honest writer signed for them (the signature is not compared).
    fn truth_seals(&self, segment: SegmentId) -> Vec<BatchSeal> {
        let Some((_, batches)) = self.truth.get(&segment) else {
            return Vec::new();
        };
        batches
            .iter()
            .filter_map(|(&last, batch)| {
                Some(BatchSeal {
                    last,
                    previous_last: batch.previous_last,
                    previous: self.previous_of(segment, batch.previous_last)?,
                    chain: batch.chain,
                    plain_root: logkeeper_testkit::fixture_plain_root(last, batch.previous_last),
                    commit: last,
                    signature: Signature([0; 64]),
                })
            })
            .collect()
    }

    /// A random position of an acknowledged batch of `segment` above the
    /// checkpoint it was last trimmed with.
    fn pick_target(&self, segment: SegmentId, rng: &mut Rng) -> Option<Lsn> {
        let (_, batches) = self.truth.get(&segment)?;
        let floor = self.trimmed.get(&segment).copied().unwrap_or(Lsn(0));
        let above: Vec<(Lsn, TruthBatch)> = batches
            .range(Lsn(floor.0 + 1)..)
            .map(|(&last, &batch)| (last, batch))
            .collect();
        if above.is_empty() {
            return None;
        }
        let (last, batch) = above[rng.below(above.len())];
        let lo = batch.previous_last.max(floor).0 + 1;
        Some(Lsn(lo + rng.below((last.0 - lo + 1) as usize) as u64))
    }

    /// H-a: `seal`, handed to a client by `source`, of the segment `header`
    /// names, verifies under its writer key with a valid span, and
    /// equivocates with no acknowledged batch and no seal observed before.
    fn observe(&mut self, seed: u64, source: &str, header: &SegmentHeader, seal: &BatchSeal) {
        let id = header.id();
        assert!(
            seal.verifies_batch(header),
            "seed {seed}: H-a violation — {source} handed a seal of {id:?} that does not verify: {seal:?}"
        );
        assert!(
            seal.span_valid(header.base),
            "seed {seed}: H-a violation — {source} handed a seal of {id:?} with an invalid span: {seal:?}"
        );
        if self.injected.contains(&id) {
            return;
        }
        for truth in self.truth_seals(id) {
            assert!(
                !truth.equivocates(seal),
                "seed {seed}: H-a violation — {source} handed a seal of {id:?} that equivocates with the acknowledged batch ({:?}, {:?}]: {seal:?}",
                truth.previous_last,
                truth.last
            );
        }
        let seen = self.observed.entry(id).or_default();
        if seen.contains(seal) {
            return;
        }
        for other in seen.iter() {
            assert!(
                !other.equivocates(seal),
                "seed {seed}: H-a violation — two seals observed for {id:?} equivocate ({source}): {other:?} and {seal:?}"
            );
        }
        if seen.len() < MAX_OBSERVED_SEALS {
            seen.push(*seal);
        }
    }

    /// H-a for one page of seals: each observed, and consecutive ones link.
    fn observe_page(
        &mut self,
        seed: u64,
        source: &str,
        header: &SegmentHeader,
        seals: &[BatchSeal],
    ) {
        for seal in seals {
            self.observe(seed, source, header, seal);
        }
        for pair in seals.windows(2) {
            assert!(
                pair[1].links_onto(&pair[0]),
                "seed {seed}: H-a violation — consecutive seals from {source} of {:?} do not link: {:?} then {:?}",
                header.id(),
                pair[0],
                pair[1]
            );
        }
    }
}

/// H-a: a client read of honest seals never finds equivocation evidence.
fn assert_not_corrupted<T: std::fmt::Debug>(
    seed: u64,
    source: &str,
    segment: SegmentId,
    res: &Result<T, Refusal>,
) {
    assert!(
        !matches!(res, Err(Refusal::Corrupted)),
        "seed {seed}: H-a violation — {source} of {segment:?} answered Corrupted (equivocation evidence) over an honest writer's seals"
    );
}

/// H-a over `latest_seal` and a random page of `seals_after` of `segment`,
/// read through `node`. Refusals other than `Corrupted` are the faults'.
async fn check_seal_reads(
    seed: u64,
    seals: &mut SealLedger,
    node: &Log,
    segment: &SegmentRef,
    rng: &mut Rng,
    counts: &mut LocalCounts,
) {
    let header = segment.genesis.header();
    let latest = node.latest_seal(segment).await;
    assert_not_corrupted(seed, "latest_seal", segment.id, &latest);
    if let Ok(Some(seal)) = latest {
        seals.observe(seed, "latest_seal", &header, &seal);
        counts.seals_observed += 1;
    }
    let empty = segment.genesis.predecessor_end();
    let top = seals.top(segment.id).unwrap_or(empty).max(empty);
    let after = Lsn(empty.0 + rng.below((top.0 - empty.0 + 1) as usize) as u64);
    let max = 1 + rng.below(6);
    let page = node.seals_after(segment, after, max).await;
    assert_not_corrupted(seed, "seals_after", segment.id, &page);
    if let Ok(page) = page {
        assert!(
            page.len() <= max && page.first().is_none_or(|first| first.last > after),
            "seed {seed}: H-a violation — seals_after({after:?}, {max}) of {:?} answered outside its range: {page:?}",
            segment.id
        );
        seals.observe_page(seed, "seals_after", &header, &page);
        counts.seals_observed += page.len() as u64;
    }
}

/// H-c: at `at`, a position of an acknowledged batch of `segment` above its
/// trim base, the writer's `committed_seal_holding` (which must answer: the
/// batch is committed and its end held), the keepers' `seal_holding` and
/// `seals_after(at - 1, 1)` (when they answer) all name that exact batch.
async fn check_seal_holding(
    seed: u64,
    seals: &mut SealLedger,
    node: &Log,
    writer: &dyn Writer,
    segment: &SegmentRef,
    at: Lsn,
    counts: &mut LocalCounts,
) {
    let Some((last, batch, previous)) = seals.holding(segment.id, at) else {
        return;
    };
    let header = segment.genesis.header();
    let exact = |source: &str, seal: &BatchSeal| {
        assert!(
            seal.holds(at)
                && seal.last == last
                && seal.previous_last == batch.previous_last
                && seal.chain == batch.chain
                && previous.is_none_or(|previous| seal.previous == previous),
            "seed {seed}: H-c violation — {source}({at:?}) of {:?} answered {seal:?}, not the acknowledged batch ({:?}, {last:?}] with chain {:?} and previous {previous:?}",
            segment.id,
            batch.previous_last,
            batch.chain
        );
    };

    let own = writer.committed_seal_holding(at).unwrap_or_else(|e| {
        panic!(
            "seed {seed}: H-c violation — the writer of {:?} refused committed_seal_holding({at:?}) of an acknowledged batch: {e:?}",
            segment.id
        )
    });
    seals.observe(seed, "committed_seal_holding", &header, &own);
    exact("committed_seal_holding", &own);
    assert!(
        own.commit >= own.last,
        "seed {seed}: H-c violation — committed_seal_holding({at:?}) carries commit {:?} below its end {:?}",
        own.commit,
        own.last
    );

    let held = node.seal_holding(segment, at).await;
    assert_not_corrupted(seed, "seal_holding", segment.id, &held);
    if let Ok(seal) = held {
        seals.observe(seed, "seal_holding", &header, &seal);
        exact("seal_holding", &seal);
        counts.holding_agreed += 1;
    }

    let page = node.seals_after(segment, Lsn(at.0 - 1), 1).await;
    assert_not_corrupted(seed, "seals_after", segment.id, &page);
    if let Ok(page) = page {
        assert!(
            page.len() <= 1,
            "seed {seed}: H-c violation — seals_after({:?}, 1) answered {} seals",
            Lsn(at.0 - 1),
            page.len()
        );
        if let Some(seal) = page.first() {
            seals.observe(seed, "seals_after", &header, seal);
            exact("seals_after", seal);
            counts.holding_agreed += 1;
        }
    }
}

/// The rogue writer's key and node (H-b): no chaos node uses them.
const ROGUE: u8 = 0xE7;

/// H-b: a misbehaving holder of a segment writer key, on a raw `KeeperPort`.
/// It creates its own segment on one keeper per zone, appends two honest
/// batches A = `(0, 1]` and B = `(1, last]`, then sends one forged seal that
/// equivocates with A or B: B re-signed with another `previous`, B re-signed
/// over the base, a duplicate Append of B signed over another chain, A
/// re-signed over another chain, or a next batch whose `previous` is not B's
/// chain. Every keeper holding both batches (and reached) refuses it
/// `Equivocated { held: Some(evidence) }`, the evidence is one of the honest
/// seals it was given and equivocates with the forged seal, and its state and
/// WAL are unchanged. Keepers that are down, cut or dropped the message are
/// skipped (the seal never reached them).
async fn inject_equivocation(
    seed: u64,
    keepers: &MemoryKeepers,
    seals: &mut SealLedger,
    rng: &mut Rng,
    counts: &mut LocalCounts,
) {
    let port = keepers.port(key_of(ROGUE), NodeId(u128::from(ROGUE)), cell(), pool());
    let mut by_zone: BTreeMap<Zone, Vec<Member>> = BTreeMap::new();
    for member in keepers.members() {
        by_zone.entry(member.zone.clone()).or_default().push(member);
    }
    let members: Vec<Member> = by_zone
        .into_values()
        .map(|mut zone| {
            let i = rng.below(zone.len());
            zone.swap_remove(i)
        })
        .take(3)
        .collect();
    if members.len() < 3 {
        return;
    }
    let signer = Signer::from_seed(&rng.nonce32());
    let genesis = SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: cell(),
            pool: pool(),
            db: DbId((1u128 << 100) | u128::from(seed)),
        },
        writer: key_of(ROGUE),
        writer_node: NodeId(u128::from(ROGUE)),
        segment_key: signer.public_key(),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: members.clone(),
        masking_base: Lsn(0),
        nonce: u128::from(rng.next_u64()),
    };
    let header = genesis.header();
    let id = genesis.id();
    seals.injected.insert(id);
    for member in &members {
        let _ = port
            .call(
                member.keeper,
                SegRequest::Genesis {
                    genesis: genesis.clone(),
                },
            )
            .await;
    }

    let record = |tag: u8, i: u64| {
        let mut body = seed.to_le_bytes().to_vec();
        body.push(tag);
        body.extend_from_slice(&i.to_le_bytes());
        logkeeper_testkit::sealed_fixture(false, &body)
    };
    let base = chain_base(id);
    let first = record(b'a', 0);
    let chain_a = chain_step(&base, &first);
    let seal_a = BatchSeal::sign_batch(
        &signer,
        id,
        Lsn(1),
        Lsn(0),
        base,
        chain_a,
        logkeeper_testkit::fixture_plain_root(Lsn(1), Lsn(0)),
        Lsn(0),
    );
    let batch_b: Vec<Record> = (0..1 + rng.below(2) as u64)
        .map(|i| record(b'b', i))
        .collect();
    let chain_b = chain_fold(chain_a, &batch_b);
    let last_b = Lsn(1 + batch_b.len() as u64);
    let seal_b = BatchSeal::sign_batch(
        &signer,
        id,
        last_b,
        Lsn(1),
        chain_a,
        chain_b,
        logkeeper_testkit::fixture_plain_root(last_b, Lsn(1)),
        Lsn(1),
    );
    for member in &members {
        let _ = port
            .call(
                member.keeper,
                SegRequest::Append {
                    segment: id,
                    at: Lsn(1),
                    records: vec![first.clone()],
                    seal: seal_a,
                },
            )
            .await;
        let _ = port
            .call(
                member.keeper,
                SegRequest::Append {
                    segment: id,
                    at: Lsn(2),
                    records: batch_b.clone(),
                    seal: seal_b,
                },
            )
            .await;
    }

    let junk = rng.nonce32();
    let sign = |last: Lsn, previous_last: Lsn, previous: Digest32, chain: Digest32| {
        BatchSeal::sign_batch(
            &signer,
            id,
            last,
            previous_last,
            previous,
            chain,
            logkeeper_testkit::fixture_plain_root(last, previous_last),
            last,
        )
    };
    let beacon = |seal: BatchSeal| SegRequest::Beacon { segment: id, seal };
    let (kind, request, forged, honest) = match rng.below(5) {
        0 => {
            let forged = sign(last_b, Lsn(1), junk, chain_b);
            (
                "B re-signed with another previous",
                beacon(forged),
                forged,
                seal_b,
            )
        }
        1 => {
            let forged = sign(last_b, Lsn(0), base, chain_b);
            ("B re-signed over the base", beacon(forged), forged, seal_b)
        }
        2 => {
            let forged = sign(last_b, Lsn(1), chain_a, junk);
            let request = SegRequest::Append {
                segment: id,
                at: Lsn(2),
                records: batch_b.clone(),
                seal: forged,
            };
            (
                "a duplicate Append of B over another chain",
                request,
                forged,
                seal_b,
            )
        }
        3 => {
            let forged = sign(Lsn(1), Lsn(0), base, junk);
            (
                "A re-signed over another chain",
                beacon(forged),
                forged,
                seal_a,
            )
        }
        _ => {
            let next = record(b'c', 0);
            let last = Lsn(last_b.0 + 1);
            let forged = sign(last, last_b, junk, chain_step(&chain_b, &next));
            let request = SegRequest::Append {
                segment: id,
                at: last,
                records: vec![next],
                seal: forged,
            };
            (
                "a next batch forking the chain after B",
                request,
                forged,
                seal_b,
            )
        }
    };
    assert!(
        forged.verifies_batch(&header)
            && forged.equivocates(&honest)
            && honest.equivocates(&forged),
        "seed {seed}: H-b setup — the forged seal ({kind}) must verify and equivocate with {honest:?}: {forged:?}"
    );

    for member in &members {
        let keeper = member.keeper;
        let Some(before) = keepers.state(keeper, id) else {
            continue;
        };
        if before.is_fenced() || before.accepted < last_b {
            continue;
        }
        let wal_before = keepers.wal(keeper).len();
        let reply = port.call(keeper, request.clone()).await;
        assert_eq!(
            keepers.state(keeper, id).as_ref(),
            Some(&before),
            "seed {seed}: H-b violation — keeper {keeper:?} changed its state on an equivocating seal ({kind})"
        );
        assert_eq!(
            keepers.wal(keeper).len(),
            wal_before,
            "seed {seed}: H-b violation — keeper {keeper:?} persisted an equivocating seal ({kind})"
        );
        match reply {
            // Never delivered: a stopped keeper, a cut link or a dropped beacon.
            Err(_) => {}
            Ok(SegReply::Refused(SegRefusal::Equivocated {
                held: Some(evidence),
            })) => {
                assert!(
                    evidence == seal_a || evidence == seal_b,
                    "seed {seed}: H-b violation — keeper {keeper:?} gave evidence it was never sent ({kind}): {evidence:?}"
                );
                assert!(
                    evidence.verifies_batch(&header)
                        && evidence.equivocates(&forged)
                        && forged.equivocates(&evidence),
                    "seed {seed}: H-b violation — keeper {keeper:?}'s evidence {evidence:?} does not equivocate with the forged seal {forged:?} ({kind})"
                );
                counts.equivocations_refused += 1;
            }
            Ok(other) => panic!(
                "seed {seed}: H-b violation — keeper {keeper:?} holding {honest:?} answered {other:?} to an equivocating seal ({kind}): {forged:?}"
            ),
        }
    }
}

// ---- SCALE-v1 and v1.1 under hint churn (S-a, S-b) --------------------------

/// S-b: one witness round sent at most `2 × (QUORUM + 1)` requests (S3: one
/// keeper per sampled zone, a second if the first fails).
fn check_witness_fanout(seed: u64, asked: usize) {
    assert!(
        asked <= 2 * (QUORUM + 1),
        "seed {seed}: S-b violation — a witness round sent {asked} requests, more than 2 × (QUORUM + 1) = {}",
        2 * (QUORUM + 1)
    );
}

/// S-b: a hint refresh's requests (`CountingRegisters` kinds). GETs only: no
/// listing, no write (S8). After churn at most `MAX_BUCKET_READS` per hash
/// point; repeated with nothing changed (`steady`), exactly one per point.
fn check_hint_refresh(
    seed: u64,
    kinds: &BTreeMap<&'static str, usize>,
    node_buckets: usize,
    zones: usize,
    steady: bool,
) {
    assert!(
        kinds.keys().all(|kind| *kind == "get"),
        "seed {seed}: S-b violation — a hint refresh did more than GET (a LIST or a write): {kinds:?}"
    );
    let gets = kinds.get("get").copied().unwrap_or(0);
    let points = node_buckets * zones;
    if steady {
        assert_eq!(
            gets, points,
            "seed {seed}: S-b violation — a steady-state refresh took {gets} GETs, not NODE_BUCKETS × zones = {points}"
        );
    } else {
        assert!(
            gets >= points && gets <= points * MAX_BUCKET_READS as usize,
            "seed {seed}: S-b violation — a refresh took {gets} GETs, outside [{points}, {}]",
            points * MAX_BUCKET_READS as usize
        );
    }
}

/// S-b: what a refresh read is bounded by its leaves (S6): per zone at most
/// `NODE_BUCKETS × MAX_BUCKET_MEMBERS` hints, each of that zone.
fn check_refresh_size(seed: u64, read: &[RankedHint], zones: &[Zone], node_buckets: usize) {
    for zone in zones {
        let n = read
            .iter()
            .filter(|ranked| &ranked.hint.zone == zone)
            .count();
        assert!(
            n <= node_buckets * MAX_BUCKET_MEMBERS,
            "seed {seed}: S-b violation — a refresh read {n} hints of {zone}, more than its {node_buckets} leaves of {MAX_BUCKET_MEMBERS}"
        );
    }
    assert!(
        read.iter().all(|ranked| zones.contains(&ranked.hint.zone)),
        "seed {seed}: S-b violation — a refresh read a hint of an unconfigured zone"
    );
}

/// S-b: placement scores at most two candidates per zone (S2), and what it
/// chooses is three members in three zones.
fn check_placement_cost(seed: u64, set: &KeeperSet, zones: usize, rng: &mut Rng) {
    for _ in 0..4 {
        let nonce = (u128::from(rng.next_u64()) << 64) | u128::from(rng.next_u64());
        let (chosen, scored) = set.choose_scored(nonce, &HashSet::new());
        assert!(
            scored <= 2 * zones,
            "seed {seed}: S-b violation — placement scored {scored} candidates, more than 2 × {zones} zones"
        );
        if let Some(members) = chosen {
            let distinct: HashSet<&str> = members.iter().map(|m| m.zone.as_str()).collect();
            assert!(
                members.len() == 3 && distinct.len() == 3,
                "seed {seed}: S-a violation — placement chose {members:?}, not three members in three zones"
            );
        }
    }
}

/// S-a (S7): no keeper draining when `segment` was placed holds it (a
/// draining keeper refuses `Genesis` definitely, creating nothing), none the
/// placing node read `Draining` is a member (`choose` skips them), and a
/// quorum of members holds it.
fn check_placement_avoids_draining(
    seed: u64,
    keepers: &MemoryKeepers,
    segment: &SegmentRef,
    draining: &BTreeSet<KeeperId>,
    read: &[RankedHint],
) {
    let advertised: HashSet<KeeperId> = read
        .iter()
        .filter(|ranked| ranked.hint.state == HintState::Draining)
        .map(|ranked| ranked.hint.keeper)
        .collect();
    let mut holders = 0;
    for member in &segment.genesis.members {
        assert!(
            !advertised.contains(&member.keeper),
            "seed {seed}: S-a violation — placement chose {:?} for {:?}, whose hint the node read Draining",
            member.keeper,
            segment.id
        );
        let held = keepers.state(member.keeper, segment.id).is_some();
        assert!(
            !(held && draining.contains(&member.keeper)),
            "seed {seed}: S-a violation — draining keeper {:?} holds the segment {:?} placed while it drained",
            member.keeper,
            segment.id
        );
        holders += usize::from(held);
    }
    assert!(
        holders >= QUORUM,
        "seed {seed}: S-a violation — only {holders} members hold the installed segment {:?}",
        segment.id
    );
}

/// The cell name in the scale cell's hint keys.
const HINT_CELL: &str = "c";
/// The hints' clock in the scale cell: a live hint expires long after it, a
/// withdrawn one before it.
const HINT_NOW: u64 = 2;
const HINT_LIVE: u64 = u64::MAX / 2;
const HINT_GONE: u64 = 1;

/// What a keeper of the scale cell last advertised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Advert {
    Unpublished,
    Active,
    Draining,
    Withdrawn,
}

/// The scale cell: keepers and their hints, and the churn applied to them.
struct ScaleCell {
    keepers: MemoryKeepers,
    store: Arc<MemoryHints>,
    zones: Vec<Zone>,
    zone_of: HashMap<KeeperId, Zone>,
    adverts: BTreeMap<KeeperId, Advert>,
    /// Keepers draining now (`MemoryKeepers::drain`), advertised or not.
    draining: BTreeSet<KeeperId>,
    stopped: BTreeSet<KeeperId>,
}

impl ScaleCell {
    /// `keeper` publishes `advert` (a withdrawal is a hint already expired).
    async fn publish(&mut self, keeper: KeeperId, advert: Advert, rng: &mut Rng) {
        let (state, expires) = match advert {
            Advert::Draining => (HintState::Draining, HINT_LIVE),
            Advert::Withdrawn => (HintState::Active, HINT_GONE),
            Advert::Active | Advert::Unpublished => (HintState::Active, HINT_LIVE),
        };
        let hint = KeeperHint::of(
            keeper,
            self.zone_of[&keeper].clone(),
            format!("{:032x}", keeper.0),
            state,
            expires,
            1_000,
        )
        .with_load(rng.next_u64() % 5, 100);
        self.store
            .join(HINT_CELL, &hint, HINT_NOW)
            .await
            .expect("memory hints publish");
        self.adverts.insert(keeper, advert);
    }

    /// Keepers a fresh refresh could place on in `zone`.
    fn placeable_in(&self, zone: &Zone) -> usize {
        self.adverts
            .iter()
            .filter(|(keeper, advert)| {
                **advert == Advert::Active
                    && &self.zone_of[*keeper] == zone
                    && !self.draining.contains(*keeper)
                    && !self.stopped.contains(*keeper)
            })
            .count()
    }

    /// Keepers that may leave service now: advertised `Active`, not draining
    /// or stopped, in a zone that keeps at least two placeable.
    fn removable(&self) -> Vec<KeeperId> {
        self.adverts
            .iter()
            .filter(|(keeper, advert)| {
                **advert == Advert::Active
                    && !self.draining.contains(*keeper)
                    && !self.stopped.contains(*keeper)
                    && self.placeable_in(&self.zone_of[*keeper]) > 2
            })
            .map(|(keeper, _)| *keeper)
            .collect()
    }

    fn pick(candidates: &[KeeperId], rng: &mut Rng) -> Option<KeeperId> {
        (!candidates.is_empty()).then(|| candidates[rng.below(candidates.len())])
    }

    /// `n` keepers not advertising join `Active`.
    async fn join(&mut self, n: usize, rng: &mut Rng) {
        for _ in 0..n {
            let absent: Vec<KeeperId> = self
                .adverts
                .iter()
                .filter(|(_, advert)| matches!(advert, Advert::Unpublished | Advert::Withdrawn))
                .map(|(keeper, _)| *keeper)
                .collect();
            let Some(keeper) = Self::pick(&absent, rng) else {
                return;
            };
            self.publish(keeper, Advert::Active, rng).await;
        }
    }

    /// One churn event: join, withdraw, drain (advertised two times in three,
    /// else behind a stale `Active` summary), undrain, crash or restart.
    async fn churn(&mut self, rng: &mut Rng) {
        match rng.below(6) {
            0 | 1 => self.join(1, rng).await,
            2 => {
                if let Some(keeper) = Self::pick(&self.removable(), rng) {
                    self.publish(keeper, Advert::Withdrawn, rng).await;
                }
            }
            3 => {
                if let Some(keeper) = Self::pick(&self.removable(), rng) {
                    self.keepers.drain(keeper, true);
                    self.draining.insert(keeper);
                    if rng.chance(2, 3) {
                        self.publish(keeper, Advert::Draining, rng).await;
                    }
                }
            }
            4 => {
                let draining: Vec<KeeperId> = self.draining.iter().copied().collect();
                if let Some(keeper) = Self::pick(&draining, rng) {
                    self.keepers.drain(keeper, false);
                    self.draining.remove(&keeper);
                    if self.adverts[&keeper] != Advert::Withdrawn {
                        self.publish(keeper, Advert::Active, rng).await;
                    }
                }
            }
            _ => {
                let stopped: Vec<KeeperId> = self.stopped.iter().copied().collect();
                if rng.chance(1, 2)
                    && let Some(keeper) = Self::pick(&stopped, rng)
                {
                    self.keepers.restart(keeper);
                    // A restart keeps the draining flag only if set again.
                    if self.draining.contains(&keeper) {
                        self.keepers.drain(keeper, true);
                    }
                    self.stopped.remove(&keeper);
                } else if let Some(keeper) = Self::pick(&self.removable(), rng) {
                    self.keepers.stop(keeper);
                    self.stopped.insert(keeper);
                }
            }
        }
    }
}

/// S-a and S-b on a second cell placed from keeper hints. Keepers join,
/// withdraw, drain, crash and restart between rounds; on one seed in eight
/// each zone holds more than `MAX_BUCKET_MEMBERS` keepers, so buckets split
/// mid-seed as they join. Each round: a counted refresh (then a repeated,
/// steady one), the placement cost, a placement (S-a), a counted witness, and
/// a fresh `MemberLookup` of every placed segment's members.
async fn scale_churn(seed: u64, counts: &mut LocalCounts) {
    let mut rng = Rng::new(seed ^ 0x5343_414c_455f_7631);
    let splits = seed % 8 == 5;
    let per_zone: u128 = if splits {
        66 + rng.below(6) as u128
    } else {
        5 + rng.below(6) as u128
    };
    let keepers = MemoryKeepers::new(per_zone * 3, 3, Q.as_millis() as u64)
        .in_cell(cell())
        .expect("in_cell");
    let zones: Vec<Zone> = (0..3)
        .map(|z| Zone::new(format!("z{z}")).unwrap())
        .collect();
    let members = keepers.members();
    let mut cell_state = ScaleCell {
        keepers: keepers.clone(),
        store: Arc::new(MemoryHints::new()),
        zones: zones.clone(),
        zone_of: members.iter().map(|m| (m.keeper, m.zone.clone())).collect(),
        adverts: members
            .iter()
            .map(|m| (m.keeper, Advert::Unpublished))
            .collect(),
        draining: BTreeSet::new(),
        stopped: BTreeSet::new(),
    };
    // Most keepers advertise at first; the rest join mid-seed (past 64 per
    // zone on split seeds).
    let initial = if splits {
        62
    } else {
        per_zone - 1 - rng.below(2) as u128
    };
    for member in &members {
        let rank_in_zone = (member.keeper.0 - 1) / 3;
        if rank_in_zone < initial {
            cell_state
                .publish(member.keeper, Advert::Active, &mut rng)
                .await;
        }
    }

    let port = CountingPort::new(keepers.port(
        key_of(7),
        NodeId(1_000 + u128::from(seed % 997)),
        cell(),
        pool(),
    ));
    let hints = CountingRegisters::new(cell_state.store.clone());
    let mut cfg = LogConfig::new(Q);
    cfg.call_timeout = Duration::from_millis(40);
    cfg.retries = 2;
    let node_buckets = logkeeper::NODE_BUCKETS;
    let log = Log::new(
        port.clone(),
        Arc::new(MemoryRegisters::new()),
        Arc::new(logkeeper_testkit::MemorySegmentKeys::new()),
        KeeperSet::new(Vec::new()),
        cell(),
        logkeeper_testkit::test_domain(),
        pool(),
        cfg,
        keepers.identities(),
        Arc::new(NoRoots),
    )
    .expect("scale log");
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    let mut depths = BucketDepths::default();
    let mut placed: Vec<SegmentRef> = Vec::new();

    let rounds = 3 + rng.below(3);
    for round in 0..rounds {
        if splits {
            let n = 4 + rng.below(6);
            cell_state.join(n, &mut rng).await;
        }
        for _ in 0..1 + rng.below(3) {
            cell_state.churn(&mut rng).await;
        }

        // S-b: the refresh after churn, then the same refresh repeated.
        hints.counts.take();
        let read = node_hints(
            hints.as_ref(),
            HINT_CELL,
            &zones,
            log.node(),
            node_buckets,
            &mut depths,
            HINT_NOW,
        )
        .await
        .expect("memory hints read");
        check_hint_refresh(seed, &hints.counts.take(), node_buckets, zones.len(), false);
        check_refresh_size(seed, &read, &zones, node_buckets);
        let again = node_hints(
            hints.as_ref(),
            HINT_CELL,
            &zones,
            log.node(),
            node_buckets,
            &mut depths,
            HINT_NOW,
        )
        .await
        .expect("memory hints read");
        check_hint_refresh(seed, &hints.counts.take(), node_buckets, zones.len(), true);
        assert_eq!(
            again, read,
            "seed {seed}: S-b violation — a repeated refresh with nothing changed read other hints"
        );
        counts.scale_refreshes += 2;
        let set = keeper_set_ranked(&read, HINT_NOW);
        check_placement_cost(seed, &set, zones.len(), &mut rng);
        log.set_keepers(set);

        // S-a: place one segment.
        let db = DbRef {
            cell: cell(),
            pool: pool(),
            db: DbId((2u128 << 100) | (u128::from(seed) << 8) | round as u128),
        };
        if let Ok(cold) = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"scale")))
            .await
        {
            let draining_now = cell_state.draining.clone();
            match log
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
            {
                Ok(sealed) => {
                    let (head, writer) = sealed.into_parts();
                    drop(writer);
                    if let Some(segment) = hot_seg(&head.value) {
                        check_placement_avoids_draining(
                            seed,
                            &cell_state.keepers,
                            &segment,
                            &draining_now,
                            &read,
                        );
                        placed.push(segment);
                        counts.scale_placements += 1;
                    }
                }
                Err(_) => counts.scale_placements_failed += 1,
            }
        }

        // S-b: one witness round's fan-out.
        let asked_before = port.counts.get("witness");
        let _ = log.witness(&scope, rng.nonce32()).await;
        check_witness_fanout(seed, port.counts.get("witness") - asked_before);
        counts.scale_witness_rounds += 1;

        // S-a and S-b: every placed segment's members, from a node that never
        // sampled their buckets.
        for segment in &placed {
            check_member_lookup(seed, &cell_state, segment, counts).await;
        }
    }
}

/// S-a: each member of `segment` whose hint is live resolves through a fresh
/// `MemberLookup` (no bucket sampled, no address cached) to its own keeper and
/// zone, then from its cache. S-b: at most `MEMBER_LOOKUP_READS` GETs per
/// zone each, none from the cache, and nothing but GETs.
async fn check_member_lookup(
    seed: u64,
    cell_state: &ScaleCell,
    segment: &SegmentRef,
    counts: &mut LocalCounts,
) {
    let hints = CountingRegisters::new(cell_state.store.clone());
    let lookup = MemberLookup::new(
        hints.clone(),
        CellId::new(HINT_CELL).unwrap(),
        cell_state.zones.clone(),
    );
    let bound = cell_state.zones.len() * logkeeper_law::MEMBER_LOOKUP_READS as usize;
    for member in &segment.genesis.members {
        let before = hints.counts.get("get");
        let found = lookup
            .hint(member.keeper, HINT_NOW)
            .await
            .expect("memory hints lookup");
        let gets = hints.counts.get("get") - before;
        assert!(
            gets <= bound,
            "seed {seed}: S-b violation — looking up member {:?} took {gets} GETs, more than MEMBER_LOOKUP_READS × zones = {bound}",
            member.keeper
        );
        counts.scale_lookups += 1;
        if !matches!(
            cell_state.adverts.get(&member.keeper),
            Some(Advert::Active | Advert::Draining)
        ) {
            continue;
        }
        let hint = found.unwrap_or_else(|| {
            panic!(
                "seed {seed}: S-a violation — member {:?} of placed segment {:?} has a live hint, but a node that never sampled its bucket cannot resolve it",
                member.keeper, segment.id
            )
        });
        assert!(
            hint.keeper == member.keeper && hint.zone == member.zone,
            "seed {seed}: S-a violation — member {member:?} resolved to {hint:?}"
        );
        let cached_before = hints.counts.get("get");
        let again = lookup
            .hint(member.keeper, HINT_NOW)
            .await
            .expect("memory hints lookup");
        assert!(
            again.is_some() && hints.counts.get("get") == cached_before,
            "seed {seed}: S-b violation — a resolved member {:?} was looked up again before its TTL",
            member.keeper
        );
    }
    let kinds = hints.counts.snapshot();
    assert!(
        kinds.keys().all(|kind| *kind == "get"),
        "seed {seed}: S-b violation — a member lookup did more than GET: {kinds:?}"
    );
}

/// Runs one deterministic chaos simulation for `seed`.
fn run_seed(seed: u64) -> LocalCounts {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("tokio current_thread runtime");

    rt.block_on(async move { run_seed_async(seed).await })
}

struct ChaosCluster {
    seed: u64,
    keepers: MemoryKeepers,
    ports: Vec<Arc<CountingPort>>,
    nodes: Vec<Log>,
    verifier: Arc<logkeeper_testkit::TestIdentities>,
    scope: Scope,
}

impl ChaosCluster {
    fn partition(&self, rng: &mut Rng, counts: &mut LocalCounts) {
        let Self { keepers, nodes, .. } = self;
        let members = keepers.members();
        let k = members[rng.below(members.len())].keeper;
        let node_num = (1 + rng.below(nodes.len())) as u8;
        let cut = rng.chance(1, 2);
        keepers.cut(key_of(node_num), k, cut);
        if cut {
            counts.partitions += 1;
        }
        if rng.chance(1, 4) {
            keepers.delay(k, Duration::from_millis(rng.below(12) as u64));
        }
        if rng.chance(1, 6) {
            keepers.drop_beacons(1);
        }
    }
}

#[derive(Default)]
struct KeeperFaults {
    down_keepers: HashSet<KeeperId>,
    wal_wiped_keeper: Option<KeeperId>,
    wal_archive: HashMap<(SegmentId, Lsn), Record>,
    wal_writers: HashMap<SegmentId, KeyDigest>,
    prev_witness_by_keeper: HashMap<KeeperId, i64>,
}

impl KeeperFaults {
    fn snapshot(&mut self, cluster: &ChaosCluster) {
        snapshot_keeper_wals(
            cluster.seed,
            &cluster.keepers,
            &mut self.wal_archive,
            &mut self.wal_writers,
        );
    }

    fn crash_or_restart(
        &mut self,
        cluster: &ChaosCluster,
        rng: &mut Rng,
        counts: &mut LocalCounts,
    ) {
        let keepers = &cluster.keepers;
        let members = keepers.members();
        let pick = members[rng.below(members.len())].keeper;
        if self.down_keepers.contains(&pick) {
            let can_wipe_wal = self.wal_wiped_keeper.is_none() && rng.chance(1, 3);
            if can_wipe_wal {
                self.snapshot(cluster);
                keepers.restart_without_wal(pick);
                self.wal_wiped_keeper = Some(pick);
                counts.wal_wipes += 1;
            } else {
                keepers.restart(pick);
            }
            self.down_keepers.remove(&pick);
        } else if self.down_keepers.len() < 2 {
            keepers.stop(pick);
            self.down_keepers.insert(pick);
            counts.crashes += 1;
        }
    }

    fn heal(&mut self, cluster: &ChaosCluster) {
        let keepers = &cluster.keepers;
        for member in keepers.members() {
            for node in 1u8..=3 {
                keepers.cut(key_of(node), member.keeper, false);
            }
            keepers.delay(member.keeper, Duration::ZERO);
            keepers.skew(member.keeper, 0);
            if self.down_keepers.contains(&member.keeper) {
                keepers.restart(member.keeper);
            }
        }
        self.down_keepers.clear();
    }

    async fn skew_clock(
        &mut self,
        cluster: &ChaosCluster,
        rng: &mut Rng,
        counts: &mut LocalCounts,
    ) {
        let ChaosCluster {
            seed,
            keepers,
            ports,
            nodes,
            verifier,
            scope,
        } = cluster;
        let seed = *seed;
        let members = keepers.members();
        let k = members[rng.below(members.len())].keeper;
        let max_step_us = MAX_WITNESS_STEP.as_micros() as i64;
        let delta_us: i64 = match rng.below(4) {
            0 => -((1 + rng.below(30)) as i64) * 1_000_000,
            1 => ((1 + rng.below(5)) as i64) * 1_000_000,
            2 => 0,
            _ => max_step_us + 60_000_000,
        };
        keepers.skew(k, delta_us);
        let n_idx = rng.below(nodes.len());
        let nonce = rng.nonce32();
        let asked_before = ports[n_idx].counts.get("witness");
        let witness_res = nodes[n_idx].witness(scope, nonce).await;
        check_witness_fanout(seed, ports[n_idx].counts.get("witness") - asked_before);
        if let Ok(witnessed) = witness_res {
            counts.witnesses_ok += 1;
            assert_eq!(
                witnessed.check(&cell(), &nonce, verifier.as_ref()),
                Ok(witnessed.time.clone()),
            );
            let min_ans = witnessed
                .answers
                .iter()
                .map(|a| a.at_us)
                .min()
                .expect("non-empty answers");
            assert_eq!(witnessed.time.lo, min_ans);
            for ans in &witnessed.answers {
                if let Some(&prev) = self.prev_witness_by_keeper.get(&ans.keeper) {
                    assert!(
                        ans.at_us >= prev,
                        "seed {seed}: I6 violation — keeper {:?} witness regressed: {} < {}",
                        ans.keeper,
                        ans.at_us,
                        prev
                    );
                }
                self.prev_witness_by_keeper.insert(ans.keeper, ans.at_us);
            }
        }
        if delta_us > max_step_us {
            keepers.skew(k, 0);
        }
    }
}

async fn exercise_key_home_outages(
    seed: u64,
    segment_keys: &ChaosSegmentKeys,
    active: Option<&SegmentRef>,
    rng: &mut Rng,
    counts: &mut LocalCounts,
) {
    // Sub-fault 1: KMS unavailable — cached KEK keeps serving; uncached refuses!
    if rng.chance(1, 3)
        && let Some(seg) = active
    {
        segment_keys.set_kms_down(true);
        counts.kms_outages += 1;
        // Cached KEK must still allow `get` on existing segment!
        let cached_get = segment_keys.get(seg.db(), seg.id).await;
        assert!(
            cached_get.is_ok(),
            "seed {seed}: cached pool KEK failed while KMS down: {cached_get:?}"
        );
        // Fresh uncached SegmentKeys instance MUST refuse while KMS is down!
        segment_keys
            .assert_uncached_refuses_when_kms_down(seg.db(), seg.id)
            .await;
        segment_keys.set_kms_down(false);
    }

    // Sub-fault 2: Secondary key bucket down — reads fall back to primary & succeed,
    // writes/deletes fail closed!
    if rng.chance(1, 3)
        && let Some(seg) = active
    {
        segment_keys.set_secondary_down(true);
        counts.secondary_outages += 1;
        // Read via primary must still succeed (even uncached!).
        assert!(
            segment_keys.get(seg.db(), seg.id).await.is_ok(),
            "seed {seed}: key home read failed when only secondary bucket was down"
        );
        // Create must fail closed while secondary is down!
        let dummy_key = Key32::random().unwrap();
        let dummy_id = SegmentId(rng.next_u64() as u128 | (1u128 << 127));
        assert!(
            segment_keys
                .create(seg.db(), dummy_id, HeadVersion(0), &dummy_key)
                .await
                .is_err(),
            "seed {seed}: key home create succeeded with secondary bucket down!"
        );
        segment_keys.set_secondary_down(false);
    }
}

async fn run_seed_async(seed: u64) -> LocalCounts {
    let mut rng = Rng::new(seed);
    let mut counts = LocalCounts::default();

    let n_keepers: u128 = if seed.is_multiple_of(2) { 3 } else { 6 };
    let keepers = MemoryKeepers::new(n_keepers, 3, Q.as_millis() as u64)
        .in_cell(cell())
        .expect("in_cell");
    let ledger = Arc::new(Mutex::new(TruthLedger::default()));
    let registers = Arc::new(ChaosRegisters::new(seed, ledger.clone()));
    let segment_keys = Arc::new(ChaosSegmentKeys::new(seed, ledger.clone()).await);
    let roots = Arc::new(MapRoots::new());
    let verifier = keepers.identities();

    let mut cfg = LogConfig::new(Q);
    cfg.call_timeout = Duration::from_millis(40);
    cfg.fresh_deadline = Duration::from_millis(200);
    cfg.retries = 2;

    // S-b: each node's requests are counted by kind (`CountingPort`).
    let ports: Vec<Arc<CountingPort>> = (1u8..=3)
        .map(|n| CountingPort::new(keepers.port(key_of(n), NodeId(u128::from(n)), cell(), pool())))
        .collect();
    let nodes: Vec<Log> = ports
        .iter()
        .map(|port| {
            let log = Log::new(
                port.clone(),
                registers.clone(),
                segment_keys.clone(),
                KeeperSet::new(keepers.members()),
                cell(),
                logkeeper_testkit::test_domain(),
                pool(),
                cfg.clone(),
                verifier.clone(),
                roots.clone(),
            )
            .expect("log");
            log
        })
        .collect();

    let db = DbRef {
        cell: cell(),
        pool: pool(),
        db: DbId(u128::from(seed) * 2 + 1),
    };
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };

    let cluster = ChaosCluster {
        seed,
        keepers,
        ports,
        nodes,
        verifier,
        scope,
    };
    let ChaosCluster {
        keepers,
        ports,
        nodes,
        verifier,
        scope,
        ..
    } = &cluster;
    let mut faults = KeeperFaults::default();

    let mut clock_tick: u64 = 0;
    let mut next_tick = || {
        clock_tick += 1;
        clock_tick
    };
    let mut calls: Vec<Call> = Vec::new();

    // Create + initial wake.
    let inv = next_tick();
    let cold = nodes[0]
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"empty")))
        .await
        .expect("create");
    calls.push(Call {
        invoked: inv,
        returned: next_tick(),
        db: db.clone(),
        op: Op::Create,
        outcome: Outcome::Head(cold.clone()),
    });

    // (b) Occasionally inject a K_S create failure or ambiguous timeout BEFORE the initial Hot CAS:
    // verify no segment becomes head without its key and head stays at Cold v1.
    if seed % 7 == 1 {
        let fault = if seed % 14 == 1 {
            KeyCreateFault::Fail
        } else {
            KeyCreateFault::AmbiguousTimeout
        };
        segment_keys.arm_create(fault);
        counts.key_create_faults += 1;
        let err = nodes[0]
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap_err();
        // Genesis was sent before the key create failed: the outcome is
        // unknown (Unreachable is definite only when nothing was sent).
        assert!(matches!(err, WriteError::Unknown(_)), "{err:?}");
        let still_cold = nodes[0].head(&db).await.unwrap().unwrap();
        assert_eq!(still_cold.version, cold.version);
        assert!(matches!(still_cold.value, Head::Cold(_)));
    }

    // Every writer a seal handed this test, by segment: a stale one stays
    // held so its appends can be checked refused.
    let mut writers: HashMap<SegmentId, Box<dyn Writer>> = HashMap::new();
    let inv = next_tick();
    let initial_hot = nodes[0]
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .expect("initial wake");
    let initial_hot = keep_writer(&mut writers, initial_hot);
    calls.push(Call {
        invoked: inv,
        returned: next_tick(),
        db: db.clone(),
        op: Op::Seal {
            expected: cold.version,
            kind: "hot".into(),
        },
        outcome: Outcome::Head(initial_hot.clone()),
    });
    counts.seals_ok += 1;

    // Ground-truth simulation state.
    let mut acked: BTreeMap<Lsn, Record> = BTreeMap::new();
    let mut high_water_acked = Lsn(0);
    let mut prev_fresh_target = Lsn(0);
    let mut segment_writers: HashMap<SegmentId, KeyDigest> = HashMap::new();

    let mut active_writer_idx: usize = 0;
    let mut active_seg: Option<SegmentRef> = hot_seg(&initial_hot.value);
    let mut active_next_lsn = Lsn(1);
    let mut current_version: HeadVersion = initial_hot.version;

    let mut known_segments: Vec<SegmentRef> = Vec::new();
    let mut superseded_segments: HashMap<SegmentId, Lsn> = HashMap::new();
    let mut dropped_segments: HashSet<SegmentId> = HashSet::new();
    if let Some(s) = &active_seg {
        known_segments.push(s.clone());
    }

    let mut stale_handles: Vec<(usize, SegmentRef, Lsn)> = Vec::new();
    let mut stale_versions: Vec<HeadVersion> = vec![cold.version];

    let mut latest_cp: Option<Checkpoint> = None;
    let mut latest_cp_root: Option<(Bytes, Lsn, Digest32)> = None;
    let mut verified_checkpoints: Vec<Checkpoint> = Vec::new();
    let mut covered_by_checkpoint = Lsn(0);

    let mut declared_loss_durable: Option<Lsn> = None;
    let mut root_seq: u64 = 0;
    let mut forked_child_checked = false;
    let mut parked_once = false;
    // HEADS-v1 (H-a, H-b, H-c): their own generator, so the scenario each
    // seed drew before them is unchanged.
    let mut hrng = Rng::new(seed ^ 0x4845_4144_535f_7631);
    let mut seal_ledger = SealLedger::default();

    // (d) On 1 in 25 seeds, immediately test `Lost.durable == DurablePoint::Empty`
    // on a never-flushed created database (before any checkpoint exists).
    if seed % 25 == 24
        && let Some(seg) = active_seg.clone()
    {
        if let Some(writer) = writers.get(&seg.id) {
            let _ = async {
                writer
                    .send(Lsn(1), vec![Record::plain(b"unflushed".to_vec(), [0; 32])])?.await
            }.await;
        }
        let k0 = seg.genesis.members[0].keeper;
        let k1 = seg.genesis.members[1].keeper;
        keepers.stop(k0);
        keepers.stop(k1);
        faults.down_keepers.insert(k0);
        faults.down_keepers.insert(k1);
        let head = nodes[0].head(&db).await.unwrap().unwrap();
        let lost = nodes[0]
            .seal(
                &db,
                head.version,
                Next::End(Ending::Lost {
                    evidence: LossEvidence {
                        keepers: vec![k0, k1],
                        statement: Bytes::from_static(b"never-flushed-empty-birth-loss"),
                    },
                    durable: None,
                    successor: None,
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("seed {seed}: never-flushed declared loss refused: {e:?}"))
            .into_head();
        match &lost.value {
            Head::End {
                cause: EndCause::Lost { successor: None },
                basis:
                    RootBasis::Lost {
                        durable: DurablePoint::Empty,
                        ..
                    },
                end,
                ..
            } => assert_eq!(*end, Lsn(0)),
            other => panic!("seed {seed}: expected Lost(Empty), got {other:?}"),
        }
        counts.declared_losses += 1;
        counts.birth_lost_ok += 1;
        declared_loss_durable = Some(Lsn(0));
    }

    let steps = 20 + rng.below(14);
    // H-b: on one seed in three a rogue writer equivocates at a random step.
    let rogue_step = (seed % 3 == 1).then(|| hrng.below(steps));
    let mut rogue_done = false;
    for step in 0..steps {
        if declared_loss_durable.is_some() {
            break;
        }
        if rogue_step == Some(step) {
            inject_equivocation(seed, keepers, &mut seal_ledger, &mut hrng, &mut counts).await;
            rogue_done = true;
        }
        let action = rng.below(100);

        match action {
            // 0..24: Active writer appends 1..=3 records + optional Committed checkpoint.
            0..24 => {
                let Some(seg) = active_seg.clone() else {
                    continue;
                };
                // No writer when the seal that installed the segment was
                // ambiguous (it landed, but no capability came back).
                if !writers.contains_key(&seg.id) {
                    continue;
                }
                let w_idx = active_writer_idx;
                let batch_len = 1 + rng.below(3);
                let mut batch = Vec::with_capacity(batch_len);
                for j in 0..batch_len {
                    let pos = active_next_lsn.0 + j as u64;
                    let mut payload = Vec::with_capacity(16);
                    payload.extend_from_slice(&seed.to_le_bytes());
                    payload.extend_from_slice(&pos.to_le_bytes());
                    let rec = if rng.chance(1, 5) {
                        Record::masking(payload, [0; 32])
                    } else {
                        Record::plain(payload, [0; 32])
                    };
                    batch.push(rec);
                }
                if rng.chance(1, 4) && stale_handles.len() < 12 {
                    stale_handles.push((w_idx, seg.clone(), active_next_lsn));
                }
                let at = active_next_lsn;
                let inv = next_tick();
                let res = async { writers[&seg.id].send(at, batch.clone())?.await }.await;
                let ret = next_tick();
                match res {
                    Ok(app) => {
                        counts.appends_ok += 1;
                        if let Some(&prev_w) = segment_writers.get(&seg.id) {
                            assert_eq!(
                                prev_w,
                                nodes[w_idx].key(),
                                "seed {seed}: I3 violation — two writers acked on {:?}",
                                seg.id
                            );
                        } else {
                            segment_writers.insert(seg.id, nodes[w_idx].key());
                        }
                        ledger.lock().note_append(seg.id, app.end);
                        seal_ledger.note_batch(&seg, at, app.end, app.chain);
                        for (j, rec) in batch.into_iter().enumerate() {
                            let pos = Lsn(at.0 + j as u64);
                            if let Some(prev) = acked.insert(pos, rec.clone()) {
                                assert_eq!(prev, rec, "seed {seed}: payload mismatch at {pos:?}");
                            }
                        }
                        high_water_acked = high_water_acked.max(app.end);
                        active_next_lsn = Lsn(app.end.0 + 1);
                        calls.push(Call {
                            invoked: inv,
                            returned: ret,
                            db: db.clone(),
                            op: Op::Append {
                                segment: seg.id,
                                at,
                                count: batch_len as u64,
                            },
                            outcome: Outcome::Appended(app.end),
                        });
                        if rng.chance(1, 2) {
                            root_seq += 1;
                            let root_bytes = Bytes::from(format!("r-{seed}-{root_seq}"));
                            let last_masking = acked
                                .range(..=app.end)
                                .rev()
                                .find(|(_, r)| r.masking)
                                .map(|(p, _)| *p)
                                .unwrap_or(Lsn(0));
                            if let Ok(cp) = writers[&seg.id].checkpoint(
                                app.end,
                                root_digest(&root_bytes),
                                last_masking,
                            ) {
                                roots.put(
                                    root_bytes.clone(),
                                    db.clone(),
                                    app.end,
                                    app.chain,
                                    RootBasis::Checkpoint(Box::new(cp.clone())),
                                );
                                cp.verify(verifier.as_ref(), roots.as_ref())
                                    .unwrap_or_else(|e| {
                                        panic!("seed {seed}: checkpoint verify failed: {e:?}")
                                    });
                                if let CheckpointEvidence::Committed {
                                    genesis,
                                    batch_seal,
                                } = &cp.evidence
                                {
                                    seal_ledger.observe(seed, "checkpoint", genesis, batch_seal);
                                    counts.seals_observed += 1;
                                }
                                verify_checkpoint_matches_keeper_bytes(
                                    seed,
                                    keepers,
                                    &cp,
                                    &faults.wal_archive,
                                );
                                ledger.lock().note_verified_checkpoint(&db, cp.through);
                                counts.checkpoints_verified += 1;
                                covered_by_checkpoint = covered_by_checkpoint.max(cp.through);
                                latest_cp_root = Some((root_bytes, app.end, app.chain));
                                latest_cp = Some(cp.clone());
                                verified_checkpoints.push(cp);
                            }
                        }
                        // H-a and H-c mid-run, under whatever faults are armed.
                        if hrng.chance(1, 3) {
                            let reader = &nodes[hrng.below(nodes.len())];
                            check_seal_reads(
                                seed,
                                &mut seal_ledger,
                                reader,
                                &seg,
                                &mut hrng,
                                &mut counts,
                            )
                            .await;
                            if let Some(t) = seal_ledger.pick_target(seg.id, &mut hrng) {
                                check_seal_holding(
                                    seed,
                                    &mut seal_ledger,
                                    reader,
                                    &*writers[&seg.id],
                                    &seg,
                                    t,
                                    &mut counts,
                                )
                                .await;
                            }
                        }
                    }
                    Err(err) => {
                        calls.push(Call {
                            invoked: inv,
                            returned: ret,
                            db: db.clone(),
                            op: Op::Append {
                                segment: seg.id,
                                at,
                                count: batch_len as u64,
                            },
                            outcome: Outcome::Failed(err),
                        });
                    }
                }
            }

            // 24..35: Fresh read (Invariant 2: linearizability).
            24..35 => {
                let r_idx = rng.below(nodes.len());
                let acked_before = high_water_acked;
                let fresh_before = prev_fresh_target;
                let inv = next_tick();
                let res = nodes[r_idx].fresh(&db).await;
                let ret = next_tick();
                match res {
                    Ok(Fresh::Hot { query, .. }) => {
                        counts.fresh_ok += 1;
                        assert!(!query.fenced && query.committed());
                        assert!(
                            query.target >= acked_before && query.target >= fresh_before,
                            "seed {seed}: I2 violation: target {:?} < acked {:?} or prev {:?}",
                            query.target,
                            acked_before,
                            fresh_before
                        );
                        prev_fresh_target = prev_fresh_target.max(query.target);
                        calls.push(Call {
                            invoked: inv,
                            returned: ret,
                            db: db.clone(),
                            op: Op::Fresh,
                            outcome: Outcome::Cut(query.target),
                        });
                    }
                    Ok(Fresh::Settled(head)) => {
                        counts.fresh_ok += 1;
                        let rec = head.value.recorded();
                        if !matches!(
                            head.value,
                            Head::End {
                                cause: EndCause::Lost { .. },
                                ..
                            }
                        ) {
                            assert!(rec >= acked_before && rec >= fresh_before);
                            prev_fresh_target = prev_fresh_target.max(rec);
                        }
                        calls.push(Call {
                            invoked: inv,
                            returned: ret,
                            db: db.clone(),
                            op: Op::Fresh,
                            outcome: Outcome::Cut(rec),
                        });
                    }
                    Err(err) => {
                        calls.push(Call {
                            invoked: inv,
                            returned: ret,
                            db: db.clone(),
                            op: Op::Fresh,
                            outcome: Outcome::Failed(err.into()),
                        });
                    }
                }
            }

            // 35..44: Paused / stale writer resumes (including pre-park writers!).
            35..44 => {
                if !stale_handles.is_empty() {
                    let pick = rng.below(stale_handles.len());
                    let (w_idx, old_seg, old_lsn) = stale_handles[pick].clone();
                    counts.stale_writer_attempts += 1;
                    let is_superseded = superseded_segments.contains_key(&old_seg.id);
                    let inv = next_tick();
                    let res = match writers.get(&old_seg.id) {
                        Some(writer) => {
                            async {
                                writer
                                    .send(old_lsn, vec![Record::plain(b"stale".to_vec(), [0; 32])])?.await
                            }.await
                        }
                        // Never held (an ambiguous install): nothing can append.
                        None => Err(WriteError::Definite(Refusal::NotWriter)),
                    };
                    let ret = next_tick();
                    match res {
                        Ok(app) => {
                            assert!(
                                !is_superseded,
                                "seed {seed}: stale/pre-park writer acked on superseded segment {:?}",
                                old_seg.id
                            );
                            if let Some(&prev_w) = segment_writers.get(&old_seg.id) {
                                assert_eq!(prev_w, nodes[w_idx].key());
                            } else {
                                segment_writers.insert(old_seg.id, nodes[w_idx].key());
                            }
                            ledger.lock().note_append(old_seg.id, app.end);
                            seal_ledger.note_batch(&old_seg, old_lsn, app.end, app.chain);
                            acked.insert(old_lsn, Record::plain(b"stale".to_vec(), [0; 32]));
                            high_water_acked = high_water_acked.max(app.end);
                            if active_seg.as_ref().map(|s| s.id) == Some(old_seg.id) {
                                active_next_lsn = active_next_lsn.max(Lsn(app.end.0 + 1));
                            }
                            calls.push(Call {
                                invoked: inv,
                                returned: ret,
                                db: db.clone(),
                                op: Op::Append {
                                    segment: old_seg.id,
                                    at: old_lsn,
                                    count: 1,
                                },
                                outcome: Outcome::Appended(app.end),
                            });
                        }
                        Err(err) => {
                            calls.push(Call {
                                invoked: inv,
                                returned: ret,
                                db: db.clone(),
                                op: Op::Append {
                                    segment: old_seg.id,
                                    at: old_lsn,
                                    count: 1,
                                },
                                outcome: Outcome::Failed(err),
                            });
                        }
                    }
                }
                if let Some(&old_ver) = stale_versions.first()
                    && old_ver < current_version
                {
                    let n_idx = rng.below(nodes.len());
                    let res = nodes[n_idx]
                        .seal(&db, old_ver, Next::Hot { checkpoint: None })
                        .await;
                    assert!(
                        res.is_err(),
                        "seed {seed}: seal at stale version {old_ver:?} < {current_version:?} succeeded"
                    );
                }
            }

            // 44..56: Concurrent reseal / handover WITH (a) register faults & (b) key create faults.
            44..56 => {
                if rng.chance(2, 3) {
                    tokio::time::sleep(Q + Duration::from_millis(10)).await;
                }
                let Ok(Some(head)) = nodes[0].head(&db).await else {
                    continue;
                };
                current_version = head.version;
                let a_idx = rng.below(nodes.len());
                let b_idx = (a_idx + 1 + rng.below(nodes.len() - 1)) % nodes.len();
                let cp_opt = match &head.value {
                    Head::Hot { .. } => latest_cp.clone(),
                    _ => None,
                };

                // Inject register faults (a) or key create faults (b) before the race!
                match rng.below(6) {
                    0 => {
                        registers.arm_put(PutFault::AmbiguousSucceeded);
                        if rng.chance(1, 2) {
                            // Also inject transient GET 5xx so put_head's settle-read fails,
                            // forcing the caller into CasOutcome::Ambiguous while the write
                            // actually committed in the register!
                            registers.arm_get_5xx(5);
                            counts.reg_5xx += 1;
                        }
                        counts.reg_ambig_ok += 1;
                    }
                    1 => {
                        registers.arm_put(PutFault::AmbiguousFailed);
                        counts.reg_ambig_fail += 1;
                    }
                    2 => {
                        registers.arm_put(PutFault::Transient5xx);
                        counts.reg_5xx += 1;
                    }
                    3 => {
                        segment_keys.arm_create(if rng.chance(1, 2) {
                            KeyCreateFault::Fail
                        } else {
                            KeyCreateFault::AmbiguousTimeout
                        });
                        counts.key_create_faults += 1;
                    }
                    _ => {}
                }

                counts.concurrent_races += 1;
                let inv = next_tick();
                let (ra, rb) = tokio::join!(
                    nodes[a_idx].seal(
                        &db,
                        head.version,
                        Next::Hot {
                            checkpoint: cp_opt.clone(),
                        }
                    ),
                    nodes[b_idx].seal(&db, head.version, Next::Hot { checkpoint: cp_opt }),
                );
                let ret = next_tick();
                registers.clear_faults();
                segment_keys.clear_faults();
                assert!(
                    !(ra.is_ok() && rb.is_ok()),
                    "seed {seed}: T1/I8 violation — BOTH concurrent seals won at {:?}",
                    head.version
                );

                // Reconcile ground truth from the strongly consistent head register
                // (crucial when an ambiguous CAS actually committed!).
                let after = nodes[0]
                    .head(&db)
                    .await
                    .expect("strong head")
                    .expect("head");
                if after.version > head.version {
                    assert_eq!(after.version, HeadVersion(head.version.0 + 1));
                    counts.seals_ok += 1;
                    stale_versions.push(head.version);
                    current_version = after.version;
                    if let Some(prev_seg) = active_seg.clone() {
                        if stale_handles.len() < 16 {
                            stale_handles.push((
                                active_writer_idx,
                                prev_seg.clone(),
                                active_next_lsn,
                            ));
                        }
                        if let Some(new_seg) = hot_seg(&after.value) {
                            let prev_end = new_seg.genesis.predecessor_end();
                            assert!(
                                prev_end >= high_water_acked,
                                "seed {seed}: durability violation on handover: {prev_end:?} < {high_water_acked:?}"
                            );
                            superseded_segments.insert(prev_seg.id, prev_end);
                            active_writer_idx = if new_seg.genesis.writer == key_of(1) {
                                0
                            } else if new_seg.genesis.writer == key_of(2) {
                                1
                            } else {
                                2
                            };
                            active_next_lsn = new_seg.genesis.base;
                            known_segments.push(new_seg.clone());
                            active_seg = Some(new_seg);
                        }
                    } else if let Some(new_seg) = hot_seg(&after.value) {
                        active_writer_idx = if new_seg.genesis.writer == key_of(1) {
                            0
                        } else if new_seg.genesis.writer == key_of(2) {
                            1
                        } else {
                            2
                        };
                        active_next_lsn = new_seg.genesis.base;
                        known_segments.push(new_seg.clone());
                        active_seg = Some(new_seg);
                    }
                    // Record winning seal outcome if caller saw Ok.
                    if let Ok(sealed) = ra.or(rb) {
                        let h = keep_writer(&mut writers, sealed);
                        calls.push(Call {
                            invoked: inv,
                            returned: ret,
                            db: db.clone(),
                            op: Op::Seal {
                                expected: head.version,
                                kind: "hot".into(),
                            },
                            outcome: Outcome::Head(h),
                        });
                    }
                }
            }

            // 56..64: (c) Park -> Cold (optional Reroot!) -> Wake on another node + stale pre-park writer!
            56..64 => {
                if parked_once || !faults.down_keepers.is_empty() {
                    continue;
                }
                let Some(seg) = active_seg.clone() else {
                    continue;
                };
                // Heal links briefly so park + wake completes deterministically.
                for m in keepers.members() {
                    for n in 1u8..=3 {
                        keepers.cut(key_of(n), m.keeper, false);
                    }
                }
                let pre_park_writer = active_writer_idx;
                let pre_park_seg = seg.clone();
                let pre_park_lsn = active_next_lsn;
                let Ok(Some(cur)) = nodes[pre_park_writer].head(&db).await else {
                    continue;
                };
                let pre_park_ver = cur.version;
                // Read exact tip chain for parking at E.
                let park_end = high_water_acked.max(seg.genesis.predecessor_end());
                let park_chain = if park_end >= seg.genesis.base {
                    match nodes[pre_park_writer]
                        .read(
                            &seg,
                            seg.genesis.base,
                            (park_end.0 - seg.genesis.base.0 + 1) as usize,
                        )
                        .await
                    {
                        Ok(p)
                            if p.committed == park_end
                                && p.records.last().map(|(l, _)| *l) == Some(park_end) =>
                        {
                            p.chain
                        }
                        _ => continue,
                    }
                } else {
                    chain_base(seg.id)
                };
                let park_mask = acked
                    .range(..=park_end)
                    .rev()
                    .find(|(_, r)| r.masking)
                    .map(|(p, _)| *p)
                    .unwrap_or(seg.genesis.masking_base);
                root_seq += 1;
                let park_root = Bytes::from(format!("park-{seed}-{root_seq}"));
                let inv = next_tick();
                let parked = match nodes[pre_park_writer]
                    .seal(
                        &db,
                        cur.version,
                        Next::Park {
                            root: park_root.clone(),
                            through: park_end,
                            chain: park_chain,
                            last_masking: park_mask,
                        },
                    )
                    .await
                {
                    Ok(h) => h.into_head(),
                    Err(_) => continue,
                };
                calls.push(Call {
                    invoked: inv,
                    returned: next_tick(),
                    db: db.clone(),
                    op: Op::Seal {
                        expected: cur.version,
                        kind: "park".into(),
                    },
                    outcome: Outcome::Head(parked.clone()),
                });
                counts.seals_ok += 1;
                parked_once = true;
                superseded_segments.insert(pre_park_seg.id, park_end);
                stale_versions.push(pre_park_ver);
                stale_handles.push((pre_park_writer, pre_park_seg.clone(), pre_park_lsn));

                // Extract the Sealed checkpoint from the parked Cold head, store root, verify!
                let parked_cp = match &parked.value {
                    Head::Cold(ColdImage {
                        basis: RootBasis::Checkpoint(cp),
                        cut: Cut { through, chain, .. },
                        ..
                    }) => {
                        roots.put(
                            park_root.clone(),
                            db.clone(),
                            *through,
                            *chain,
                            RootBasis::Checkpoint(cp.clone()),
                        );
                        cp.verify(verifier.as_ref(), roots.as_ref())
                            .unwrap_or_else(|e| {
                                panic!("seed {seed}: parked Sealed checkpoint failed verify: {e:?}")
                            });
                        verify_checkpoint_matches_keeper_bytes(
                            seed,
                            &keepers,
                            cp,
                            &faults.wal_archive,
                        );
                        ledger.lock().note_verified_checkpoint(&db, cp.through);
                        counts.checkpoints_verified += 1;
                        covered_by_checkpoint = covered_by_checkpoint.max(cp.through);
                        latest_cp_root = Some((park_root, *through, *chain));
                        latest_cp = Some((**cp).clone());
                        verified_checkpoints.push((**cp).clone());
                        (**cp).clone()
                    }
                    other => {
                        panic!("seed {seed}: park did not produce Cold(Checkpoint): {other:?}")
                    }
                };

                // (d) Cold Reroot (`RootBasis::Reroot { prev, leaves }`) on 50% of parks!
                let mut wake_from_ver = parked.version;
                let mut expected_wake_base = Lsn(park_end.0 + 1);
                if rng.chance(1, 2) {
                    let leaf1 = [0xA1; 32];
                    let leaf2 = [0xB2; 32];
                    let leaves = vec![leaf1, leaf2];
                    let rr_through = Lsn(park_end.0 + 2);
                    let rr_chain = chain_fold_leaves(parked_cp.chain, &leaves);
                    root_seq += 1;
                    let rr_root = Bytes::from(format!("reroot-{seed}-{root_seq}"));
                    let inv = next_tick();
                    let rerooted = nodes[(pre_park_writer + 1) % nodes.len()]
                        .seal(
                            &db,
                            parked.version,
                            Next::Reroot {
                                root: rr_root.clone(),
                                through: rr_through,
                                chain: rr_chain,
                                leaves: leaves.clone(),
                                last_masking: park_mask,
                            },
                        )
                        .await
                        .unwrap_or_else(|e| panic!("seed {seed}: cold reroot failed: {e:?}"))
                        .into_head();
                    calls.push(Call {
                        invoked: inv,
                        returned: next_tick(),
                        db: db.clone(),
                        op: Op::Seal {
                            expected: parked.version,
                            kind: "reroot".into(),
                        },
                        outcome: Outcome::Head(rerooted.clone()),
                    });
                    // Verify Reroot basis directly against the parked checkpoint!
                    rerooted
                        .value
                        .check_basis(&db, verifier.as_ref(), Some(roots.as_ref()))
                        .unwrap_or_else(|e| {
                            panic!("seed {seed}: Reroot check_basis failed: {e:?}")
                        });
                    assert!(matches!(
                        &rerooted.value,
                        Head::Cold(ColdImage {
                            basis: RootBasis::Reroot { .. },
                            ..
                        })
                    ));
                    roots.put(
                        rr_root,
                        db.clone(),
                        rr_through,
                        rr_chain,
                        match &rerooted.value {
                            Head::Cold(ColdImage { basis, .. }) => basis.clone(),
                            _ => unreachable!(),
                        },
                    );
                    counts.reroots_ok += 1;
                    counts.seals_ok += 1;
                    covered_by_checkpoint = covered_by_checkpoint.max(rr_through);
                    high_water_acked = high_water_acked.max(rr_through);
                    wake_from_ver = rerooted.version;
                    expected_wake_base = Lsn(rr_through.0 + 1);
                }

                // Wake on a DIFFERENT node!
                let new_w = (pre_park_writer + 1) % nodes.len();
                let inv = next_tick();
                let woke = nodes[new_w]
                    .seal(&db, wake_from_ver, Next::Hot { checkpoint: None })
                    .await
                    .unwrap_or_else(|e| panic!("seed {seed}: wake after park failed: {e:?}"));
                let woke = keep_writer(&mut writers, woke);
                calls.push(Call {
                    invoked: inv,
                    returned: next_tick(),
                    db: db.clone(),
                    op: Op::Seal {
                        expected: wake_from_ver,
                        kind: "hot".into(),
                    },
                    outcome: Outcome::Head(woke.clone()),
                });
                let woke_seg = hot_seg(&woke.value).expect("woke Hot");
                assert_eq!(woke_seg.genesis.base, expected_wake_base);
                active_writer_idx = new_w;
                active_seg = Some(woke_seg.clone());
                active_next_lsn = woke_seg.genesis.base;
                current_version = woke.version;
                known_segments.push(woke_seg);
                counts.seals_ok += 1;
                counts.parks_and_wakes += 1;

                // Stale pre-park writer IMMEDIATELY resumes and tries append, trim, and stale seal:
                // ALL MUST BE REFUSED!
                counts.stale_writer_attempts += 1;
                if let Some(writer) = writers.get(&pre_park_seg.id) {
                    assert!(
                        async {
                            writer
                                .send(
                                    pre_park_lsn,
                                    vec![Record::plain(b"pre-park".to_vec(), [0; 32])]
                                )?.await
                        }.await
                            .is_err(),
                        "seed {seed}: stale pre-park writer append succeeded!"
                    );
                }
                assert!(
                    nodes[pre_park_writer]
                        .seal(&db, pre_park_ver, Next::Hot { checkpoint: None },)
                        .await
                        .is_err(),
                    "seed {seed}: stale pre-park writer seal succeeded!"
                );
            }

            // 64..71: (d) Fork child (`RootBasis::Fork { parent, cap }`) + Lost(Fork) birth basis!
            64..71 => {
                if forked_child_checked || !faults.down_keepers.is_empty() {
                    continue;
                }
                let Some(parent_cp) = latest_cp.clone() else {
                    continue;
                };
                if parent_cp.through.0 == 0 {
                    continue;
                }
                forked_child_checked = true;
                for m in keepers.members() {
                    for n in 1u8..=3 {
                        keepers.cut(key_of(n), m.keeper, false);
                    }
                }
                let cap = Lsn(1 + (rng.next_u64() % parent_cp.through.0));
                let child_db = DbRef {
                    cell: cell(),
                    pool: pool(),
                    db: DbId(u128::from(seed) * 2 + 2),
                };
                let f_chain = fork_chain(&parent_cp, cap);
                let f_mask = parent_cp.last_masking.min(cap);
                let basis = RootBasis::Fork {
                    parent: Box::new(parent_cp.clone()),
                    cap,
                };
                // Wrong fork chain MUST be refused!
                let mut bad_chain = f_chain;
                bad_chain[0] ^= 1;
                assert_eq!(
                    nodes[1]
                        .birth(
                            &child_db,
                            Birth {
                                feed_key: FeedKey::for_database(child_db.db),
                                after: HeadVersion(0),
                                image: ColdImage {
                                    root: Bytes::from_static(b"bad-fork"),
                                    basis: basis.clone(),
                                    cut: Cut {
                                        through: cap,
                                        chain: bad_chain,
                                        last_masking: f_mask,
                                    },
                                },
                            },
                        )
                        .await,
                    Err(WriteError::Definite(Refusal::InvalidBasis))
                );
                // Valid fork child adopts cleanly and verifies against parent checkpoint!
                let child_cold = nodes[1]
                    .birth(
                        &child_db,
                        Birth {
                            feed_key: FeedKey::for_database(child_db.db),
                            after: HeadVersion(0),
                            image: ColdImage {
                                root: Bytes::from_static(b"fork-root"),
                                basis,
                                cut: Cut {
                                    through: cap,
                                    chain: f_chain,
                                    last_masking: f_mask,
                                },
                            },
                        },
                    )
                    .await
                    .unwrap_or_else(|e| panic!("seed {seed}: valid fork adopt failed: {e:?}"));
                child_cold
                    .value
                    .check_basis(&child_db, verifier.as_ref(), Some(roots.as_ref()))
                    .unwrap_or_else(|e| panic!("seed {seed}: Fork check_basis failed: {e:?}"));
                counts.forks_ok += 1;

                // Wake the fork child, verify base == cap + 1 and masking_base == min(parent.last_masking, cap).
                let child_hot = nodes[1]
                    .seal(
                        &child_db,
                        child_cold.version,
                        Next::Hot { checkpoint: None },
                    )
                    .await
                    .unwrap_or_else(|e| panic!("seed {seed}: fork child wake failed: {e:?}"));
                let child_hot = keep_writer(&mut writers, child_hot);
                let c_seg = hot_seg(&child_hot.value).expect("child Hot");
                assert_eq!(c_seg.genesis.base, Lsn(cap.0 + 1));
                assert_eq!(c_seg.genesis.masking_base, f_mask);
                let _ = writers[&c_seg.id]
                    .send(
                        Lsn(cap.0 + 1),
                        vec![Record::plain(b"child".to_vec(), [0; 32])],
                    )
                    .unwrap()
                    .await
                    .expect("child append");

                // On 50% of forks, lose 2 keepers of this never-flushed fork child and declare loss:
                // `Lost.durable` MUST resolve to `DurablePoint::Fork { parent, cap }`!
                if rng.chance(1, 2) {
                    let ck0 = c_seg.genesis.members[0].keeper;
                    let ck1 = c_seg.genesis.members[1].keeper;
                    keepers.stop(ck0);
                    keepers.stop(ck1);
                    let lost_child = nodes[1]
                        .seal(
                            &child_db,
                            child_hot.version,
                            Next::End(Ending::Lost {
                                evidence: LossEvidence {
                                    keepers: vec![ck0, ck1],
                                    statement: Bytes::from_static(b"fork-birth-loss"),
                                },
                                durable: None,
                                successor: None,
                            }),
                        )
                        .await
                        .unwrap_or_else(|e| {
                            panic!("seed {seed}: never-flushed fork declared loss refused: {e:?}")
                        })
                        .into_head();
                    match &lost_child.value {
                        Head::End {
                            cause: EndCause::Lost { successor: None },
                            end,
                            basis:
                                RootBasis::Lost {
                                    durable: DurablePoint::Fork { cap: d_cap, .. },
                                    ..
                                },
                            ..
                        } => {
                            assert_eq!(*end, cap);
                            assert_eq!(*d_cap, cap);
                        }
                        other => panic!("seed {seed}: expected Lost(Fork), got {other:?}"),
                    }
                    // Restart the child's keepers so the main DB isn't affected.
                    keepers.restart(ck0);
                    keepers.restart(ck1);
                    counts.birth_lost_ok += 1;
                }
            }

            71..78 => faults.crash_or_restart(&cluster, &mut rng, &mut counts),
            78..84 => cluster.partition(&mut rng, &mut counts),

            // 84..90: (b) Key-home KMS outage & secondary bucket failure + trim/drop fail-closed!
            84..90 => {
                exercise_key_home_outages(
                    seed,
                    segment_keys.as_ref(),
                    active_seg.as_ref(),
                    &mut rng,
                    &mut counts,
                )
                .await;

                // Trim & Drop (with fail-closed K_S delete fault + retry!).
                if let Some(cp) = latest_cp.clone() {
                    if let Some(seg) = active_seg.clone() {
                        let _ = nodes[active_writer_idx].trim(&seg, &cp).await;
                        seal_ledger.note_trim(seg.id, cp.through);
                    }
                    for seg in known_segments.clone() {
                        if dropped_segments.contains(&seg.id) {
                            continue;
                        }
                        if let Some(&end) = superseded_segments.get(&seg.id) {
                            if cp.through >= end {
                                // 50% of the time, fail K_S delete mid-drop (either direct delete
                                // error or secondary key bucket down): MUST fail closed!
                                if rng.chance(1, 2) {
                                    let via_secondary = rng.chance(1, 2);
                                    if via_secondary {
                                        segment_keys.set_secondary_down(true);
                                    } else {
                                        segment_keys.set_fail_delete(true);
                                    }
                                    let fail_res = nodes[0].drop_segment(&seg, &cp).await;
                                    segment_keys.set_secondary_down(false);
                                    segment_keys.set_fail_delete(false);
                                    assert!(
                                        fail_res.is_err(),
                                        "seed {seed}: drop_segment succeeded when K_S delete failed (via_secondary={via_secondary})!"
                                    );
                                    assert!(
                                        segment_keys.has_live(seg.id),
                                        "seed {seed}: failed delete still removed K_S!"
                                    );
                                    counts.key_delete_fail_closed += 1;
                                }
                                // Retry drop with key home healthy!
                                if nodes[0].drop_segment(&seg, &cp).await.is_ok() {
                                    counts.drops_ok += 1;
                                    dropped_segments.insert(seg.id);
                                    assert!(segment_keys.is_deleted(seg.id));
                                    assert!(!segment_keys.has_live(seg.id));
                                    assert_eq!(
                                        segment_keys.get(seg.db(), seg.id).await.unwrap_err(),
                                        SegmentKeyError::Punctured
                                    );
                                    if end >= seg.genesis.base {
                                        let read_res =
                                            nodes[0].read(&seg, seg.genesis.base, 16).await;
                                        assert!(
                                            matches!(
                                                read_res,
                                                Err(Refusal::Punctured | Refusal::Unreachable)
                                            ),
                                            "seed {seed}: dropped segment readable: {read_res:?}"
                                        );
                                    }
                                }
                            } else {
                                let err = nodes[0].drop_segment(&seg, &cp).await.unwrap_err();
                                assert!(
                                    matches!(
                                        err,
                                        WriteError::Definite(
                                            Refusal::Needed { .. }
                                                | Refusal::Unreachable
                                                | Refusal::NotFound
                                        ) | WriteError::Unknown(_)
                                    ),
                                    "seed {seed}: unexpected refusal dropping uncovered segment: {err:?}"
                                );
                                assert!(segment_keys.has_live(seg.id));
                            }
                        }
                    }
                }
            }

            90..96 => {
                faults.skew_clock(&cluster, &mut rng, &mut counts).await;
            }
            // 96..100: Declared loss on ~8% of seeds.
            _ => {
                if seed % 12 == 11
                    && step >= steps / 2
                    && let Some(seg) = active_seg.clone()
                {
                    let lost_k1 = seg.genesis.members[0].keeper;
                    let lost_k2 = seg.genesis.members[1].keeper;
                    keepers.stop(lost_k1);
                    keepers.stop(lost_k2);
                    faults.down_keepers.insert(lost_k1);
                    faults.down_keepers.insert(lost_k2);
                    let Ok(Some(head)) = nodes[0].head(&db).await else {
                        continue;
                    };
                    let normal = nodes[0]
                        .seal(&db, head.version, Next::Hot { checkpoint: None })
                        .await;
                    assert!(normal.is_err());
                    let (durable_cp, durable_through, durable_root) =
                        if let (Some(cp), Some((root_bytes, thr, _))) =
                            (latest_cp.clone(), latest_cp_root.clone())
                        {
                            (Some(cp), thr, Some(root_bytes))
                        } else {
                            (None, Lsn(0), None)
                        };
                    let inv = next_tick();
                    let lost_head = nodes[0]
                        .seal(
                            &db,
                            head.version,
                            Next::End(Ending::Lost {
                                evidence: LossEvidence {
                                    keepers: vec![lost_k1, lost_k2],
                                    statement: Bytes::from_static(b"chaos-2-keeper-loss"),
                                },
                                durable: durable_cp,
                                successor: None,
                            }),
                        )
                        .await
                        .unwrap_or_else(|e| {
                            panic!("seed {seed}: declared loss refused unexpectedly: {e:?}")
                        })
                        .into_head();
                    calls.push(Call {
                        invoked: inv,
                        returned: next_tick(),
                        db: db.clone(),
                        op: Op::Seal {
                            expected: head.version,
                            kind: "lost".into(),
                        },
                        outcome: Outcome::Head(lost_head.clone()),
                    });
                    // The durable checkpoint's verified root bytes are the end's root.
                    if let Head::End { root, .. } = &lost_head.value {
                        assert_eq!(root, &durable_root, "seed {seed}: declared loss root");
                    }
                    counts.declared_losses += 1;
                    declared_loss_durable = Some(durable_through);
                    assert_eq!(
                        nodes[0]
                            .seal(&db, lost_head.version, Next::Hot { checkpoint: None })
                            .await,
                        Err(WriteError::Definite(Refusal::Ended {
                            current: Box::new(lost_head.clone()),
                        }))
                    );
                }
            }
        }
    }

    // ---- End-of-run healing & full 8-invariant convergence verification ----
    faults.snapshot(&cluster);
    registers.clear_faults();
    segment_keys.clear_faults();
    faults.heal(&cluster);

    // Final witness monotonicity check.
    {
        let nonce = rng.nonce32();
        let asked_before = ports[0].counts.get("witness");
        let w = nodes[0].witness(scope, nonce).await;
        check_witness_fanout(seed, ports[0].counts.get("witness") - asked_before);
        let w = w.unwrap_or_else(|e| panic!("seed {seed}: healed witness failed: {e:?}"));
        assert_eq!(
            w.check(&cell(), &nonce, verifier.as_ref()),
            Ok(w.time.clone())
        );
        for ans in &w.answers {
            if let Some(&prev) = faults.prev_witness_by_keeper.get(&ans.keeper) {
                assert!(
                    ans.at_us >= prev,
                    "seed {seed}: final witness regressed for {:?}: {} < {}",
                    ans.keeper,
                    ans.at_us,
                    prev
                );
            }
        }
        counts.witnesses_ok += 1;
    }

    // Re-verify all verified checkpoints against keeper WAL bytes (I4).
    for cp in &verified_checkpoints {
        cp.verify(verifier.as_ref(), roots.as_ref())
            .unwrap_or_else(|e| panic!("seed {seed}: checkpoint failed re-verify: {e:?}"));
        verify_checkpoint_matches_keeper_bytes(seed, keepers, cp, &faults.wal_archive);
    }

    // Re-verify all dropped segments still have K_S deleted and refuse Punctured (I5).
    for seg in &known_segments {
        if dropped_segments.contains(&seg.id) {
            assert!(segment_keys.is_deleted(seg.id));
            assert!(!segment_keys.has_live(seg.id));
            if let Some(&end) = superseded_segments.get(&seg.id)
                && end >= seg.genesis.base
            {
                assert_eq!(
                    nodes[2].read(seg, seg.genesis.base, 16).await,
                    Err(Refusal::Punctured)
                );
            }
        }
    }

    // H-b: a rogue writer that the loop never reached equivocates now.
    if rogue_step.is_some() && !rogue_done {
        inject_equivocation(seed, keepers, &mut seal_ledger, &mut hrng, &mut counts).await;
    }

    // H-a and H-c after healing, on the active segment while its writer is held.
    if declared_loss_durable.is_none()
        && let Some(seg) = active_seg.clone()
        && !dropped_segments.contains(&seg.id)
        && let Some(writer) = writers.get(&seg.id)
    {
        check_seal_reads(
            seed,
            &mut seal_ledger,
            &nodes[2],
            &seg,
            &mut hrng,
            &mut counts,
        )
        .await;
        for _ in 0..3 {
            if let Some(t) = seal_ledger.pick_target(seg.id, &mut hrng) {
                check_seal_holding(
                    seed,
                    &mut seal_ledger,
                    &nodes[2],
                    &**writer,
                    &seg,
                    t,
                    &mut counts,
                )
                .await;
            }
        }
    }

    // Check durability & linearizability after healing (I1 & I2).
    if let Some(durable_through) = declared_loss_durable {
        assert!(durable_through <= covered_by_checkpoint || durable_through == Lsn(0));
    } else {
        let final_fresh = match nodes[2].fresh(&db).await {
            Ok(f) => f,
            Err(_) => {
                tokio::time::sleep(Q + Duration::from_millis(20)).await;
                let head = nodes[2].head(&db).await.expect("head").expect("exists");
                // Keep the recovery writer alive while the fresh read runs.
                let _recovery = nodes[2]
                    .seal(
                        &db,
                        head.version,
                        Next::Hot {
                            checkpoint: latest_cp.clone(),
                        },
                    )
                    .await
                    .unwrap_or_else(|e| panic!("seed {seed}: final recovery seal failed: {e:?}"));
                nodes[2]
                    .fresh(&db)
                    .await
                    .unwrap_or_else(|e| panic!("seed {seed}: final fresh read failed: {e:?}"))
            }
        };

        let (final_pos, mut walk_seg) = match final_fresh {
            Fresh::Hot { segment, query, .. } => {
                assert!(!query.fenced && query.committed());
                assert!(query.target >= high_water_acked && query.target >= prev_fresh_target);
                (query.target, Some(segment))
            }
            Fresh::Settled(head) => {
                let rec = head.value.recorded();
                assert!(rec >= high_water_acked);
                (rec, None)
            }
        };

        let mut recovered: BTreeMap<Lsn, Record> = BTreeMap::new();
        let mut guard = 0usize;
        while let Some(seg) = walk_seg.take() {
            guard += 1;
            assert!(guard <= 128, "seed {seed}: cycle in predecessor chain");
            if !dropped_segments.contains(&seg.id) {
                let mut cursor = seg.genesis.base;
                loop {
                    match nodes[2].read(&seg, cursor, 64).await {
                        Ok(page) => {
                            if page.records.is_empty() {
                                break;
                            }
                            let last_in_page = page.records.last().unwrap().0;
                            for (pos, rec) in page.records {
                                if let Some(prev) = recovered.insert(pos, rec.clone()) {
                                    assert_eq!(prev, rec, "seed {seed}: conflict at {pos:?}");
                                }
                            }
                            cursor = Lsn(last_in_page.0 + 1);
                            if cursor > page.committed {
                                break;
                            }
                        }
                        Err(Refusal::Trimmed { base }) => {
                            assert!(Lsn(base.0 - 1) <= covered_by_checkpoint);
                            cursor = base;
                        }
                        Err(Refusal::Punctured) => {
                            panic!(
                                "seed {seed}: non-dropped segment {:?} returned Punctured on read",
                                seg.id
                            );
                        }
                        Err(other) => {
                            panic!(
                                "seed {seed}: unexpected read error on healed segment {:?}: {other:?}",
                                seg.id
                            );
                        }
                    }
                }
            }
            walk_seg = match &seg.genesis.predecessor {
                Predecessor::Segment { id, members, .. } => {
                    if dropped_segments.contains(id) {
                        None
                    } else {
                        nodes[2].genesis(*id, members).await.ok()
                    }
                }
                _ => None,
            };
        }

        assert!(final_pos >= high_water_acked);
        for (&pos, expected) in &acked {
            if let Some(got) = recovered.get(&pos) {
                assert_eq!(got, expected, "seed {seed}: corrupted plaintext at {pos:?}");
            } else {
                assert!(
                    pos <= covered_by_checkpoint,
                    "seed {seed}: I1 violation — LOST acknowledged append at {pos:?} (> covered {covered_by_checkpoint:?})"
                );
            }
        }

        if let Err(violations) = conformance::check(&calls) {
            panic!(
                "seed {seed}: log_history linearizability violation:\n{}",
                violations.join("\n")
            );
        }
    }

    // S-a and S-b: a second cell placed from keeper hints under churn.
    scale_churn(seed, &mut counts).await;

    counts
}

#[test]
fn seeded_fault_injection_chaos() {
    let first: u64 = std::env::var("LOGKEEPER_CHAOS_FIRST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let count: u64 = std::env::var("LOGKEEPER_CHAOS_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(count.max(1) as usize);

    let next = AtomicU64::new(first);
    let end = first + count;
    let totals = ChaosTotals::default();
    let started = std::time::Instant::now();

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= end {
                        break;
                    }
                    let local = run_seed(seed);
                    totals.merge(&local);
                }
            });
        }
    });

    let elapsed = started.elapsed();
    eprintln!(
        "CHAOS_RESULT seeds={} elapsed={:.2}s ({:.1} seeds/s) appends_ok={} fresh_ok={} seals_ok={} races={} stale_writer={} crashes={} wal_wipes={} partitions={} checkpoints={} drops={} witnesses={} declared_losses={} reg_ambig_ok={} reg_ambig_fail={} reg_5xx={} key_create_faults={} key_del_fail_closed={} kms_outages={} secondary_outages={} parks_wakes={} forks={} reroots={} birth_lost={} seals_observed={} holding_agreed={} equivocations_refused={} scale_refreshes={} scale_placements={} scale_placements_failed={} scale_lookups={} scale_witness_rounds={}",
        totals.seeds.load(Ordering::Relaxed),
        elapsed.as_secs_f64(),
        totals.seeds.load(Ordering::Relaxed) as f64 / elapsed.as_secs_f64().max(1e-6),
        totals.appends_ok.load(Ordering::Relaxed),
        totals.fresh_ok.load(Ordering::Relaxed),
        totals.seals_ok.load(Ordering::Relaxed),
        totals.concurrent_races.load(Ordering::Relaxed),
        totals.stale_writer_attempts.load(Ordering::Relaxed),
        totals.crashes.load(Ordering::Relaxed),
        totals.wal_wipes.load(Ordering::Relaxed),
        totals.partitions.load(Ordering::Relaxed),
        totals.checkpoints_verified.load(Ordering::Relaxed),
        totals.drops_ok.load(Ordering::Relaxed),
        totals.witnesses_ok.load(Ordering::Relaxed),
        totals.declared_losses.load(Ordering::Relaxed),
        totals.reg_ambig_ok.load(Ordering::Relaxed),
        totals.reg_ambig_fail.load(Ordering::Relaxed),
        totals.reg_5xx.load(Ordering::Relaxed),
        totals.key_create_faults.load(Ordering::Relaxed),
        totals.key_delete_fail_closed.load(Ordering::Relaxed),
        totals.kms_outages.load(Ordering::Relaxed),
        totals.secondary_outages.load(Ordering::Relaxed),
        totals.parks_and_wakes.load(Ordering::Relaxed),
        totals.forks_ok.load(Ordering::Relaxed),
        totals.reroots_ok.load(Ordering::Relaxed),
        totals.birth_lost_ok.load(Ordering::Relaxed),
        totals.seals_observed.load(Ordering::Relaxed),
        totals.holding_agreed.load(Ordering::Relaxed),
        totals.equivocations_refused.load(Ordering::Relaxed),
        totals.scale_refreshes.load(Ordering::Relaxed),
        totals.scale_placements.load(Ordering::Relaxed),
        totals.scale_placements_failed.load(Ordering::Relaxed),
        totals.scale_lookups.load(Ordering::Relaxed),
        totals.scale_witness_rounds.load(Ordering::Relaxed),
    );
}

#[test]
fn regression_seed_42_trim_and_single_keeper_wal_loss() {
    run_seed(42);
}

#[test]
fn regression_seed_561_drop_segment_lagging_minority_keeper() {
    run_seed(561);
}

#[test]
fn regression_seed_0_dropped_segment_read_returns_punctured() {
    run_seed(0);
}

#[test]
fn regression_seed_657_drop_under_partition() {
    run_seed(657);
}
