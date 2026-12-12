# Formal verification inventory

The inventory records the current source bindings and their verification status.
The convergence pass must record its exact source revision and results.

## Status vocabulary

| Status | Meaning |
| --- | --- |
| **Unverified** | Source or model is present and awaits a run at the current revision. |
| **Pending** | The spec is written; the shipped code it governs has not landed, so the function is a stub (`external_body`) and nothing calls it. |
| **Not started** | Named, with no spec or model yet. |
| **Tested** | Checked by Rust unit, property or integration tests only. |
| **Premise** | Stated assumption, not proved. |

## Verus areas

| Area | Status | Production code |
| --- | --- | --- |
| [`log_rules`](verus/log_rules/README.md) | Unverified. See [the area manifest](verus/log_rules/area.json) for the function floor and controls. | `law/src/segment.rs` (the keeper step's and writer's rules, the trim gate, the `K_S` genesis ordering, the witness time) and `law/src/acceptance.rs` (checkpoint, fence certificate, drop, roll, masking binding, witness inliers) |

## IDEAL §0 segment keeper, writer and contract laws (`log_rules`)

Each law is a pure function that the shipped code decides through: in `law/src/segment.rs`
for the keeper's step function (`Segments::step`, `keeper/src/core/mod.rs`) and the client's writer
(`WriterCore::send`, `src/writer/append.rs`, and the ordered pipeline in `src/writer/pipeline.rs`), in `law/src/acceptance.rs` for `Checkpoint::verify_evidence`,
`FenceCertificate::admits_for`, `admit_drop`, `roll_due` and the masking binding
(`sealed_masking`, `Record::masking_matches_sealed`). Each carries a Verus spec, a law in
`verification/verus/log_rules/laws.rs`, controls in `area.json` that mutate it and must fail at
its postcondition, and Rust tests. `law_tests` is `keeper/src/core/law_tests.rs`: 300 random runs
of the shipped step function (appends that skip this keeper, conflicting retries, fences,
genuine and forged repairs, trims, beacons, drops and expiry), checking K2 to K7 after every
step and replay at the end.

The current [area manifest](verus/log_rules/area.json) owns the
minimum verified-function count and the enabled controls. The 2026-12-04
result was recorded against earlier source. Each baseline and control here
is pending a run of the current identity.

| ID | Law | Rules | Status | Controls | Rust tests |
| --- | --- | --- | --- | --- | --- |
| K1 | An append is admitted iff the caller holds the writer key, ¬`fenced`, `at = accepted + 1`, the records chain onto the keeper's last, and the batch seal verifies | `admits_append`, `held_prefix` | **Unverified** | `append-after-fence` | `logkeeper_law::segment::tests::k1_*`, `keeper::tests::appends_come_only_from_the_writer_and_stop_at_the_fence`, `law_tests` |
| K1/K2 scope | The writer key authorizes only under a certificate whose cell, storage domain and pool are the genesis's (never a reserved pool); R88: reads, fences, repair and drop are admitted from any pool of the genesis's domain, never another domain or cell; otherwise `NotInScope` (ba6b00b6, IDEAL L7, R88) | `in_scope`, `writer_authorized` | **Unverified** | `writer-key-out-of-scope`, `reserved-pool-in-scope`, `own-verb-crosses-pool`, `verb-crosses-domain` | `logkeeper_law::segment::tests::the_writer_key_authorizes_only_in_scope`, `another_pool_of_the_domain_reads_and_fences_but_never_writes`, `another_domain_cell_or_a_reserved_pool_is_never_in_scope`, the keeper scope tests |
| K2 | `fenced` is monotone; once fenced, no append is admitted and only repair changes `accepted`; a non-writer fences only after `q` of writer silence | `fenced_after`, `may_store`, `fence_wait` | **Unverified** | `fence-unset`, `outsider-fences-without-waiting` | `logkeeper_law::segment::tests::k2_*`, `law_tests` |
| K3 | A held position never changes bytes or masking bit | `held_prefix` (stores land above `accepted`); the byte comparison is Rust only (see the note below) | **Unverified** (stores above `accepted`), Tested (bytes) | `store-lands-on-a-held-position` | `law_tests` |
| K4 | `last_masking` is the highest masking position ≤ `accepted`, or `masking_base`; monotone, including across trim and drop | `masking_step` | **Unverified** (step rule), Rust test pending (across drop) | `masking-lowered` | `logkeeper_law::segment::tests::k4_*`, `law_tests` |
| K4 binding | A record's masking bit is accepted (keeper `Append`/`Repair`, reader open, proof) only if `masking == sealed[0]`; an empty record or a leading byte other than 0 or 1 binds no bit | `masking_of`, `masking_bound` (contract) | **Unverified** | `masking-bit-unbound`, `masking-from-any-byte` | `logkeeper_law::acceptance::tests::drop_roll_and_masking_rules`, `segment_keys` tests, `keeper::tests` (flipped bit refused `Malformed`) |
| K5 | Repair is accepted only as a chain-consistent continuation covered by a valid writer seal, never diverging from the keeper's prefix | `seal_covers`, `repair_keeps` | **Unverified** | `repair-unfenced`, `cover-without-a-seal` | `logkeeper_law::segment::tests::k5_*`, `keeper::tests::repair_*`, `law_tests` |
| K6 | Trim is gated on a covering checkpoint of the segment's database that verified (`Log::trim`, through `trim_through`), and the keeper reclaims only positions ≤ its `through` and ≤ `accepted`: the retained base becomes `min(through, accepted) + 1` and never decreases; expiry applies only to an empty, never-appended segment; tombstones are permanent | `trim_through`, `trim_base`, `expires`; `Checkpoint::verify` itself (crypto, root fetch) and tombstones Rust only | **Unverified** (gate, trim rule, expiry), Rust test pending (tombstones) | `trim-ungated`, `trim-past-coverage`, `trim-gate-passes-max`, `trim-past-through`, `trim-saturates-at-max`, `expire-a-written-segment` | `logkeeper_law::segment::tests::k6_*`, `keeper::tests::expiry_*`, `keeper::tests::a_dropped_segment_leaves_a_tombstone`, `law_tests` |
| K7 | Within a keeper incarnation, `commit_seen` never decreases (a drop keeps it); after a restart it restarts at ≥ the max commit over replayed seals. Raised commit notes are persisted in the keeper store | `commit_after` | **Unverified** (step rule), Rust tests pending (restart, drop) | `commit-regresses` | `logkeeper_law::segment::tests::k7_*`, `law_tests` |
| T | A keeper's signed witness time never goes backwards: it signs `max(now, last)` with `last` kept in memory and persisted (`<dir>/witness`, synced before the reply), and answers `SegRefusal::ClockAhead` iff `now > last + max_step`, `max_step` being `MAX_WITNESS_STEP` (10 min) plus the monotonic time since the incarnation's last signature (unbounded for its first) | `witness_time`; the persistence and the step bound's inputs Rust only | **Unverified** (rule), Rust tests pending (persistence, restart) | `witness-signs-backwards`, `witness-signs-a-jump` | `logkeeper_law::segment::tests::t_witness_time_is_monotone_and_bounded`, `keeper/src/core/tests/witness.rs::witness_time_never_goes_backwards_and_refuses_a_wild_jump`, `store::tests::the_last_witness_time_survives_a_restart`, `tests::a_witness_needs_a_quorum_of_zones_refuses_other_cells_and_writes_nothing` |
| T inliers | A witness (`Witnessed::of`, `Witnessed::check`, `Log::witness`) drops the answers more than `MAX_WITNESS_STEP` above the lower median of their times before `lo`/`hi`, keeps every signed answer as evidence, and requires the inliers to span `QUORUM` zones and otherwise returns a read refusal (`Refusal::Unreachable`, or `Refusal::NotInScope` if a keeper refused the scope); no kept answer exceeds `median + max_step` and the least time is always kept (`lo` unchanged). A keeper stuck ahead (persisted `last` more than `MAX_WITNESS_STEP` past its wall clock) logs an incident and exports `logkeeper_witness_ahead_seconds` and `logkeeper_witness_stuck` (alert `LogkeeperWitnessStuckAhead`). A stuck majority is the median and is not dropped | `count_at_most`, `witness_median`, `witness_inliers` (contract); the zone quorum, the evidence kept and the exporter Rust only | **Unverified** (rule), Rust tests pending (witness, check, exporter) | `witness-keeps-a-wild-answer`, `witness-drops-the-least`, `witness-bound-ignores-the-median`, `witness-median-is-the-highest` | `logkeeper_law::acceptance::tests::witness_inliers_keep_the_median_neighbourhood`, `tests::a_witness_drops_one_keeper_stuck_in_the_future`, `tests::a_witness_refuses_when_no_quorum_survives_the_drop`, `server/src/metrics.rs::metrics_tests::the_exporter_shows_a_last_witness_time_ahead_of_the_clock` |
| Q | The query combination is a pure function of the quorum (SPEC §5): `fenced` = any; `target` = max `accepted`; `commit` = max(min `accepted`, max `commit_seen`), capped at `target`; `last_masking` = max, capped at `target` | `summary_of`, `summary_join`, `answer` (used by `combine`) | **Unverified** (quorums of two and three) | `query-fenced-needs-all`, `query-commit-uncapped` | `logkeeper_law::segment::tests::q_combination_is_the_spec_table` |
| W1 | The writer appends nothing before it observed its own head CAS succeed, nor once broken or degraded | `installs`, `writer_may_append` | **Unverified** | `install-before-cas`, `append-while-broken` | `logkeeper_law::segment::tests::w_*`, `tests::no_append_before_the_writers_own_cas` |
| W3 | `K_S` genesis ordering (50cf34e1): a segment reaches the head CAS only from a `Ready` genesis, which needs `K_S` created; after a lost or ambiguous CAS its `K_S` is recorded as an orphan, never deleted, and an ambiguous CAS does not fence; orphaned keys are deleted only after a won CAS, never one in the installed segment's head chain or above its base | `genesis_step`, `after_cas`, `orphan_deletable` | **Unverified** | `genesis-ready-without-key`, `ambiguous-cas-deletes-orphans`, `lost-cas-forgets-the-key`, `ambiguous-cas-fences`, `orphan-in-head-chain-deleted` | `logkeeper_law::segment::tests::w3_*`, the `ambiguous_or_failed_cas` tests |
| W2 | The writer self-seals on `Fenced`, `NotFound` or `Expired` | `break_on`, `needs_reseal` | **Unverified** | `not-found-does-not-self-seal`, `broken-without-reseal` | `logkeeper_law::segment::tests::w_*`, `tests::partial_fence_liveness_writer_self_seals_and_readers_answer`, `tests::an_expired_empty_segment_makes_the_writer_self_seal` |
| CP-C | A `Committed` checkpoint is accepted iff `through ≥ genesis.base`, its batch seal verifies, `seal.last == through`, `seal.chain == chain` and `seal.commit ≥ through`; the first failed condition names the refusal (SPEC §3.2) | `committed_verdict` (contract) | **Unverified** | `committed-seal-elsewhere`, `committed-uncommitted` | `contract` checkpoint tests, `logkeeper_law::acceptance::tests::committed_accepts_exactly_a_matching_committed_seal` |
| CP-S | A `Sealed` checkpoint (and a predecessor's fence) is admitted only by a quorum certificate whose max accepted `E == through`, with the chain at `E`; a declared loss's certificate admits only the predecessor end, without a quorum | `certificate_admits` (contract) | **Unverified** | `sealed-below-e`, `sealed-without-quorum` |
| Fence | `FenceCertificate::check_for`: a certificate is accepted only if its replies are pairwise-distinct members, each signature verified (an input), each at or above the predecessor end (at it only with the base chain); `E` is the max `accepted` over them (or the predecessor end), every reply at `E` carries the same chain, and it is a quorum iff it has ≥ `QUORUM` replies, which with `MEMBERS = 3`, `QUORUM = 2` is more than half the members | `fence_end`, `is_member`, `seen_before`, `digest_eq` (contract) | **Unverified** | `fence-accepts-a-non-member`, `fence-counts-a-member-twice`, `fence-unsigned-reply`, `fence-chains-disagree-at-e`, `fence-quorum-of-one`, `fence-end-not-max`, `digest-eq-prefix`, `member-lookup-any` | `logkeeper_law::acceptance::tests::fence_end_is_the_max_over_distinct_signed_members` (contract), the fence and checkpoint tests | `contract` checkpoint tests ("Sealed checkpoint verifies only when max accepted E == through"), `logkeeper_law::acceptance::tests::a_sealed_certificate_needs_a_quorum_at_its_end` |
| Drop | `admit_drop` derives `E(S)` as the end a successor's genesis recorded, else a `Sealed` checkpoint of `S`'s own `through`, else the fenced quorum's `target`; `drop_admitted(coverage, E)` iff `coverage.through ≥ E`, so a drop is admitted only with coverage ≥ that `E` (≥ the recorded end whenever one exists) | `drop_end`, `drop_covers` (contract; walking the head chain to find a recorded end is Rust-tested) | **Unverified** (derivation, rule), Tested (chain walk) | `drop-uncovered`, `drop-end-ignores-recorded` | conformance `drop_segment_requires_verified_covering_checkpoint` |
| Roll | `roll_due(age, records, d_seg, max)` iff `age ≥ d_seg` or `records ≥ max` | `law/src/acceptance.rs::roll_due` (whole nanoseconds) | **Unverified** | `roll-late` | `law/src/acceptance.rs::tests::drop_roll_and_masking_rules` |

- **K3, bytes.** Not verified in Verus. The held records live in `Live` as a
  `VecDeque<Record>` whose payloads are `bytes::Bytes`, coupled with the chain digests, the
  seal map and the retained base, and `Live::extension`/`extend`/`trim` mutate them together.
  Verus has no specification of `Bytes` or of `Record` equality, and a proof over a `Seq`
  model would not be linked to that code. What is verified is the half that decides where a
  store lands (`held_prefix`: new records start at `accepted + 1`); that a store only appends
  and that offered held positions are compared byte for byte is checked by `law_tests`.

K8 (forget, epoch keys, manifests, floors) was deleted with
§0.1 and has no law. The first Verus run found `trim_base`'s spec (685567a0) false at
`u64::MAX`, where `base` used to saturate; `trim_base` now uses checked arithmetic and refuses
`TrimOutcome::Overflow` (`SegRefusal::Malformed` / `WriteError::Definite(Refusal::InvalidBasis)`) when `through + 1`
would overflow `u64` (no saturation), and `Log::trim` refuses such a checkpoint before
verifying it (`trim_through`). Verified (dba1c460): `trim_base` refuses exactly when
`through == u64::MAX` and otherwise advances the base strictly upward or leaves it unchanged;
a gated trim never reaches the refusal (`k6_trim_is_gated_on_a_covering_checkpoint`);
controls `trim-saturates-at-max`, `trim-gate-passes-max`.

Notes on the statements as shipped:

- **Q, `commit`.** The shipped combination caps `commit` at `target`
  (`min(max(min accepted, max commit_seen), target)`); SPEC r4 §2.5 states it uncapped. The
  cap only lowers a value above `target`, which a fresh read would not use (it answers once
  `commit ≥ target`), so T2 is unaffected. The law states the shipped form.
- **K4 and K7 across a drop.** A tombstone keeps the live segment's `accepted`,
  `commit_seen` and `last_masking` (and reports `base = accepted + 1`), so no scalar a keeper
  reports for a segment decreases when it is dropped, by `drop_segment` or by expiry. Verus
  states K4 and K7 over the step rules; the carry-over into the tombstone is Rust-tested
  (`law_tests`, `tests::a_tombstone_reports_no_scalar_below_its_live_segment`).
- **K1 and the retry path.** A batch that overlaps held positions is compared there (K3) and
  only its suffix above `accepted` is admitted by K1; a batch wholly held is acknowledged
  without storing.

## Other r4 properties

| ID | Property | Status | Evidence |
| --- | --- | --- | --- |
| P1 | r4 proof-walk model: a verified proof implies the record is in history | **Unverified** | `p1_proof_walk_sound` (below) |
| T1, T2 | One writer at a time; fresh reads are linearizable (SPEC r4 §7) | **Unverified**: T1(a), T1(b), T1(c), T2(i), T2(iii) | The theorems below; the TLA+ findings in SPEC r4 §7.2 |

## Lean abstract §0 model

`verification/lean/Logkeeper/Ideal` models one database under IDEAL §0 and SPEC r4 §2 to §4:
keepers with per-segment `accepted`, `fenced`, `commit_seen` and a chain (the writer's chain
cut at `accepted`), with the part admitted by `append` kept apart from what `repair` adds;
segments with a writer key and a member list of any length `n`, quorum
`> n/2`; a head register `Hot`/`Cold`/`End` (with or without a successor) whose CAS is one atomic step and bumps the
version; `seal` = fence certificate on a quorum, `E` = its max `accepted`, the next value
prepared at `E` (a genesis with `base = E + 1` and the chain at `E`, or a root with
`through = E`), `(base .. E]` re-replicated on a quorum, then the CAS; `repair` (K5) of fenced
members from records another member holds; declared loss with `LossEvidence`; keeper
restarts with their durable state (K7: `commit_seen` may drop) and empty restarts; appends admitted by K1/K2 and the writer rule; the fresh-read
rule; `Checkpoint { through, chain, root, evidence: Committed | Sealed }`; drop only with a
verified checkpoint with `through ≥ E(S)`. `lake build` checks it and
`verification/lean/audit_axioms.py` (CI, `proofs (lean)`) rejects `sorry`, `admit`, declared
axioms and dependencies beyond `propext`, `Classical.choice` and `Quot.sound`.

| ID | Theorem (`Logkeeper.Ideal.*`) | Statement | Status |
| --- | --- | --- | --- |
| Q | `quorum_intersect` | Two quorums of one member list share a member (general `n`, quorum `> n/2`) | **Unverified** |
| T1(a) | `t1a_acked_le_end`, `t1a_acked_in_history` | An acknowledged append on a segment later replaced by a seal is `≤` the `E` that seal recorded; it is the history's record at its position | **Unverified** |
| T1(b) | `t1b_acked_positions_unique` | Acknowledged appends of different segments of one database never share a position | **Unverified** |
| T1(c) | `t1c_committed_le_end` | Every record committed on a sealed segment `S` (held by a quorum, including after the CAS) is `≤ E(S)` | **Unverified** |
| T2(i) | `t2i_fresh_read_covers_acks` | A fresh read answers at a cut `≥` every append acknowledged before it was invoked, under the one reader rule (a response received after invocation, from an all-unfenced quorum, with `commit ≥ target`), with stale cached `Hot` heads allowed and `Cold` read by a strong GET | **Unverified** |
| T2(iii) | `t2iii_fresh_reads_monotone` | A fresh read invoked after another returned answers at a cut at least as large | **Unverified** |
| Drop | `drop_safe`, `drop_requires_cover` | Dropping `S` happens only with a verified checkpoint whose `through ≥ E(S)`, and then every record committed on `S` is at or below `through` and equals the checkpoint root's record | **Unverified** |
| P1 | `p1_proof_walk_sound` | A record verified by chain extension from its position `p` to a verified checkpoint's `through` is the history's record at `p`, and `p` is sealed history or committed on the current segment | **Unverified** |
| Repair | `t1c_no_count_after_fence`, `keeper_holds_writer_prefix` | Once fenced, nothing a keeper receives (a `repair` included) changes what counts toward a commit; every keeper holds a prefix of the writer's log. T1 and T2 above hold with `repair` and re-replication in the model | **Unverified** |
| Loss | `loss_freezes_appends`, `loss_no_commit_after` | Under `LossEvidence` (every member gone for good or fenced), nothing new commits on a lost segment after the declaration | **Unverified** |
| Loss RPO | `loss_rpo` | After a declared-loss end the history ends at the durable checkpoint's `through`, equals its root and the lost segment's log up to it, and every acknowledged record of every other segment is at or below it: only the lost segment's records above `through` are lost | **Unverified** |
| Restart | `empty_restart_silent` | A keeper that restarted empty for `S` never again accepts, is repaired, fences or answers for `S`. T1 and T2 above hold with durable and empty restarts in the model | **Unverified** |
| Fork | `fork_child_agrees_parent` | A child root admitted under `Fork{parent: Checkpoint, cap}`, with the parent checkpoint verified, holds exactly the parent's history up to `cap` | **Unverified** |
| Re-root, restore | `reroot_extends`, `reroot_extends_history` | A root admitted under `Reroot{prev, leaves}` equals `prev`'s root up to `prev.through` (the history, when `prev` is verified) and holds exactly the folded leaves above it; a cold restore is one `Restored` leaf | **Unverified** |
| Adopt | `adopt_continuity` | Adopting the end of a pool move (after the adopter's check of the root's chain at `E` against the certificate's) is a CAS to `Cold{E, root}` with version `+1`; the history is unchanged and the root is the history up to `E` | **Unverified** |

`Logkeeper.Ideal.Example.run` is a concrete reachable run (wake, write, commit on 2 of 3,
acknowledge, fence, seal) showing the hypotheses are satisfiable.

**What the model covers and does not.**
- It is an abstract transition system, **not linked to the shipped Rust code**: nothing
  checks that `Segments::step`, `Log` or the reader implement these steps. The Verus `log_rules`
  laws (K1 to K7, Q, W1, W2, checkpoint, drop, roll) are the bridge on the code side: they are
  verified over the shipped rule functions, but the model's steps are not linked to them.
- Fork, re-root and cold restore are stated over their root bases (`Logkeeper.Ideal.Roots`),
  not as steps of a second database: a child database or a restored `Cold` head is not run
  forward in the model.
- Not modelled: trim, keys and encryption (§0.1), liveness and timers. Fence replies and batch
  seals are facts only their signer's step creates, so signatures are unforgeable by
  construction.
- **Declared loss** is a step (`Step.declareLoss`, operator only). T1(a) is stated for sealed
  segments and `t1a_acked_in_history` excludes a lost segment: that is the exception SPEC r4
  §7.2 names, and `loss_rpo` states exactly what is lost. A `Committed` checkpoint on a lost
  segment counts only up to the durable point, and a `Sealed` checkpoint only with the
  certificate the winning CAS recorded (reachability from the head).
- **Restarts.** A durable restart keeps records and `fenced` and may lower `commit_seen` (K7;
  the lower bound over replayed seals is liveness only). An empty restart answers `NotFound`
  for the segment forever. A segment's genesis happens once: an emptied keeper is not re-seeded
  with a segment it lost (a premise below).
- The reader's quorum responses are snapshots taken after invocation (the reader sends its
  queries after it is invoked); the two answer steps together are `commit ≥ target` for
  `commit = max(min accepted, max commit_seen)`.

## Models not yet restated for r4

The TLC studies (`119-stream-journal`, `117-shared-wal`, `118-holds-vs-grace`,
`29-read-index`) model the writer-driven rev-3 journal and are not linked to r4 code. The
rev-3 Lean models (`Kernel`, `Legacy` with `DurableAcceptor`, `PrefixAgreement`,
`JournalRefinement` and `Stream*`, `Contract`, `Takeover`, `Streams`, `StreamWAL`,
`StreamTrace`, `Liveness`, `Time`) and their drivers (`run_stream_traces.py`,
`run_stream_io_controls.py`, `run_contract_histories.py`, `run_decide_replay.py`,
`run_w7_lean_controls.py`) were deleted on 2026-12-04 and replaced by the §0 model above;
they remain in the git history.

## Premises stated, not proved

Premises of the Lean §0 model (each an explicit hypothesis or a modelling choice, never an
`axiom`):
- **H-inj** (`ChainInjective H`): the chain step `H(prev, record)` is injective in both
  arguments, the symbolic stand-in for SHA-256 collision resistance. A hypothesis of every
  theorem; P1 and drop safety use it directly, T1 and T2 through the invariant (the keepers'
  predecessor check compares chain digests).
- **A-obj-cas**: the head CAS and the strongly consistent GET are atomic steps.
- **Unforgeable signatures**: a fence reply or batch seal exists only if its signer's step
  produced it.
- **LossEvidence**: a member declared lost is gone for good (an empty restart is never undone
  in the model; a partition is not a loss). Without it, `Loss_NoEvidence` in the TLA+ model
  shows a commit after the declaration.
- **Genesis once**: a segment's genesis is created once (`gen S = none`); a keeper that
  restarted empty is never re-seeded with that segment.

Premises of the shipped system:

Cryptographic hash and signature security (SHA-256 collision resistance; Ed25519 for batch
seals and fence certificates); filesystem and directory sync semantics; a strongly consistent
conditional put on the head register (`A-obj-cas`); fewer than a quorum of a segment's members
lost outside a declared loss; Tokio fairness; one well-formed TLS identity per keeper and
client.

## Lean module bindings

All rows are **unverified** at the current source revision. The Lean modules
model these decisions and name their assumptions. They do not execute the
Rust implementations.

| Module | Law and source binding | Status |
| --- | --- | --- |
| `Logkeeper` | Package import root in `verification/lean/Logkeeper.lean` | Unverified |
| `Logkeeper.ColdImage` | Cold head payload and admission in `contract/src/head.rs` and `src/seal_plan.rs` | Unverified |
| `Logkeeper.Feed.ApplyFence` | Source removal fences numbering in `server/src/membership.rs` and `keeper/src/store/source_routes.rs` | Unverified |
| `Logkeeper.Feed.BirthKey` | Stable feed key from birth through a successor in `contract/src/feed_key.rs` and `src/log/genesis.rs` | Unverified |
| `Logkeeper.Feed.CheckpointRetention` | Retained checkpoint ancestry in `keeper/src/advances/owner/checkpoints.rs` | Unverified |
| `Logkeeper.Feed.CheckpointSend` | Replicate a durable checkpoint chain in `server/src/advance_forwarder.rs` and `keeper/src/store/owner/incoming.rs` | Unverified |
| `Logkeeper.Feed.Continuity` | Advance binds a continuation in `contract/src/advances.rs` and `keeper/src/advances/owner.rs` | Unverified |
| `Logkeeper.Feed.FirstLimit` | Page bound across feed-key intervals in `keeper/src/advances/index.rs` | Unverified |
| `Logkeeper.Feed.IdleWatermark` | Source certifies an idle cut in `server/src/forwarding.rs` | Unverified |
| `Logkeeper.Feed.Outbox` | Replayable durable outbox in `keeper/src/advances/outbox.rs` and `keeper/src/store/commit.rs` | Unverified |
| `Logkeeper.Feed.OwnerCertification` | Certified source frontier in `keeper/src/advances/owner/watermarks.rs` | Unverified |
| `Logkeeper.Feed.OwnerCompact` | Owner journal compaction in `keeper/src/store/owner.rs` and `keeper/src/advances/owner/snapshot.rs` | Unverified |
| `Logkeeper.Feed.OwnerFloors` | Owner floors survive reclamation in `keeper/src/advances/owner/retention.rs` | Unverified |
| `Logkeeper.Feed.OwnerIndex` | Per-source owner index and replayability in `keeper/src/advances/owner.rs` | Unverified |
| `Logkeeper.Feed.OwnerMaintenance` | Checkpoint, retention and closure maintenance in `keeper/src/store/owner/incoming.rs` | Unverified |
| `Logkeeper.Feed.OwnerPoll` | Owner read combination in `src/owner_feed.rs` | Unverified |
| `Logkeeper.Feed.OwnerRanking` | Owner ranking and view membership in `contract/src/advances.rs` and `keeper/src/store/owner/views.rs` | Unverified |
| `Logkeeper.Feed.OwnerRead` | Read result and owner cursor admission in `keeper/src/store/owner/incoming.rs` and `src/log/advances.rs` | Unverified |
| `Logkeeper.Feed.OwnerReadiness` | Owner readiness and retained checkpoint bases in `keeper/src/store/owner/incoming.rs` | Unverified |
| `Logkeeper.Feed.OwnerReceive` | Owner mutation admission before WAL acknowledgment in `keeper/src/store/owner/incoming.rs` | Unverified |
| `Logkeeper.Feed.OwnerReplay` | Source-vector replay in `keeper/src/advances/owner/replay.rs` | Unverified |
| `Logkeeper.Feed.OwnerWal` | Owner WAL durability and replay in `keeper/src/store/owner.rs` | Unverified |
| `Logkeeper.Feed.PredecessorRetention` | Retain closed predecessors in `keeper/src/store/owner/views.rs` | Unverified |
| `Logkeeper.Feed.RangeBoundary` | Range transition markers in `keeper/src/store/source_routes.rs` and `keeper/src/store/source_wal.rs` | Unverified |
| `Logkeeper.Feed.RangeIndex` | Ordered range scan and page boundaries in `keeper/src/advances/index.rs` | Unverified |
| `Logkeeper.Feed.Reclamation` | Watermark before reclamation in `keeper/src/advances.rs` and `keeper/src/store/change.rs` | Unverified |
| `Logkeeper.Feed.ReopenFence` | Replayed source lease requires current membership in `keeper/src/store/source_lease.rs` | Unverified |
| `Logkeeper.Feed.ReplayCover` | WAL coverage through checkpoint in `keeper/src/store/advance_checkpoint.rs` and `keeper/src/store/wal.rs` | Unverified |
| `Logkeeper.Feed.Restart` | Reconstruct source feeds from retained evidence in `keeper/src/store/checkpoint.rs` and `keeper/src/store/wal.rs` | Unverified |
| `Logkeeper.Feed.Retention` | Advance retention and replay floors in `keeper/src/advances/shard.rs` and `keeper/src/advances/owner/retention.rs` | Unverified |
| `Logkeeper.Feed.SampledCut` | Sampled source cut through the durable prefix in `keeper/src/store/commit.rs` | Unverified |
| `Logkeeper.Feed.SourceDrain` | Drain through a closed source cut in `keeper/src/store/commit.rs` and `server/src/membership.rs` | Unverified |
| `Logkeeper.Feed.SourceLease` | Source lease admission and local expiry in `proto/src/directory/view_lease.rs` and `keeper/src/store/source_lease.rs`. `server/src/forwarding.rs` resolves the shared advertisement against the signed lease's endpoint digest. | Unverified |
| `Logkeeper.Feed.SourceSend` | Source batch and watermark order in `server/src/advance_forwarder.rs` | Unverified |
| `Logkeeper.Feed.SourceTime` | Sampled time and sequence order in `keeper/src/store/source_wal.rs` and `keeper/src/store/commit.rs` | Unverified |
| `Logkeeper.Feed.SourceWal` | Numbering, prefix retention, and WAL publication in `keeper/src/store/source_wal.rs` | Unverified |
| `Logkeeper.Feed.ViewCasRecovery` | Recover ambiguous directory CAS in `proto/src/directory/view_chain.rs` | Unverified |
| `Logkeeper.Feed.ViewChain` | Verify signed, adjacent directory epochs in `proto/src/directory/view_chain.rs` and `proto/src/directory/view/codec.rs` | Unverified |
| `Logkeeper.Feed.ViewDispatch` | Route work according to the installed view in `server/src/forwarding.rs` | Unverified |
| `Logkeeper.Feed.ViewGrace` | Previous view grace and current ownership in `keeper/src/store/owner/views.rs` | Unverified |
| `Logkeeper.Feed.ViewPropose` | Conditional proposal from a shared predecessor in `proto/src/directory/view_chain.rs` and `server/src/membership.rs` | Unverified |
| `Logkeeper.Feed.ViewRouting` | Current and retained range routing in `keeper/src/store/owner/views.rs` and `src/log/advances.rs` | Unverified |
| `Logkeeper.FenceEviction` | Tombstone retirement preserves the genesis floor in `keeper/src/core/genesis.rs` and `keeper/src/store/commit.rs` | Unverified |
| `Logkeeper.HeadAnnex` | Annex CAS and successor preservation in `contract/src/head.rs` and `src/log/heads/seal.rs` | Unverified |
| `Logkeeper.Ideal` | Core model import root in `verification/lean/Logkeeper/Ideal.lean` | Unverified |
| `Logkeeper.Ideal.Chain` | Chain agreement under the injectivity premise in `contract/src/segment.rs` | Unverified |
| `Logkeeper.Ideal.Example` | Reachable create, append and commit run over `Logkeeper.Ideal.System` | Unverified |
| `Logkeeper.Ideal.Invariant` | Preservation of writer and prefix invariants over `Logkeeper.Ideal.System` | Unverified |
| `Logkeeper.Ideal.Keys` | Creation, orphan collection and erasure in `src/log/genesis.rs` and `src/log/maintenance.rs` | Unverified |
| `Logkeeper.Ideal.Quorum` | Strict majority intersection for the admission rules in `law/src/acceptance.rs` | Unverified |
| `Logkeeper.Ideal.Roots` | Root basis checks in `contract/src/basis.rs` and `contract/src/verify.rs` | Unverified |
| `Logkeeper.Ideal.System` | Abstract append, fence, seal, repair and read steps in `keeper/src/core/mod.rs` and `src/log` | Unverified |
| `Logkeeper.Ideal.Term` | Absorbing terminal head in `src/seal_plan.rs` and `law/src/segment.rs` | Unverified |
| `Logkeeper.Ideal.Theorems` | Writer safety, fresh reads and erasure over `Logkeeper.Ideal.Invariant` | Unverified |
| `Logkeeper.Keeper.Checkpoint` | Checkpoint directory sync and covered WAL deletion in `keeper/src/store/checkpoint.rs` | Unverified |
| `Logkeeper.Keeper.DoubleBuffer` | Decide while syncing in `keeper/src/store/commit.rs` | Unverified |
| `Logkeeper.Keeper.FencingFormat` | Fenced state has a distinct representation in `proto/src/segment.rs` | Unverified |
| `Logkeeper.Keeper.GroupCommit` | Durable acknowledgments through group commit in `keeper/src/store/commit.rs` | Unverified |
| `Logkeeper.Keeper.NodePools` | Bounded connection pools and expiry in `net/src/transport/pool.rs` | Unverified |
| `Logkeeper.Keeper.Publication` | WAL and feed publication share a durable boundary in `keeper/src/store/change.rs` | Unverified |
| `Logkeeper.Keeper.ReplayPublication` | Replay before store publication in `keeper/src/store/wal.rs` | Unverified |
| `Logkeeper.Keeper.Retention` | Commit cut before WAL unlink in `keeper/src/store/checkpoint.rs` and `keeper/src/store/wal.rs` | Unverified |
| `Logkeeper.Keeper.WireBytes` | Byte budget across body admission and response in `net/src/transport/budget.rs` | Unverified |
| `Logkeeper.Keeper.WireStreams` | Stream decision and connection expiry in `net/src/transport/serve.rs` | Unverified |
| `Logkeeper.KeeperDirectory` | Demand-driven hint resolution in `src/node.rs` and `src/hints.rs`, configured discovery in `net/src/transport/discovery.rs`, and the authenticated IPv6 endpoint set in `proto/src/directory/view_lease.rs` and `server/src/forwarding.rs` | Unverified |
| `Logkeeper.LocalSegments` | Local writer, lease, and orphan state in `src/log/local.rs` | Unverified |
| `Logkeeper.Plain.CoveredWal` | Plain seal binding across covered WAL replay in `keeper/src/store/change.rs` | Unverified |
| `Logkeeper.Plain.Path` | Positional proof in `contract/src/plain.rs` | Unverified |
| `Logkeeper.Plain.Payload` | Per-position payload binding in `contract/src/keys.rs` | Unverified |
| `Logkeeper.Plain.Reader` | Keyless evidence and reader checks in `src/log/reads.rs` | Unverified |
| `Logkeeper.Plain.Writer` | Append signs the plaintext commitment in `src/writer/pipeline.rs` | Unverified |
| `Logkeeper.SealPlan` | Seal table projection and effects in `src/seal_plan.rs` | Unverified |
| `Logkeeper.Split` | Split settlement is terminal at the certified cut in `src/seal_plan.rs` | Unverified |
| `Logkeeper.Split.Anchor` | Resolve observed split ancestry in `src/log/reads.rs` | Unverified |
| `Logkeeper.Split.Metadata` | Split metadata governs successor identity in `contract/src/head.rs` | Unverified |
| `Logkeeper.Split.Source` | Source closes after successor establishment in `server/src/forwarding.rs` | Unverified |
| `Logkeeper.Streams.Ideal` | Abstract stream progress for existing segment and owner-feed guarantees | Unverified |
| `Logkeeper.UnbornFence` | Permanent unborn retirement at the head register in `src/log/heads.rs` and `src/register.rs` | Unverified |
| `Logkeeper.WriterLifecycle` | Single local writer and ordered pipeline settlement in `src/writer.rs` and `src/writer/pipeline.rs` | Unverified |
| `Logkeeper.ZoneDomain` | Zone names and scope admission in `contract/src/identity.rs` and `proto/src/hint.rs` | Unverified |

The package gate is `verification/lean/audit_axioms.py`. It audits the
allowed axioms and the Ideal import boundary for these modules.
