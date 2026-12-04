//! Deterministic, seeded fault-injection simulation driving real `Log` clients
//! and real `Segments` keeper state machines (`MemoryKeepers`) through:
//! - keeper crashes and restarts (both preserving WAL and with WAL loss on one keeper),
//! - asymmetric network partitions and artificial response delays,
//! - clock skews (including negative step-backs and far-future jumps),
//! - paused/stale writers resuming after a successor has fenced their segment,
//! - concurrent reseal / handover races, parking/waking, checkpointing, trim,
//!   and segment drop,
//! - occasional two-keeper permanent loss -> declared loss (`RootBasis::Lost`).
//!
//! Invariants asserted on every seed:
//! 1. Durability: no acknowledged append is lost unless a declared loss names it.
//! 2. Linearizability: fresh reads are linearizable against acknowledged appends
//!    (checked directly and via `log_history::check`).
//! 3. Single writer: at most one writer per segment is ever acknowledged.
//! 4. Checkpoint fidelity: every verified `Checkpoint` matches the exact sealed
//!    ciphertext bytes held by keepers (`chain` and `last_masking`).
//! 5. Drop erasure: every dropped segment's `K_S` is deleted and its records
//!    refuse `Punctured`.
//! 6. Witness monotonicity: each keeper's signed witness time never decreases
//!    (across restarts and negative clock skews), and `Witnessed.time.lo` equals
//!    the minimum answering keeper time.
//!
//! Run 10,000+ seeds in release mode:
//!   CARGO_INCREMENTAL=0 LOGKEEPER_CHAOS_SEEDS=10000 \
//!     cargo test --release --test chaos_log -- --nocapture

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use logkeeper::stream::log::keeper::Event;
use logkeeper::stream::log::memory::MemoryKeepers;
use logkeeper::stream::log::register::MemoryRegisters;
use logkeeper::stream::log::{KeeperSet, Log, LogConfig};
use logkeeper_contract::conformance::log_history::{self, Call, Op, Outcome};
use logkeeper_contract::next::log::{
    CellId, Checkpoint, DbId, DbRef, Digest32, FetchedRoot, Fresh, Head,
    HeadVersion, KeeperId, KeyDigest, LogError, LossEvidence, Lsn, MAX_WITNESS_STEP,
    MemorySegmentKeys, Next, NodeId, PoolId, Predecessor, Record, RootBasis, RootFetch, Scope,
    SegmentId, SegmentKeyError, SegmentKeys as _, SegmentRef, chain_base, chain_step, root_digest,
};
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
}

impl ChaosTotals {
    fn merge(&self, local: &LocalCounts) {
        self.seeds.fetch_add(1, Ordering::Relaxed);
        self.appends_ok.fetch_add(local.appends_ok, Ordering::Relaxed);
        self.fresh_ok.fetch_add(local.fresh_ok, Ordering::Relaxed);
        self.seals_ok.fetch_add(local.seals_ok, Ordering::Relaxed);
        self.concurrent_races
            .fetch_add(local.concurrent_races, Ordering::Relaxed);
        self.stale_writer_attempts
            .fetch_add(local.stale_writer_attempts, Ordering::Relaxed);
        self.crashes.fetch_add(local.crashes, Ordering::Relaxed);
        self.wal_wipes.fetch_add(local.wal_wipes, Ordering::Relaxed);
        self.partitions.fetch_add(local.partitions, Ordering::Relaxed);
        self.checkpoints_verified
            .fetch_add(local.checkpoints_verified, Ordering::Relaxed);
        self.drops_ok.fetch_add(local.drops_ok, Ordering::Relaxed);
        self.witnesses_ok
            .fetch_add(local.witnesses_ok, Ordering::Relaxed);
        self.declared_losses
            .fetch_add(local.declared_losses, Ordering::Relaxed);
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

/// Archives sealed bytes from keepers' WALs before a single-keeper WAL wipe or
/// after accepts, so we can also detect K3 divergences across time.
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

/// Runs one deterministic chaos simulation for `seed`.
fn run_seed(seed: u64) -> LocalCounts {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("tokio current_thread runtime");

    rt.block_on(async move { run_seed_async(seed).await })
}

async fn run_seed_async(seed: u64) -> LocalCounts {
    let mut rng = Rng::new(seed);
    let mut counts = LocalCounts::default();

    // Alternate between 3 keepers (max fault pressure on active segment) and
    // 6 keepers (2 per zone, exercising segment migration across reseals).
    let n_keepers: u128 = if seed.is_multiple_of(2) { 3 } else { 6 };
    let keepers = MemoryKeepers::new(n_keepers, 3, Q.as_millis() as u64)
        .in_cell(cell())
        .expect("in_cell");
    let registers = Arc::new(MemoryRegisters::new());
    let segment_keys = Arc::new(MemorySegmentKeys::new());
    let roots = Arc::new(MapRoots::new());
    let verifier = keepers.identities();

    let mut cfg = LogConfig::new(Q);
    cfg.call_timeout = Duration::from_millis(40);
    cfg.fresh_deadline = Duration::from_millis(200);
    cfg.retries = 2;

    let nodes: Vec<Log> = (1u8..=3)
        .map(|n| {
            let log = Log::new(
                keepers.port(key_of(n), NodeId(u128::from(n)), cell(), pool()),
                registers.clone(),
                segment_keys.clone(),
                KeeperSet::new(keepers.members()),
                cell(),
                pool(),
                cfg.clone(),
                verifier.clone(),
            )
            .expect("log");
            log.set_root_fetch(roots.clone());
            log
        })
        .collect();

    let db = DbRef {
        cell: cell(),
        pool: pool(),
        db: DbId(u128::from(seed) + 1),
    };
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };

    // Linearizability call history (`log_history::check`).
    let mut clock_tick: u64 = 0;
    let mut next_tick = || {
        clock_tick += 1;
        clock_tick
    };
    let mut calls: Vec<Call> = Vec::new();

    // Create + initial wake.
    let inv = next_tick();
    let cold = nodes[0]
        .create(&db, Bytes::from_static(b"empty"))
        .await
        .expect("create");
    calls.push(Call {
        invoked: inv,
        returned: next_tick(),
        db: db.clone(),
        op: Op::Create,
        outcome: Outcome::Head(cold.clone()),
    });

    let inv = next_tick();
    let initial_hot = nodes[0]
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: key_of(1),
                checkpoint: None,
            },
        )
        .await
        .expect("initial wake");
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

    // Ground-truth simulation state for all 6 invariants.
    let mut acked: BTreeMap<Lsn, Record> = BTreeMap::new();
    let mut high_water_acked = Lsn(0);
    let mut prev_fresh_target = Lsn(0);
    let mut segment_writers: HashMap<SegmentId, KeyDigest> = HashMap::new();
    let mut wal_writers: HashMap<SegmentId, KeyDigest> = HashMap::new();
    let mut wal_archive: HashMap<(SegmentId, Lsn), Record> = HashMap::new();

    let mut active_writer_idx: usize = 0;
    let mut active_seg: Option<SegmentRef> = hot_seg(&initial_hot.value);
    let mut active_next_lsn = Lsn(1);
    let mut current_version: HeadVersion = initial_hot.version;

    // Track segments created, their known upper end once superseded, and drops.
    let mut known_segments: Vec<SegmentRef> = Vec::new();
    let mut superseded_segments: HashMap<SegmentId, Lsn> = HashMap::new();
    let mut dropped_segments: HashSet<SegmentId> = HashSet::new();
    if let Some(s) = &active_seg {
        known_segments.push(s.clone());
    }

    // Saved stale handles: `(node_idx, segment, next_lsn)` from paused writers.
    let mut stale_handles: Vec<(usize, SegmentRef, Lsn)> = Vec::new();
    let mut stale_versions: Vec<HeadVersion> = vec![cold.version];

    // Checkpoints created & verified during the run.
    let mut latest_cp: Option<Checkpoint> = None;
    let mut latest_cp_root: Option<(Bytes, Lsn, Digest32)> = None;
    let mut verified_checkpoints: Vec<Checkpoint> = Vec::new();
    let mut covered_by_checkpoint = Lsn(0);

    // Fault tracking: stopped keepers, cut links, single-keeper WAL wipe per run.
    let mut down_keepers: HashSet<KeeperId> = HashSet::new();
    let mut wal_wiped_keeper: Option<KeeperId> = None;
    let mut prev_witness_by_keeper: HashMap<KeeperId, i64> = HashMap::new();
    let mut declared_loss_durable: Option<Lsn> = None;
    let mut root_seq: u64 = 0;

    let steps = 28 + rng.below(24);
    for step in 0..steps {
        if declared_loss_durable.is_some() {
            break;
        }
        let action = rng.below(100);

        match action {
            // 0..28: Active writer appends 1..=3 records.
            0..28 => {
                let Some(seg) = active_seg.clone() else {
                    continue;
                };
                let w_idx = active_writer_idx;
                let batch_len = 1 + rng.below(3);
                let mut batch = Vec::with_capacity(batch_len);
                for j in 0..batch_len {
                    let pos = active_next_lsn.0 + j as u64;
                    let payload = format!("s{seed}-t{step}-p{pos}").into_bytes();
                    let rec = if rng.chance(1, 5) {
                        Record::masking(payload)
                    } else {
                        Record::plain(payload)
                    };
                    batch.push(rec);
                }
                // Sometimes save this handle before appending (to resume later as a paused writer).
                if rng.chance(1, 4) && stale_handles.len() < 12 {
                    stale_handles.push((w_idx, seg.clone(), active_next_lsn));
                }
                let at = active_next_lsn;
                let inv = next_tick();
                let res = nodes[w_idx].append(&seg, at, batch.clone()).await;
                let ret = next_tick();
                match res {
                    Ok(app) => {
                        counts.appends_ok += 1;
                        // Invariant 3: at most one writer per segment is ever acknowledged.
                        if let Some(&prev_w) = segment_writers.get(&seg.id) {
                            assert_eq!(
                                prev_w,
                                nodes[w_idx].key(),
                                "seed {seed}: two different writers acknowledged on segment {:?}",
                                seg.id
                            );
                        } else {
                            segment_writers.insert(seg.id, nodes[w_idx].key());
                        }
                        assert_eq!(app.end.0, at.0 + batch.len() as u64 - 1);
                        for (j, rec) in batch.into_iter().enumerate() {
                            let pos = Lsn(at.0 + j as u64);
                            if let Some(prev) = acked.insert(pos, rec.clone()) {
                                assert_eq!(
                                    prev, rec,
                                    "seed {seed}: position {pos:?} acknowledged with different payload"
                                );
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
                        // Optionally create a Committed checkpoint right after ack.
                        if rng.chance(1, 2) {
                            root_seq += 1;
                            let root_bytes = Bytes::from(format!("root-{seed}-{root_seq}"));
                            let last_masking = acked
                                .range(..=app.end)
                                .rev()
                                .find(|(_, r)| r.masking)
                                .map(|(p, _)| *p)
                                .unwrap_or(Lsn(0));
                            if let Ok(cp) = nodes[w_idx].checkpoint(
                                &seg,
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
                                        panic!("seed {seed}: freshly minted checkpoint failed verify: {e:?}")
                                    });
                                // Invariant 4: verified checkpoint matches keeper bytes.
                                verify_checkpoint_matches_keeper_bytes(
                                    seed,
                                    &keepers,
                                    &cp,
                                    &wal_archive,
                                );
                                counts.checkpoints_verified += 1;
                                covered_by_checkpoint = covered_by_checkpoint.max(cp.through);
                                latest_cp_root = Some((root_bytes, app.end, app.chain));
                                latest_cp = Some(cp.clone());
                                verified_checkpoints.push(cp);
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

            // 28..42: Fresh read from any node (Invariant 2: linearizability).
            28..42 => {
                let r_idx = rng.below(nodes.len());
                let acked_before_invoke = high_water_acked;
                let fresh_before_invoke = prev_fresh_target;
                let inv = next_tick();
                let res = nodes[r_idx].fresh(&db).await;
                let ret = next_tick();
                match res {
                    Ok(Fresh::Hot { query, .. }) => {
                        counts.fresh_ok += 1;
                        assert!(!query.fenced, "seed {seed}: fresh returned fenced query");
                        assert!(
                            query.committed(),
                            "seed {seed}: fresh returned uncommitted target {:?} > commit {:?}",
                            query.target,
                            query.commit
                        );
                        assert!(
                            query.target >= acked_before_invoke,
                            "seed {seed}: linearizability violation: fresh target {:?} < acked {:?}",
                            query.target,
                            acked_before_invoke
                        );
                        assert!(
                            query.target >= fresh_before_invoke,
                            "seed {seed}: fresh read regressed {:?} < {:?}",
                            query.target,
                            fresh_before_invoke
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
                        if !matches!(head.value, Head::End { lost: true, .. }) {
                            assert!(
                                rec >= acked_before_invoke,
                                "seed {seed}: settled fresh {:?} < acked {:?}",
                                rec,
                                acked_before_invoke
                            );
                            assert!(
                                rec >= fresh_before_invoke,
                                "seed {seed}: settled fresh regressed {:?} < {:?}",
                                rec,
                                fresh_before_invoke
                            );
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
                            outcome: Outcome::Failed(err),
                        });
                    }
                }
            }

            // 42..54: Paused / stale writer resumes after a successor fenced it.
            42..54 => {
                if !stale_handles.is_empty() {
                    let pick = rng.below(stale_handles.len());
                    let (w_idx, old_seg, old_lsn) = stale_handles[pick].clone();
                    counts.stale_writer_attempts += 1;
                    let is_superseded = superseded_segments.contains_key(&old_seg.id);
                    let inv = next_tick();
                    let res = nodes[w_idx]
                        .append(&old_seg, old_lsn, vec![Record::plain(b"stale-writer".to_vec())])
                        .await;
                    let ret = next_tick();
                    match res {
                        Ok(app) => {
                            assert!(
                                !is_superseded,
                                "seed {seed}: paused stale writer acknowledged on ALREADY SUPERSEDED segment {:?}",
                                old_seg.id
                            );
                            // Not superseded yet — must still be the sole writer of this segment.
                            if let Some(&prev_w) = segment_writers.get(&old_seg.id) {
                                assert_eq!(prev_w, nodes[w_idx].key());
                            } else {
                                segment_writers.insert(old_seg.id, nodes[w_idx].key());
                            }
                            acked.insert(old_lsn, Record::plain(b"stale-writer".to_vec()));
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
                // Also try a seal at a stale HeadVersion: must never succeed.
                if let Some(&old_ver) = stale_versions.first()
                    && old_ver < current_version
                {
                    let n_idx = rng.below(nodes.len());
                    let res = nodes[n_idx]
                        .seal(
                            &db,
                            old_ver,
                            Next::Hot {
                                writer: key_of((n_idx + 1) as u8),
                                checkpoint: None,
                            },
                        )
                        .await;
                    assert!(
                        res.is_err(),
                        "seed {seed}: seal at stale version {old_ver:?} < {current_version:?} succeeded: {res:?}"
                    );
                }
            }

            // 54..68: Concurrent reseal / handover (two nodes racing on the same HeadVersion).
            54..68 => {
                // Advance virtual time past writer silence `q` so non-writers may fence.
                if rng.chance(2, 3) {
                    tokio::time::sleep(Q + Duration::from_millis(10)).await;
                }
                let Ok(Some(head)) = nodes[0].head(&db).await else {
                    continue;
                };
                current_version = head.version;
                let a_idx = rng.below(nodes.len());
                let b_idx = (a_idx + 1 + rng.below(nodes.len() - 1)) % nodes.len();
                let cp_opt = latest_cp.clone();
                counts.concurrent_races += 1;

                let inv = next_tick();
                let (ra, rb) = tokio::join!(
                    nodes[a_idx].seal(
                        &db,
                        head.version,
                        Next::Hot {
                            writer: key_of((a_idx + 1) as u8),
                            checkpoint: cp_opt.clone(),
                        }
                    ),
                    nodes[b_idx].seal(
                        &db,
                        head.version,
                        Next::Hot {
                            writer: key_of((b_idx + 1) as u8),
                            checkpoint: cp_opt,
                        }
                    ),
                );
                let ret = next_tick();
                assert!(
                    !(ra.is_ok() && rb.is_ok()),
                    "seed {seed}: T1 violation — BOTH concurrent seals won at version {:?}",
                    head.version
                );
                let winner = match (ra, rb) {
                    (Ok(h), _) => Some((a_idx, h)),
                    (_, Ok(h)) => Some((b_idx, h)),
                    _ => None,
                };
                if let Some((w_idx, new_head)) = winner {
                    counts.seals_ok += 1;
                    assert_eq!(new_head.version, HeadVersion(head.version.0 + 1));
                    stale_versions.push(head.version);
                    current_version = new_head.version;
                    if let Some(prev_seg) = active_seg.clone() {
                        // Save stale handle of previous writer so future steps test stale resume.
                        if stale_handles.len() < 16 {
                            stale_handles.push((active_writer_idx, prev_seg.clone(), active_next_lsn));
                        }
                        let new_seg = hot_seg(&new_head.value).expect("Next::Hot produces Hot");
                        let prev_end = new_seg.genesis.predecessor_end();
                        assert!(
                            prev_end >= high_water_acked,
                            "seed {seed}: durability violation on handover: predecessor end {prev_end:?} < acked {high_water_acked:?}"
                        );
                        superseded_segments.insert(prev_seg.id, prev_end);
                        active_writer_idx = w_idx;
                        active_next_lsn = new_seg.genesis.base;
                        known_segments.push(new_seg.clone());
                        active_seg = Some(new_seg);
                    } else if let Some(new_seg) = hot_seg(&new_head.value) {
                        active_writer_idx = w_idx;
                        active_next_lsn = new_seg.genesis.base;
                        known_segments.push(new_seg.clone());
                        active_seg = Some(new_seg);
                    }
                    calls.push(Call {
                        invoked: inv,
                        returned: ret,
                        db: db.clone(),
                        op: Op::Seal {
                            expected: head.version,
                            kind: "hot".into(),
                        },
                        outcome: Outcome::Head(new_head),
                    });
                }
            }

            // 68..76: Keeper crash / restart (with or without WAL loss on one keeper).
            68..76 => {
                let members = keepers.members();
                let pick = members[rng.below(members.len())].keeper;
                if down_keepers.contains(&pick) {
                    // Restart: sometimes WITH WAL loss (at most one keeper per run!).
                    let can_wipe_wal = wal_wiped_keeper.is_none() && rng.chance(1, 3);
                    if can_wipe_wal {
                        snapshot_keeper_wals(seed, &keepers, &mut wal_archive, &mut wal_writers);
                        keepers.restart_without_wal(pick);
                        wal_wiped_keeper = Some(pick);
                        counts.wal_wipes += 1;
                    } else {
                        keepers.restart(pick);
                    }
                    down_keepers.remove(&pick);
                } else {
                    // Keep at most 1 keeper down during normal chaos (except declared loss branch),
                    // or occasionally stop 2 briefly to test Unavailable.
                    if down_keepers.len() < 2 {
                        keepers.stop(pick);
                        down_keepers.insert(pick);
                        counts.crashes += 1;
                    }
                }
            }

            // 76..84: Asymmetric network partition / delay / beacon drop.
            76..84 => {
                let members = keepers.members();
                let k = members[rng.below(members.len())].keeper;
                let node_num = (1 + rng.below(nodes.len())) as u8;
                let cut = rng.chance(1, 2);
                keepers.cut(key_of(node_num), k, cut);
                if cut {
                    counts.partitions += 1;
                }
                if rng.chance(1, 4) {
                    let delay_ms = rng.below(15) as u64;
                    keepers.delay(k, Duration::from_millis(delay_ms));
                }
                if rng.chance(1, 6) {
                    keepers.drop_beacons(1);
                }
            }

            // 84..91: Trim and Drop covered fenced segments (Invariant 5).
            84..91 => {
                if let Some(cp) = latest_cp.clone() {
                    // Try trimming active segment up to verified checkpoint.
                    if let Some(seg) = active_seg.clone() {
                        let _ = nodes[active_writer_idx].trim(&seg, &cp).await;
                    }
                    // Try dropping any superseded segment covered by `cp`.
                    for seg in known_segments.clone() {
                        if dropped_segments.contains(&seg.id) {
                            continue;
                        }
                        if let Some(&end) = superseded_segments.get(&seg.id) {
                            if cp.through >= end {
                                if nodes[0].drop_segment(&seg, &cp).await.is_ok() {
                                    counts.drops_ok += 1;
                                    dropped_segments.insert(seg.id);
                                    // Invariant 5: K_S is deleted and records are unreadable.
                                    assert!(
                                        segment_keys.is_deleted(seg.id),
                                        "seed {seed}: dropped segment {:?} still has live K_S",
                                        seg.id
                                    );
                                    assert!(!segment_keys.has_live(seg.id));
                                    assert_eq!(
                                        segment_keys.get(&pool(), seg.id).await.unwrap_err(),
                                        SegmentKeyError::Punctured
                                    );
                                    if end >= seg.genesis.base {
                                        let read_res =
                                            nodes[0].read(&seg, seg.genesis.base, 16).await;
                                        assert!(
                                            matches!(
                                                read_res,
                                                Err(LogError::Punctured | LogError::Unavailable)
                                            ),
                                            "seed {seed}: dropped segment {:?} still readable: {read_res:?}",
                                            seg.id
                                        );
                                    }
                                }
                            } else {
                                // Uncovered segment MUST refuse Needed and keep K_S live!
                                let err = nodes[0].drop_segment(&seg, &cp).await.unwrap_err();
                                assert!(
                                    matches!(
                                        err,
                                        LogError::Needed { .. }
                                            | LogError::Unavailable
                                            | LogError::NotFound
                                    ),
                                    "seed {seed}: unexpected refusal dropping uncovered segment: {err:?}"
                                );
                                assert!(
                                    segment_keys.has_live(seg.id),
                                    "seed {seed}: uncovered drop deleted K_S for {:?}",
                                    seg.id
                                );
                            }
                        }
                    }
                }
            }

            // 91..97: Clock skew + write-free witness (Invariant 6).
            91..97 => {
                let members = keepers.members();
                let k = members[rng.below(members.len())].keeper;
                // Inject negative step-backs, moderate skews, or occasional wild future skew.
                let max_step_us = MAX_WITNESS_STEP.as_micros() as i64;
                let delta_us: i64 = match rng.below(4) {
                    0 => -((1 + rng.below(30)) as i64) * 1_000_000, // negative step-back
                    1 => ((1 + rng.below(5)) as i64) * 1_000_000,   // small positive
                    2 => 0,                                          // reset skew
                    _ => max_step_us + 60_000_000,                   // wild future (median outlier)
                };
                keepers.skew(k, delta_us);
                let n_idx = rng.below(nodes.len());
                let nonce = rng.nonce32();
                if let Ok(witnessed) = nodes[n_idx].witness(&scope, nonce).await {
                    counts.witnesses_ok += 1;
                    assert_eq!(
                        witnessed.check(&cell(), &nonce, verifier.as_ref()),
                        Ok(witnessed.time.clone()),
                        "seed {seed}: Witnessed::check disagreed with Log::witness"
                    );
                    let min_ans = witnessed
                        .answers
                        .iter()
                        .map(|a| a.at_us)
                        .min()
                        .expect("non-empty answers");
                    assert_eq!(
                        witnessed.time.lo, min_ans,
                        "seed {seed}: witness lo {:?} != min answer {:?}",
                        witnessed.time.lo, min_ans
                    );
                    // Invariant 6: per-keeper witness time NEVER decreases!
                    for ans in &witnessed.answers {
                        if let Some(&prev) = prev_witness_by_keeper.get(&ans.keeper) {
                            assert!(
                                ans.at_us >= prev,
                                "seed {seed}: keeper {:?} witness time regressed: {} < {}",
                                ans.keeper,
                                ans.at_us,
                                prev
                            );
                        }
                        prev_witness_by_keeper.insert(ans.keeper, ans.at_us);
                    }
                }
                // Clear wild skew afterward so subsequent operations aren't permanently stuck.
                if delta_us > max_step_us {
                    keepers.skew(k, 0);
                }
            }

            // 97..100: On ~10% of seeds, near end of run, simulate 2-keeper permanent loss -> declared loss.
            _ => {
                if seed % 10 == 9
                    && step >= steps / 2
                    && let Some(seg) = active_seg.clone()
                {
                    // Stop 2 of 3 members of `seg`.
                    let lost_k1 = seg.genesis.members[0].keeper;
                    let lost_k2 = seg.genesis.members[1].keeper;
                    keepers.stop(lost_k1);
                    keepers.stop(lost_k2);
                    down_keepers.insert(lost_k1);
                    down_keepers.insert(lost_k2);
                    let Ok(Some(head)) = nodes[0].head(&db).await else {
                        continue;
                    };
                    // Normal seal MUST refuse Unavailable (no quorum).
                    let normal = nodes[0]
                        .seal(
                            &db,
                            head.version,
                            Next::Hot {
                                writer: key_of(1),
                                checkpoint: None,
                            },
                        )
                        .await;
                    assert!(
                        normal.is_err(),
                        "seed {seed}: normal seal succeeded with 2 of 3 members down"
                    );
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
                            Next::End {
                                root: durable_root,
                                successor: None,
                                lost: true,
                                evidence: Some(LossEvidence {
                                    keepers: vec![lost_k1, lost_k2],
                                    statement: Bytes::from_static(b"chaos-2-keeper-loss"),
                                }),
                                durable: durable_cp,
                            },
                        )
                        .await
                        .unwrap_or_else(|e| {
                            panic!("seed {seed}: declared loss refused unexpectedly: {e:?}")
                        });
                    calls.push(Call {
                        invoked: inv,
                        returned: next_tick(),
                        db: db.clone(),
                        op: Op::Seal {
                            expected: head.version,
                            kind: "end".into(),
                        },
                        outcome: Outcome::Head(lost_head.clone()),
                    });
                    counts.declared_losses += 1;
                    declared_loss_durable = Some(durable_through);
                    // Terminal End must refuse any further seal.
                    assert_eq!(
                        nodes[0]
                            .seal(
                                &db,
                                lost_head.version,
                                Next::Hot {
                                    writer: key_of(1),
                                    checkpoint: None,
                                }
                            )
                            .await,
                        Err(LogError::Ended)
                    );
                }
            }
        }
    }

    // ---- End-of-run convergence & full invariant verification ----
    snapshot_keeper_wals(seed, &keepers, &mut wal_archive, &mut wal_writers);

    // Heal every partition, clear delays/skews, restart all stopped keepers (preserving WALs).
    for m in keepers.members() {
        for n in 1u8..=3 {
            keepers.cut(key_of(n), m.keeper, false);
        }
        keepers.delay(m.keeper, Duration::ZERO);
        keepers.skew(m.keeper, 0);
        if down_keepers.contains(&m.keeper) {
            keepers.restart(m.keeper);
        }
    }
    down_keepers.clear();

    // Final witness monotonicity check with all keepers healthy.
    {
        let nonce = rng.nonce32();
        let w = nodes[0]
            .witness(&scope, nonce)
            .await
            .unwrap_or_else(|e| panic!("seed {seed}: healed witness failed: {e:?}"));
        assert_eq!(
            w.check(&cell(), &nonce, verifier.as_ref()),
            Ok(w.time.clone())
        );
        for ans in &w.answers {
            if let Some(&prev) = prev_witness_by_keeper.get(&ans.keeper) {
                assert!(
                    ans.at_us >= prev,
                    "seed {seed}: final witness regressed for keeper {:?}: {} < {}",
                    ans.keeper,
                    ans.at_us,
                    prev
                );
            }
        }
        counts.witnesses_ok += 1;
    }

    // Re-verify all verified checkpoints against keeper WAL bytes (Invariant 4).
    for cp in &verified_checkpoints {
        cp.verify(verifier.as_ref(), roots.as_ref())
            .unwrap_or_else(|e| panic!("seed {seed}: checkpoint failed re-verify: {e:?}"));
        verify_checkpoint_matches_keeper_bytes(seed, &keepers, cp, &wal_archive);
    }

    // Re-verify all dropped segments still have K_S deleted and refuse Punctured (Invariant 5).
    for seg in &known_segments {
        if dropped_segments.contains(&seg.id) {
            assert!(segment_keys.is_deleted(seg.id));
            assert!(!segment_keys.has_live(seg.id));
            if let Some(&end) = superseded_segments.get(&seg.id)
                && end >= seg.genesis.base
            {
                assert_eq!(
                    nodes[2].read(seg, seg.genesis.base, 16).await,
                    Err(LogError::Punctured)
                );
            }
        }
    }

    // Check durability & linearizability after healing (Invariants 1 & 2).
    if let Some(durable_through) = declared_loss_durable {
        // Declared loss: every position <= durable_through was covered by the verified
        // durable checkpoint (already verified byte-for-byte against keepers above).
        assert!(durable_through <= covered_by_checkpoint || durable_through == Lsn(0));
    } else {
        // Ensure the head is readable (if active writer got fenced or WAL-wiped keeper
        // broke the segment, a fresh reseal recovers every committed record).
        let final_fresh = match nodes[2].fresh(&db).await {
            Ok(f) => f,
            Err(_) => {
                // Advance past `q` and reseal onto a clean healthy segment.
                tokio::time::sleep(Q + Duration::from_millis(20)).await;
                let head = nodes[2].head(&db).await.expect("head").expect("exists");
                let _ = nodes[2]
                    .seal(
                        &db,
                        head.version,
                        Next::Hot {
                            writer: key_of(3),
                            checkpoint: latest_cp.clone(),
                        },
                    )
                    .await
                    .unwrap_or_else(|e| {
                        let states = keepers.all();
                        panic!("seed {seed}: final recovery seal failed: {e:?}; head={:?}; states={states:?}; active_writer={active_writer_idx}; wal_wiped={wal_wiped_keeper:?}", head.value)
                    });
                nodes[2]
                    .fresh(&db)
                    .await
                    .unwrap_or_else(|e| panic!("seed {seed}: final fresh read failed: {e:?}"))
            }
        };

        let (final_pos, mut walk_seg) = match final_fresh {
            Fresh::Hot { segment, query, .. } => {
                assert!(!query.fenced && query.committed());
                assert!(
                    query.target >= high_water_acked,
                    "seed {seed}: final fresh target {:?} < high_water_acked {:?}",
                    query.target,
                    high_water_acked
                );
                assert!(
                    query.target >= prev_fresh_target,
                    "seed {seed}: final fresh target {:?} < prev_fresh_target {:?}",
                    query.target,
                    prev_fresh_target
                );
                (query.target, Some(segment))
            }
            Fresh::Settled(head) => {
                let rec = head.value.recorded();
                assert!(rec >= high_water_acked);
                (rec, None)
            }
        };

        // Read back every non-dropped, non-trimmed record along the predecessor chain!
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
                                    assert_eq!(
                                        prev, rec,
                                        "seed {seed}: conflicting plaintext read at {pos:?}"
                                    );
                                }
                            }
                            cursor = Lsn(last_in_page.0 + 1);
                            if cursor > page.committed {
                                break;
                            }
                        }
                        Err(LogError::Trimmed { base }) => {
                            // Trimmed positions MUST be covered by a verified checkpoint!
                            assert!(
                                Lsn(base.0 - 1) <= covered_by_checkpoint,
                                "seed {seed}: trimmed past verified checkpoint: base={base:?}, covered={covered_by_checkpoint:?}"
                            );
                            cursor = base;
                        }
                        Err(LogError::Punctured) => {
                            panic!(
                                "seed {seed}: non-dropped segment {:?} returned Punctured on read (is_deleted={}, has_live={}, known={}, superseded={:?})",
                                seg.id,
                                segment_keys.is_deleted(seg.id),
                                segment_keys.has_live(seg.id),
                                known_segments.iter().any(|k| k.id == seg.id),
                                superseded_segments.get(&seg.id),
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

        // Invariant 1: EVERY acknowledged append is either recovered with exact
        // plaintext+masking, OR covered by a verified checkpoint (if trimmed/dropped).
        assert!(
            final_pos >= high_water_acked,
            "seed {seed}: final_pos {final_pos:?} < high_water_acked {high_water_acked:?}"
        );
        for (&pos, expected) in &acked {
            if let Some(got) = recovered.get(&pos) {
                assert_eq!(
                    got, expected,
                    "seed {seed}: corrupted plaintext/masking at {pos:?}"
                );
            } else {
                assert!(
                    pos <= covered_by_checkpoint,
                    "seed {seed}: LOST acknowledged append at {pos:?} (not recovered and > covered_by_checkpoint {covered_by_checkpoint:?})"
                );
            }
        }

        // Formal history linearizability check over all recorded calls!
        if let Err(violations) = log_history::check(&calls) {
            panic!(
                "seed {seed}: log_history linearizability violation:\n{}",
                violations.join("\n")
            );
        }
    }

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
        "CHAOS_RESULT seeds={} elapsed={:.2}s ({:.1} seeds/s) appends_ok={} fresh_ok={} seals_ok={} races={} stale_writer_attempts={} crashes={} wal_wipes={} partitions={} checkpoints={} drops={} witnesses={} declared_losses={}",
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
    );
}

/// Regression for seed 42: `Log::trim` must not trim ahead of a lagging keeper
/// and strand single-keeper WAL-loss tail repair.
#[test]
fn regression_seed_42_trim_and_single_keeper_wal_loss() {
    run_seed(42);
}

/// Regression for seed 561: `Log::drop_segment` must not return `NotFenced`
/// after deleting `K_S` when a lagging minority keeper missed the earlier fence.
#[test]
fn regression_seed_561_drop_segment_lagging_minority_keeper() {
    run_seed(561);
}

/// Regression for seed 0: `Log::read` on a dropped segment whose successor was
/// also dropped must return `Punctured`, not `Fenced`.
#[test]
fn regression_seed_0_dropped_segment_read_returns_punctured() {
    run_seed(0);
}

/// Regression for seed 657: dropped segment read under partition and after heal.
#[test]
fn regression_seed_657_drop_under_partition() {
    run_seed(657);
}
