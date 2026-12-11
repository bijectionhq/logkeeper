//! Interleaved writer, seal, checkpoint and recovery scenarios over one seeded world.

use super::*;

pub(super) async fn run_seed_async(seed: u64) -> LocalCounts {
    let rng = Rng::new(seed);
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
    let ChaosCluster { keepers, nodes, .. } = &cluster;
    let mut faults = KeeperFaults::default();

    let mut clock_tick: u64 = 0;
    let mut calls: Vec<Call> = Vec::new();

    // Create + initial wake.
    let inv = tick(&mut clock_tick);
    let cold = nodes[0]
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"empty")))
        .await
        .expect("create");
    calls.push(Call {
        invoked: inv,
        returned: tick(&mut clock_tick),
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
    let inv = tick(&mut clock_tick);
    let initial_hot = nodes[0]
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .expect("initial wake");
    let initial_hot = keep_writer(&mut writers, initial_hot);
    calls.push(Call {
        invoked: inv,
        returned: tick(&mut clock_tick),
        db: db.clone(),
        op: Op::Seal {
            expected: cold.version,
            kind: "hot".into(),
        },
        outcome: Outcome::Head(initial_hot.clone()),
    });
    counts.seals_ok += 1;

    // Ground-truth simulation state.
    let acked: BTreeMap<Lsn, Record> = BTreeMap::new();
    let high_water_acked = Lsn(0);
    let prev_fresh_target = Lsn(0);
    let segment_writers: HashMap<SegmentId, KeyDigest> = HashMap::new();

    let active_writer_idx: usize = 0;
    let active_seg: Option<SegmentRef> = hot_seg(&initial_hot.value);
    let active_next_lsn = Lsn(1);
    let current_version: HeadVersion = initial_hot.version;

    let mut known_segments: Vec<SegmentRef> = Vec::new();
    let superseded_segments: HashMap<SegmentId, Lsn> = HashMap::new();
    let dropped_segments: HashSet<SegmentId> = HashSet::new();
    if let Some(s) = &active_seg {
        known_segments.push(s.clone());
    }

    let stale_handles: Vec<(usize, SegmentRef, Lsn)> = Vec::new();
    let stale_versions: Vec<HeadVersion> = vec![cold.version];

    let latest_cp: Option<Checkpoint> = None;
    let latest_cp_root: Option<(Bytes, Lsn, Digest32)> = None;
    let verified_checkpoints: Vec<Checkpoint> = Vec::new();
    let covered_by_checkpoint = Lsn(0);

    let mut declared_loss_durable: Option<Lsn> = None;
    let root_seq: u64 = 0;
    let forked_child_checked = false;
    let parked_once = false;
    // HEADS-v1 (H-a, H-b, H-c): their own generator, so the scenario each
    // seed drew before them is unchanged.
    let hrng = Rng::new(seed ^ 0x4845_4144_535f_7631);
    let seal_ledger = SealLedger::default();

    // (d) On 1 in 25 seeds, immediately test `Lost.durable == DurablePoint::Empty`
    // on a never-flushed created database (before any checkpoint exists).
    if seed % 25 == 24
        && let Some(seg) = active_seg.clone()
    {
        if let Some(writer) = writers.get(&seg.id) {
            let _ = async {
                writer
                    .send(Lsn(1), vec![Record::plain(b"unflushed".to_vec(), [0; 32])])?
                    .await
            }
            .await;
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

    let mut scenario = Scenario {
        cluster,
        db,
        rng,
        hrng,
        counts,
        roots,
        registers,
        segment_keys,
        ledger,
        faults,
        clock_tick,
        calls,
        writers,
        acked,
        high_water_acked,
        prev_fresh_target,
        segment_writers,
        active_writer_idx,
        active_seg,
        active_next_lsn,
        current_version,
        known_segments,
        superseded_segments,
        dropped_segments,
        stale_handles,
        stale_versions,
        latest_cp,
        latest_cp_root,
        verified_checkpoints,
        covered_by_checkpoint,
        declared_loss_durable,
        root_seq,
        forked_child_checked,
        parked_once,
        seal_ledger,
    };
    let steps = 20 + scenario.rng.below(14);
    let rogue_step = (seed % 3 == 1).then(|| scenario.hrng.below(steps));
    let mut rogue_done = false;
    for step in 0..steps {
        if scenario.declared_loss_durable.is_some() {
            break;
        }
        if rogue_step == Some(step) {
            inject_equivocation(
                seed,
                &scenario.cluster.keepers,
                &mut scenario.seal_ledger,
                &mut scenario.hrng,
                &mut scenario.counts,
            )
            .await;
            rogue_done = true;
        }
        scenario.step(step, steps).await;
    }
    scenario.finish(rogue_step, rogue_done).await
}

fn tick(clock: &mut u64) -> u64 {
    *clock += 1;
    *clock
}

struct Scenario {
    cluster: ChaosCluster,
    db: DbRef,
    rng: Rng,
    hrng: Rng,
    counts: LocalCounts,
    roots: Arc<MapRoots>,
    registers: Arc<ChaosRegisters>,
    segment_keys: Arc<ChaosSegmentKeys>,
    ledger: Arc<Mutex<TruthLedger>>,
    faults: KeeperFaults,
    clock_tick: u64,
    calls: Vec<Call>,
    writers: HashMap<SegmentId, Box<dyn Writer>>,
    acked: BTreeMap<Lsn, Record>,
    high_water_acked: Lsn,
    prev_fresh_target: Lsn,
    segment_writers: HashMap<SegmentId, KeyDigest>,
    active_writer_idx: usize,
    active_seg: Option<SegmentRef>,
    active_next_lsn: Lsn,
    current_version: HeadVersion,
    known_segments: Vec<SegmentRef>,
    superseded_segments: HashMap<SegmentId, Lsn>,
    dropped_segments: HashSet<SegmentId>,
    stale_handles: Vec<(usize, SegmentRef, Lsn)>,
    stale_versions: Vec<HeadVersion>,
    latest_cp: Option<Checkpoint>,
    latest_cp_root: Option<(Bytes, Lsn, Digest32)>,
    verified_checkpoints: Vec<Checkpoint>,
    covered_by_checkpoint: Lsn,
    declared_loss_durable: Option<Lsn>,
    root_seq: u64,
    forked_child_checked: bool,
    parked_once: bool,
    seal_ledger: SealLedger,
}

impl Scenario {
    async fn step(&mut self, step: usize, steps: usize) {
        match self.rng.below(100) {
            0..24 => self.append_and_checkpoint().await,
            24..35 => self.observe_fresh_cut().await,
            35..44 => self.resume_stale_writer().await,
            44..56 => self.race_reseal().await,
            56..64 => self.park_reroot_and_wake().await,
            64..71 => self.fork_and_lose_child().await,
            71..78 => self
                .faults
                .crash_or_restart(&self.cluster, &mut self.rng, &mut self.counts),
            78..84 => self.cluster.partition(&mut self.rng, &mut self.counts),
            84..90 => self.trim_and_drop_during_key_outage().await,
            90..96 => {
                self.faults
                    .skew_clock(&self.cluster, &mut self.rng, &mut self.counts)
                    .await
            }
            _ => self.declare_loss(step, steps).await,
        }
    }

    async fn append_and_checkpoint(&mut self) {
        let seed = self.cluster.seed;
        let keepers = &self.cluster.keepers;
        let nodes = &self.cluster.nodes;
        let verifier = &self.cluster.verifier;
        let Some(seg) = self.active_seg.clone() else {
            return;
        };
        // No writer when the seal that installed the segment was
        // ambiguous (it landed, but no capability came back).
        if !self.writers.contains_key(&seg.id) {
            return;
        }
        let w_idx = self.active_writer_idx;
        let batch_len = 1 + self.rng.below(3);
        let mut batch = Vec::with_capacity(batch_len);
        for j in 0..batch_len {
            let pos = self.active_next_lsn.0 + j as u64;
            let mut payload = Vec::with_capacity(16);
            payload.extend_from_slice(&seed.to_le_bytes());
            payload.extend_from_slice(&pos.to_le_bytes());
            let rec = if self.rng.chance(1, 5) {
                Record::masking(payload, [0; 32])
            } else {
                Record::plain(payload, [0; 32])
            };
            batch.push(rec);
        }
        if self.rng.chance(1, 4) && self.stale_handles.len() < 12 {
            self.stale_handles
                .push((w_idx, seg.clone(), self.active_next_lsn));
        }
        let at = self.active_next_lsn;
        let inv = tick(&mut self.clock_tick);
        let res = async { self.writers[&seg.id].send(at, batch.clone())?.await }.await;
        let ret = tick(&mut self.clock_tick);
        match res {
            Ok(app) => {
                self.counts.appends_ok += 1;
                if let Some(&prev_w) = self.segment_writers.get(&seg.id) {
                    assert_eq!(
                        prev_w,
                        nodes[w_idx].key(),
                        "seed {seed}: I3 violation — two writers acked on {:?}",
                        seg.id
                    );
                } else {
                    self.segment_writers.insert(seg.id, nodes[w_idx].key());
                }
                self.ledger.lock().note_append(seg.id, app.end);
                self.seal_ledger.note_batch(&seg, at, app.end, app.chain);
                for (j, rec) in batch.into_iter().enumerate() {
                    let pos = Lsn(at.0 + j as u64);
                    if let Some(prev) = self.acked.insert(pos, rec.clone()) {
                        assert_eq!(prev, rec, "seed {seed}: payload mismatch at {pos:?}");
                    }
                }
                self.high_water_acked = self.high_water_acked.max(app.end);
                self.active_next_lsn = Lsn(app.end.0 + 1);
                self.calls.push(Call {
                    invoked: inv,
                    returned: ret,
                    db: self.db.clone(),
                    op: Op::Append {
                        segment: seg.id,
                        at,
                        count: batch_len as u64,
                    },
                    outcome: Outcome::Appended(app.end),
                });
                if self.rng.chance(1, 2) {
                    self.root_seq += 1;
                    let root_bytes = Bytes::from(format!("r-{seed}-{}", self.root_seq));
                    let last_masking = self
                        .acked
                        .range(..=app.end)
                        .rev()
                        .find(|(_, r)| r.masking)
                        .map(|(p, _)| *p)
                        .unwrap_or(Lsn(0));
                    if let Ok(cp) = self.writers[&seg.id].checkpoint(
                        app.end,
                        root_digest(&root_bytes),
                        last_masking,
                    ) {
                        self.roots.put(
                            root_bytes.clone(),
                            self.db.clone(),
                            app.end,
                            app.chain,
                            RootBasis::Checkpoint(Box::new(cp.clone())),
                        );
                        cp.verify(verifier.as_ref(), self.roots.as_ref())
                            .unwrap_or_else(|e| {
                                panic!("seed {seed}: checkpoint verify failed: {e:?}")
                            });
                        if let CheckpointEvidence::Committed {
                            genesis,
                            batch_seal,
                        } = &cp.evidence
                        {
                            self.seal_ledger
                                .observe(seed, "checkpoint", genesis, batch_seal);
                            self.counts.seals_observed += 1;
                        }
                        verify_checkpoint_matches_keeper_bytes(
                            seed,
                            keepers,
                            &cp,
                            &self.faults.wal_archive,
                        );
                        self.ledger
                            .lock()
                            .note_verified_checkpoint(&self.db, cp.through);
                        self.counts.checkpoints_verified += 1;
                        self.covered_by_checkpoint = self.covered_by_checkpoint.max(cp.through);
                        self.latest_cp_root = Some((root_bytes, app.end, app.chain));
                        self.latest_cp = Some(cp.clone());
                        self.verified_checkpoints.push(cp);
                    }
                }
                // H-a and H-c mid-run, under whatever faults are armed.
                if self.hrng.chance(1, 3) {
                    let reader = &nodes[self.hrng.below(nodes.len())];
                    check_seal_reads(
                        seed,
                        &mut self.seal_ledger,
                        reader,
                        &seg,
                        &mut self.hrng,
                        &mut self.counts,
                    )
                    .await;
                    if let Some(t) = self.seal_ledger.pick_target(seg.id, &mut self.hrng) {
                        check_seal_holding(
                            seed,
                            &mut self.seal_ledger,
                            reader,
                            &*self.writers[&seg.id],
                            &seg,
                            t,
                            &mut self.counts,
                        )
                        .await;
                    }
                }
            }
            Err(err) => {
                self.calls.push(Call {
                    invoked: inv,
                    returned: ret,
                    db: self.db.clone(),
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

    async fn observe_fresh_cut(&mut self) {
        let seed = self.cluster.seed;
        let nodes = &self.cluster.nodes;
        let r_idx = self.rng.below(nodes.len());
        let acked_before = self.high_water_acked;
        let fresh_before = self.prev_fresh_target;
        let inv = tick(&mut self.clock_tick);
        let res = nodes[r_idx].fresh(&self.db).await;
        let ret = tick(&mut self.clock_tick);
        match res {
            Ok(Fresh::Hot { query, .. }) => {
                self.counts.fresh_ok += 1;
                assert!(!query.fenced && query.committed());
                assert!(
                    query.target >= acked_before && query.target >= fresh_before,
                    "seed {seed}: I2 violation: target {:?} < acked {:?} or prev {:?}",
                    query.target,
                    acked_before,
                    fresh_before
                );
                self.prev_fresh_target = self.prev_fresh_target.max(query.target);
                self.calls.push(Call {
                    invoked: inv,
                    returned: ret,
                    db: self.db.clone(),
                    op: Op::Fresh,
                    outcome: Outcome::Cut(query.target),
                });
            }
            Ok(Fresh::Settled(head)) => {
                self.counts.fresh_ok += 1;
                let rec = head.value.recorded();
                if !matches!(
                    head.value,
                    Head::End {
                        cause: EndCause::Lost { .. },
                        ..
                    }
                ) {
                    assert!(rec >= acked_before && rec >= fresh_before);
                    self.prev_fresh_target = self.prev_fresh_target.max(rec);
                }
                self.calls.push(Call {
                    invoked: inv,
                    returned: ret,
                    db: self.db.clone(),
                    op: Op::Fresh,
                    outcome: Outcome::Cut(rec),
                });
            }
            Err(err) => {
                self.calls.push(Call {
                    invoked: inv,
                    returned: ret,
                    db: self.db.clone(),
                    op: Op::Fresh,
                    outcome: Outcome::Failed(err.into()),
                });
            }
        }
    }

    async fn resume_stale_writer(&mut self) {
        let seed = self.cluster.seed;
        let nodes = &self.cluster.nodes;
        if !self.stale_handles.is_empty() {
            let pick = self.rng.below(self.stale_handles.len());
            let (w_idx, old_seg, old_lsn) = self.stale_handles[pick].clone();
            self.counts.stale_writer_attempts += 1;
            let is_superseded = self.superseded_segments.contains_key(&old_seg.id);
            let inv = tick(&mut self.clock_tick);
            let res = match self.writers.get(&old_seg.id) {
                Some(writer) => {
                    async {
                        writer
                            .send(old_lsn, vec![Record::plain(b"stale".to_vec(), [0; 32])])?
                            .await
                    }
                    .await
                }
                // Never held (an ambiguous install): nothing can append.
                None => Err(WriteError::Definite(Refusal::NotWriter)),
            };
            let ret = tick(&mut self.clock_tick);
            match res {
                Ok(app) => {
                    assert!(
                        !is_superseded,
                        "seed {seed}: stale/pre-park writer acked on superseded segment {:?}",
                        old_seg.id
                    );
                    if let Some(&prev_w) = self.segment_writers.get(&old_seg.id) {
                        assert_eq!(prev_w, nodes[w_idx].key());
                    } else {
                        self.segment_writers.insert(old_seg.id, nodes[w_idx].key());
                    }
                    self.ledger.lock().note_append(old_seg.id, app.end);
                    self.seal_ledger
                        .note_batch(&old_seg, old_lsn, app.end, app.chain);
                    self.acked
                        .insert(old_lsn, Record::plain(b"stale".to_vec(), [0; 32]));
                    self.high_water_acked = self.high_water_acked.max(app.end);
                    if self.active_seg.as_ref().map(|s| s.id) == Some(old_seg.id) {
                        self.active_next_lsn = self.active_next_lsn.max(Lsn(app.end.0 + 1));
                    }
                    self.calls.push(Call {
                        invoked: inv,
                        returned: ret,
                        db: self.db.clone(),
                        op: Op::Append {
                            segment: old_seg.id,
                            at: old_lsn,
                            count: 1,
                        },
                        outcome: Outcome::Appended(app.end),
                    });
                }
                Err(err) => {
                    self.calls.push(Call {
                        invoked: inv,
                        returned: ret,
                        db: self.db.clone(),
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
        if let Some(&old_ver) = self.stale_versions.first()
            && old_ver < self.current_version
        {
            let n_idx = self.rng.below(nodes.len());
            let res = nodes[n_idx]
                .seal(&self.db, old_ver, Next::Hot { checkpoint: None })
                .await;
            assert!(
                res.is_err(),
                "seed {seed}: seal at stale version {old_ver:?} < {:?} succeeded",
                self.current_version
            );
        }
    }

    async fn race_reseal(&mut self) {
        let seed = self.cluster.seed;
        let nodes = &self.cluster.nodes;
        if self.rng.chance(2, 3) {
            tokio::time::sleep(Q + Duration::from_millis(10)).await;
        }
        let Ok(Some(head)) = nodes[0].head(&self.db).await else {
            return;
        };
        self.current_version = head.version;
        let a_idx = self.rng.below(nodes.len());
        let b_idx = (a_idx + 1 + self.rng.below(nodes.len() - 1)) % nodes.len();
        let cp_opt = match &head.value {
            Head::Hot { .. } => self.latest_cp.clone(),
            _ => None,
        };

        // Inject register faults (a) or key create faults (b) before the race!
        match self.rng.below(6) {
            0 => {
                self.registers.arm_put(PutFault::AmbiguousSucceeded);
                if self.rng.chance(1, 2) {
                    // Also inject transient GET 5xx so put_head's settle-read fails,
                    // forcing the caller into CasOutcome::Ambiguous while the write
                    // actually committed in the register!
                    self.registers.arm_get_5xx(5);
                    self.counts.reg_5xx += 1;
                }
                self.counts.reg_ambig_ok += 1;
            }
            1 => {
                self.registers.arm_put(PutFault::AmbiguousFailed);
                self.counts.reg_ambig_fail += 1;
            }
            2 => {
                self.registers.arm_put(PutFault::Transient5xx);
                self.counts.reg_5xx += 1;
            }
            3 => {
                self.segment_keys.arm_create(if self.rng.chance(1, 2) {
                    KeyCreateFault::Fail
                } else {
                    KeyCreateFault::AmbiguousTimeout
                });
                self.counts.key_create_faults += 1;
            }
            _ => {}
        }

        self.counts.concurrent_races += 1;
        let inv = tick(&mut self.clock_tick);
        let (ra, rb) = tokio::join!(
            nodes[a_idx].seal(
                &self.db,
                head.version,
                Next::Hot {
                    checkpoint: cp_opt.clone(),
                }
            ),
            nodes[b_idx].seal(&self.db, head.version, Next::Hot { checkpoint: cp_opt }),
        );
        let ret = tick(&mut self.clock_tick);
        self.registers.clear_faults();
        self.segment_keys.clear_faults();
        assert!(
            !(ra.is_ok() && rb.is_ok()),
            "seed {seed}: T1/I8 violation — BOTH concurrent seals won at {:?}",
            head.version
        );

        // Reconcile ground truth from the strongly consistent head register
        // (crucial when an ambiguous CAS actually committed!).
        let after = nodes[0]
            .head(&self.db)
            .await
            .expect("strong head")
            .expect("head");
        if after.version > head.version {
            assert_eq!(after.version, HeadVersion(head.version.0 + 1));
            self.counts.seals_ok += 1;
            self.stale_versions.push(head.version);
            self.current_version = after.version;
            if let Some(prev_seg) = self.active_seg.clone() {
                if self.stale_handles.len() < 16 {
                    self.stale_handles.push((
                        self.active_writer_idx,
                        prev_seg.clone(),
                        self.active_next_lsn,
                    ));
                }
                if let Some(new_seg) = hot_seg(&after.value) {
                    let prev_end = new_seg.genesis.predecessor_end();
                    assert!(
                        prev_end >= self.high_water_acked,
                        "seed {seed}: durability violation on handover: {prev_end:?} < {:?}",
                        self.high_water_acked
                    );
                    self.superseded_segments.insert(prev_seg.id, prev_end);
                    self.active_writer_idx = if new_seg.genesis.writer == key_of(1) {
                        0
                    } else if new_seg.genesis.writer == key_of(2) {
                        1
                    } else {
                        2
                    };
                    self.active_next_lsn = new_seg.genesis.base;
                    self.known_segments.push(new_seg.clone());
                    self.active_seg = Some(new_seg);
                }
            } else if let Some(new_seg) = hot_seg(&after.value) {
                self.active_writer_idx = if new_seg.genesis.writer == key_of(1) {
                    0
                } else if new_seg.genesis.writer == key_of(2) {
                    1
                } else {
                    2
                };
                self.active_next_lsn = new_seg.genesis.base;
                self.known_segments.push(new_seg.clone());
                self.active_seg = Some(new_seg);
            }
            // Record winning seal outcome if caller saw Ok.
            if let Ok(sealed) = ra.or(rb) {
                let h = keep_writer(&mut self.writers, sealed);
                self.calls.push(Call {
                    invoked: inv,
                    returned: ret,
                    db: self.db.clone(),
                    op: Op::Seal {
                        expected: head.version,
                        kind: "hot".into(),
                    },
                    outcome: Outcome::Head(h),
                });
            }
        }
    }

    async fn park_reroot_and_wake(&mut self) {
        let seed = self.cluster.seed;
        let keepers = &self.cluster.keepers;
        let nodes = &self.cluster.nodes;
        let verifier = &self.cluster.verifier;
        if self.parked_once || !self.faults.down_keepers.is_empty() {
            return;
        }
        let Some(seg) = self.active_seg.clone() else {
            return;
        };
        // Heal links briefly so park + wake completes deterministically.
        for m in keepers.members() {
            for n in 1u8..=3 {
                keepers.cut(key_of(n), m.keeper, false);
            }
        }
        let pre_park_writer = self.active_writer_idx;
        let pre_park_seg = seg.clone();
        let pre_park_lsn = self.active_next_lsn;
        let Ok(Some(cur)) = nodes[pre_park_writer].head(&self.db).await else {
            return;
        };
        let pre_park_ver = cur.version;
        // Read exact tip chain for parking at E.
        let park_end = self.high_water_acked.max(seg.genesis.predecessor_end());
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
                _ => return,
            }
        } else {
            chain_base(seg.id)
        };
        let park_mask = self
            .acked
            .range(..=park_end)
            .rev()
            .find(|(_, r)| r.masking)
            .map(|(p, _)| *p)
            .unwrap_or(seg.genesis.masking_base);
        self.root_seq += 1;
        let park_root = Bytes::from(format!("park-{seed}-{}", self.root_seq));
        let inv = tick(&mut self.clock_tick);
        let parked = match nodes[pre_park_writer]
            .seal(
                &self.db,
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
            Err(_) => return,
        };
        self.calls.push(Call {
            invoked: inv,
            returned: tick(&mut self.clock_tick),
            db: self.db.clone(),
            op: Op::Seal {
                expected: cur.version,
                kind: "park".into(),
            },
            outcome: Outcome::Head(parked.clone()),
        });
        self.counts.seals_ok += 1;
        self.parked_once = true;
        self.superseded_segments.insert(pre_park_seg.id, park_end);
        self.stale_versions.push(pre_park_ver);
        self.stale_handles
            .push((pre_park_writer, pre_park_seg.clone(), pre_park_lsn));

        // Extract the Sealed checkpoint from the parked Cold head, store root, verify!
        let parked_cp = match &parked.value {
            Head::Cold(ColdImage {
                basis: RootBasis::Checkpoint(cp),
                cut: Cut { through, chain, .. },
                ..
            }) => {
                self.roots.put(
                    park_root.clone(),
                    self.db.clone(),
                    *through,
                    *chain,
                    RootBasis::Checkpoint(cp.clone()),
                );
                cp.verify(verifier.as_ref(), self.roots.as_ref())
                    .unwrap_or_else(|e| {
                        panic!("seed {seed}: parked Sealed checkpoint failed verify: {e:?}")
                    });
                verify_checkpoint_matches_keeper_bytes(
                    seed,
                    &keepers,
                    cp,
                    &self.faults.wal_archive,
                );
                self.ledger
                    .lock()
                    .note_verified_checkpoint(&self.db, cp.through);
                self.counts.checkpoints_verified += 1;
                self.covered_by_checkpoint = self.covered_by_checkpoint.max(cp.through);
                self.latest_cp_root = Some((park_root, *through, *chain));
                self.latest_cp = Some((**cp).clone());
                self.verified_checkpoints.push((**cp).clone());
                (**cp).clone()
            }
            other => {
                panic!("seed {seed}: park did not produce Cold(Checkpoint): {other:?}")
            }
        };

        // (d) Cold Reroot (`RootBasis::Reroot { prev, leaves }`) on 50% of parks!
        let mut wake_from_ver = parked.version;
        let mut expected_wake_base = Lsn(park_end.0 + 1);
        if self.rng.chance(1, 2) {
            let leaf1 = [0xA1; 32];
            let leaf2 = [0xB2; 32];
            let leaves = vec![leaf1, leaf2];
            let rr_through = Lsn(park_end.0 + 2);
            let rr_chain = chain_fold_leaves(parked_cp.chain, &leaves);
            self.root_seq += 1;
            let rr_root = Bytes::from(format!("reroot-{seed}-{}", self.root_seq));
            let inv = tick(&mut self.clock_tick);
            let rerooted = nodes[(pre_park_writer + 1) % nodes.len()]
                .seal(
                    &self.db,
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
            self.calls.push(Call {
                invoked: inv,
                returned: tick(&mut self.clock_tick),
                db: self.db.clone(),
                op: Op::Seal {
                    expected: parked.version,
                    kind: "reroot".into(),
                },
                outcome: Outcome::Head(rerooted.clone()),
            });
            // Verify Reroot basis directly against the parked checkpoint!
            rerooted
                .value
                .check_basis(&self.db, verifier.as_ref(), Some(self.roots.as_ref()))
                .unwrap_or_else(|e| panic!("seed {seed}: Reroot check_basis failed: {e:?}"));
            assert!(matches!(
                &rerooted.value,
                Head::Cold(ColdImage {
                    basis: RootBasis::Reroot { .. },
                    ..
                })
            ));
            self.roots.put(
                rr_root,
                self.db.clone(),
                rr_through,
                rr_chain,
                match &rerooted.value {
                    Head::Cold(ColdImage { basis, .. }) => basis.clone(),
                    _ => unreachable!(),
                },
            );
            self.counts.reroots_ok += 1;
            self.counts.seals_ok += 1;
            self.covered_by_checkpoint = self.covered_by_checkpoint.max(rr_through);
            self.high_water_acked = self.high_water_acked.max(rr_through);
            wake_from_ver = rerooted.version;
            expected_wake_base = Lsn(rr_through.0 + 1);
        }

        // Wake on a DIFFERENT node!
        let new_w = (pre_park_writer + 1) % nodes.len();
        let inv = tick(&mut self.clock_tick);
        let woke = nodes[new_w]
            .seal(&self.db, wake_from_ver, Next::Hot { checkpoint: None })
            .await
            .unwrap_or_else(|e| panic!("seed {seed}: wake after park failed: {e:?}"));
        let woke = keep_writer(&mut self.writers, woke);
        self.calls.push(Call {
            invoked: inv,
            returned: tick(&mut self.clock_tick),
            db: self.db.clone(),
            op: Op::Seal {
                expected: wake_from_ver,
                kind: "hot".into(),
            },
            outcome: Outcome::Head(woke.clone()),
        });
        let woke_seg = hot_seg(&woke.value).expect("woke Hot");
        assert_eq!(woke_seg.genesis.base, expected_wake_base);
        self.active_writer_idx = new_w;
        self.active_seg = Some(woke_seg.clone());
        self.active_next_lsn = woke_seg.genesis.base;
        self.current_version = woke.version;
        self.known_segments.push(woke_seg);
        self.counts.seals_ok += 1;
        self.counts.parks_and_wakes += 1;

        // Stale pre-park writer IMMEDIATELY resumes and tries append, trim, and stale seal:
        // ALL MUST BE REFUSED!
        self.counts.stale_writer_attempts += 1;
        if let Some(writer) = self.writers.get(&pre_park_seg.id) {
            assert!(
                async {
                    writer
                        .send(
                            pre_park_lsn,
                            vec![Record::plain(b"pre-park".to_vec(), [0; 32])],
                        )?
                        .await
                }
                .await
                .is_err(),
                "seed {seed}: stale pre-park writer append succeeded!"
            );
        }
        assert!(
            nodes[pre_park_writer]
                .seal(&self.db, pre_park_ver, Next::Hot { checkpoint: None },)
                .await
                .is_err(),
            "seed {seed}: stale pre-park writer seal succeeded!"
        );
    }

    async fn fork_and_lose_child(&mut self) {
        let seed = self.cluster.seed;
        let keepers = &self.cluster.keepers;
        let nodes = &self.cluster.nodes;
        let verifier = &self.cluster.verifier;
        if self.forked_child_checked || !self.faults.down_keepers.is_empty() {
            return;
        }
        let Some(parent_cp) = self.latest_cp.clone() else {
            return;
        };
        if parent_cp.through.0 == 0 {
            return;
        }
        self.forked_child_checked = true;
        for m in keepers.members() {
            for n in 1u8..=3 {
                keepers.cut(key_of(n), m.keeper, false);
            }
        }
        let cap = Lsn(1 + (self.rng.next_u64() % parent_cp.through.0));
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
            .check_basis(&child_db, verifier.as_ref(), Some(self.roots.as_ref()))
            .unwrap_or_else(|e| panic!("seed {seed}: Fork check_basis failed: {e:?}"));
        self.counts.forks_ok += 1;

        // Wake the fork child, verify base == cap + 1 and masking_base == min(parent.last_masking, cap).
        let child_hot = nodes[1]
            .seal(
                &child_db,
                child_cold.version,
                Next::Hot { checkpoint: None },
            )
            .await
            .unwrap_or_else(|e| panic!("seed {seed}: fork child wake failed: {e:?}"));
        let child_hot = keep_writer(&mut self.writers, child_hot);
        let c_seg = hot_seg(&child_hot.value).expect("child Hot");
        assert_eq!(c_seg.genesis.base, Lsn(cap.0 + 1));
        assert_eq!(c_seg.genesis.masking_base, f_mask);
        let _ = self.writers[&c_seg.id]
            .send(
                Lsn(cap.0 + 1),
                vec![Record::plain(b"child".to_vec(), [0; 32])],
            )
            .unwrap()
            .await
            .expect("child append");

        // On 50% of forks, lose 2 keepers of this never-flushed fork child and declare loss:
        // `Lost.durable` MUST resolve to `DurablePoint::Fork { parent, cap }`!
        if self.rng.chance(1, 2) {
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
            self.counts.birth_lost_ok += 1;
        }
    }

    async fn trim_and_drop_during_key_outage(&mut self) {
        let seed = self.cluster.seed;
        let nodes = &self.cluster.nodes;
        exercise_key_home_outages(
            seed,
            self.segment_keys.as_ref(),
            self.active_seg.as_ref(),
            &mut self.rng,
            &mut self.counts,
        )
        .await;

        // Trim & Drop (with fail-closed K_S delete fault + retry!).
        if let Some(cp) = self.latest_cp.clone() {
            if let Some(seg) = self.active_seg.clone() {
                let _ = nodes[self.active_writer_idx].trim(&seg, &cp).await;
                self.seal_ledger.note_trim(seg.id, cp.through);
            }
            for seg in self.known_segments.clone() {
                if self.dropped_segments.contains(&seg.id) {
                    continue;
                }
                if let Some(&end) = self.superseded_segments.get(&seg.id) {
                    if cp.through >= end {
                        // 50% of the time, fail K_S delete mid-drop (either direct delete
                        // error or secondary key bucket down): MUST fail closed!
                        if self.rng.chance(1, 2) {
                            let via_secondary = self.rng.chance(1, 2);
                            if via_secondary {
                                self.segment_keys.set_secondary_down(true);
                            } else {
                                self.segment_keys.set_fail_delete(true);
                            }
                            let fail_res = nodes[0].drop_segment(&seg, &cp).await;
                            self.segment_keys.set_secondary_down(false);
                            self.segment_keys.set_fail_delete(false);
                            assert!(
                                fail_res.is_err(),
                                "seed {seed}: drop_segment succeeded when K_S delete failed (via_secondary={via_secondary})!"
                            );
                            assert!(
                                self.segment_keys.has_live(seg.id),
                                "seed {seed}: failed delete still removed K_S!"
                            );
                            self.counts.key_delete_fail_closed += 1;
                        }
                        // Retry drop with key home healthy!
                        if nodes[0].drop_segment(&seg, &cp).await.is_ok() {
                            self.counts.drops_ok += 1;
                            self.dropped_segments.insert(seg.id);
                            assert!(self.segment_keys.is_deleted(seg.id));
                            assert!(!self.segment_keys.has_live(seg.id));
                            assert_eq!(
                                self.segment_keys.get(seg.db(), seg.id).await.unwrap_err(),
                                SegmentKeyError::Punctured
                            );
                            if end >= seg.genesis.base {
                                let read_res = nodes[0].read(&seg, seg.genesis.base, 16).await;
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
                        assert!(self.segment_keys.has_live(seg.id));
                    }
                }
            }
        }
    }

    async fn declare_loss(&mut self, step: usize, steps: usize) {
        let seed = self.cluster.seed;
        let keepers = &self.cluster.keepers;
        let nodes = &self.cluster.nodes;
        if seed % 12 == 11
            && step >= steps / 2
            && let Some(seg) = self.active_seg.clone()
        {
            let lost_k1 = seg.genesis.members[0].keeper;
            let lost_k2 = seg.genesis.members[1].keeper;
            keepers.stop(lost_k1);
            keepers.stop(lost_k2);
            self.faults.down_keepers.insert(lost_k1);
            self.faults.down_keepers.insert(lost_k2);
            let Ok(Some(head)) = nodes[0].head(&self.db).await else {
                return;
            };
            let normal = nodes[0]
                .seal(&self.db, head.version, Next::Hot { checkpoint: None })
                .await;
            assert!(normal.is_err());
            let (durable_cp, durable_through, durable_root) =
                if let (Some(cp), Some((root_bytes, thr, _))) =
                    (self.latest_cp.clone(), self.latest_cp_root.clone())
                {
                    (Some(cp), thr, Some(root_bytes))
                } else {
                    (None, Lsn(0), None)
                };
            let inv = tick(&mut self.clock_tick);
            let lost_head = nodes[0]
                .seal(
                    &self.db,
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
            self.calls.push(Call {
                invoked: inv,
                returned: tick(&mut self.clock_tick),
                db: self.db.clone(),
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
            self.counts.declared_losses += 1;
            self.declared_loss_durable = Some(durable_through);
            assert_eq!(
                nodes[0]
                    .seal(&self.db, lost_head.version, Next::Hot { checkpoint: None })
                    .await,
                Err(WriteError::Definite(Refusal::Ended {
                    current: Box::new(lost_head.clone()),
                }))
            );
        }
    }

    async fn finish(self, rogue_step: Option<usize>, rogue_done: bool) -> LocalCounts {
        let Self {
            cluster,
            db,
            mut rng,
            mut hrng,
            mut counts,
            roots,
            registers,
            segment_keys,
            mut faults,
            calls,
            writers,
            acked,
            high_water_acked,
            prev_fresh_target,
            active_seg,
            known_segments,
            superseded_segments,
            dropped_segments,
            latest_cp,
            verified_checkpoints,
            covered_by_checkpoint,
            declared_loss_durable,
            mut seal_ledger,
            ..
        } = self;
        let ChaosCluster {
            seed,
            keepers,
            ports,
            nodes,
            verifier,
            scope,
        } = &cluster;
        let seed = *seed;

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
                        .unwrap_or_else(|e| {
                            panic!("seed {seed}: final recovery seal failed: {e:?}")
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
}
