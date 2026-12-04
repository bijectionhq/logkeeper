# Formal verification inventory

2026-12-04, revision 5. This inventory lists what is machine-checked for the IDEAL §0 log
(`docs/endgame/SPEC.md` rev 4 with §0, `docs/endgame/CONTRACT.md`), what is written but not
yet checked, and what remains. The rev-3 rows (J1 to J6, C1 to C6, R1, R2) and
the Verus areas they cited (`stream_keeper`, `stream_writer`, `stream_proposer`,
`stream_chain`, `stream_wal`) and their Lean link equivalences were deleted with the rev-3
code in phase 2; they remain in the git history.

## Status vocabulary

| Status | Meaning |
| --- | --- |
| **Shipped-verified** | Verus proves the shipped Rust function against laws, and each control that mutates the shipped source fails at its declared law. |
| **Pending** | The spec is written; the shipped code it governs has not landed, so the function is a stub (`external_body`) and nothing calls it. |
| **Not started** | Named, with no spec or model yet. |
| **Tested** | Checked by Rust unit, property or integration tests only. |
| **Proved (Lean, abstract model)** | A Lean theorem over the abstract §0 model in `verification/lean/Logkeeper/Ideal`, with no `sorry` and no declared axiom. It is not linked to the shipped code. |
| **Premise** | Stated assumption, not proved. |

## Verus areas

| Area | Status | Production code |
| --- | --- | --- |
| [`stream_frame`](verus/stream_frame/README.md) | Shipped-verified | `proto/src/kwire/layout.rs` (`logkeeper-proto`): frame fields, length and checksum |
| [`log_rules`](verus/log_rules/README.md) | Shipped-verified (92 functions, 50 controls) | `law/src/segment.rs` (the keeper step's and writer's rules, the trim gate, the `K_S` genesis ordering, the witness time) and `law/src/acceptance.rs` (checkpoint, fence certificate, drop, roll, masking binding, witness inliers) |

## IDEAL §0 segment keeper, writer and contract laws (`log_rules`)

Each law is a pure function that the shipped code decides through: in `law/src/segment.rs`
for the keeper's step function (`Segments::step`, `keeper/src/core/mod.rs`) and the client's writer host
(`Log::writer_append`, `src/log/writer_host.rs`), in `law/src/acceptance.rs` for `Checkpoint::verify_evidence`,
`FenceCertificate::admits_for`, `drop_admitted`, `roll_due` and the masking binding
(`sealed_masking`, `Record::masking_matches_sealed`). Each carries a Verus spec, a law in
`verification/verus/log_rules/laws.rs`, controls in `area.json` that mutate it and must fail at
its postcondition, and Rust tests. `law_tests` is `keeper/src/core/law_tests.rs`: 300 random runs
of the shipped step function (appends that skip this keeper, conflicting retries, fences,
genuine and forged repairs, trims, beacons, drops and expiry), checking K2 to K7 after every
step and replay at the end.

**Run (2026-12-04).** Verus `0.2026.11.22.1ce6a59`, Z3 `4.16.0`, Rust `1.100.0`:
`python3 verification/verus/run.py log_rules` verifies 92 functions with 0 errors (Verus's count; the
39 shipped rule functions, 25 in `law/src/segment.rs` and 14 in `law/src/acceptance.rs`,
and the law, spec and proof declarations are among them), and each of the 50 controls produces
exactly its declared failure in the mutated function with 91 functions verified: a
postcondition, or, for the looping `fence_end`, `digest_eq`, `witness_median` and
`witness_inliers`, the loop invariant or
assertion that carries it. `stream_frame` verifies 5 functions and both of its controls. No function under proof
uses `assume`, `admit` or `external_body`.

| ID | Law | Rules | Status | Controls | Rust tests |
| --- | --- | --- | --- | --- | --- |
| K1 | An append is admitted iff the caller holds the writer key, ¬`fenced`, `at = accepted + 1`, the records chain onto the keeper's last, and the batch seal verifies | `admits_append`, `held_prefix` | **Shipped-verified** (Verus) | `append-after-fence` | `logkeeper_law::segment::tests::k1_*`, `keeper::tests::appends_come_only_from_the_writer_and_stop_at_the_fence`, `law_tests` |
| K1/K2 scope | The writer key authorizes only under a certificate whose cell and pool are the genesis's (never a reserved pool); otherwise `NotInScope` (ba6b00b6, IDEAL L7) | `in_scope`, `writer_authorized` | **Shipped-verified** (Verus) | `writer-key-out-of-scope`, `reserved-pool-in-scope` | `logkeeper_law::segment::tests::the_writer_key_authorizes_only_in_scope`, the keeper scope tests |
| K2 | `fenced` is monotone; once fenced, no append is admitted and only repair changes `accepted`; a non-writer fences only after `q` of writer silence | `fenced_after`, `may_store`, `fence_wait` | **Shipped-verified** (Verus) | `fence-unset`, `outsider-fences-without-waiting` | `logkeeper_law::segment::tests::k2_*`, `law_tests` |
| K3 | A held position never changes bytes or masking bit | `held_prefix` (stores land above `accepted`); the byte comparison is Rust only (see the note below) | **Shipped-verified** (Verus) (stores above `accepted`), Tested (bytes) | `store-lands-on-a-held-position` | `law_tests` |
| K4 | `last_masking` is the highest masking position ≤ `accepted`, or `masking_base`; monotone, including across trim and drop | `masking_step` | **Shipped-verified** (Verus) (step rule), Tested (across drop) | `masking-lowered` | `logkeeper_law::segment::tests::k4_*`, `law_tests` |
| K4 binding | A record's masking bit is accepted (keeper `Append`/`Repair`, reader open, proof) only if `masking == sealed[0]`; an empty record or a leading byte other than 0 or 1 binds no bit | `masking_of`, `masking_bound` (contract) | **Shipped-verified** (Verus) | `masking-bit-unbound`, `masking-from-any-byte` | `logkeeper_law::acceptance::tests::drop_roll_and_masking_rules`, `segment_keys` tests, `keeper::tests` (flipped bit refused `Malformed`) |
| K5 | Repair is accepted only as a chain-consistent continuation covered by a valid writer seal, never diverging from the keeper's prefix | `seal_covers`, `repair_keeps` | **Shipped-verified** (Verus) | `repair-unfenced`, `cover-without-a-seal` | `logkeeper_law::segment::tests::k5_*`, `keeper::tests::repair_*`, `law_tests` |
| K6 | Trim is gated on a covering checkpoint of the segment's database that verified (`Log::trim`, through `trim_through`), and the keeper reclaims only positions ≤ its `through` and ≤ `accepted`: the retained base becomes `min(through, accepted) + 1` and never decreases; expiry applies only to an empty, never-appended segment; tombstones are permanent | `trim_through`, `trim_base`, `expires`; `Checkpoint::verify` itself (crypto, root fetch) and tombstones Rust only | **Shipped-verified** (Verus) (gate, trim rule, expiry), Tested (tombstones) | `trim-ungated`, `trim-past-coverage`, `trim-gate-passes-max`, `trim-past-through`, `trim-saturates-at-max`, `expire-a-written-segment` | `logkeeper_law::segment::tests::k6_*`, `keeper::tests::expiry_*`, `keeper::tests::a_dropped_segment_leaves_a_tombstone`, `law_tests` |
| K7 | Within a keeper incarnation, `commit_seen` never decreases (a drop keeps it); after a restart it restarts at ≥ the max commit over replayed seals. Beacon commits are not persisted | `commit_after` | **Shipped-verified** (Verus) (step rule), Tested (restart, drop) | `commit-regresses` | `logkeeper_law::segment::tests::k7_*`, `law_tests`, `tests::a_keeper_restart_lowers_beacon_commit_and_readers_wait` |
| T | A keeper's signed witness time never goes backwards: it signs `max(now, last)` with `last` kept in memory and persisted (`<dir>/witness`, synced before the reply), and answers `SegRefusal::Unavailable` iff `now > last + max_step`, `max_step` being `MAX_WITNESS_STEP` (10 min) plus the monotonic time since the incarnation's last signature (unbounded for its first) | `witness_time`; the persistence and the step bound's inputs Rust only | **Shipped-verified** (Verus) (rule), Tested (persistence, restart) | `witness-signs-backwards`, `witness-signs-a-jump` | `logkeeper_law::segment::tests::t_witness_time_is_monotone_and_bounded`, `keeper/src/core/tests/witness.rs::witness_time_never_goes_backwards_and_refuses_a_wild_jump`, `store::tests::the_last_witness_time_survives_a_restart`, `tests::a_witness_needs_a_quorum_of_zones_refuses_other_cells_and_writes_nothing` |
| T inliers | A witness (`Witnessed::of`, `Witnessed::check`, `Log::witness`) drops the answers more than `MAX_WITNESS_STEP` above the lower median of their times before `lo`/`hi`, keeps every signed answer as evidence, and requires the inliers to span `QUORUM` zones and otherwise returns a read refusal (`Refusal::Unreachable`, or `Refusal::NotInScope` if a keeper refused the scope); no kept answer exceeds `median + max_step` and the least time is always kept (`lo` unchanged). A keeper stuck ahead (persisted `last` more than `MAX_WITNESS_STEP` past its wall clock) logs an incident and exports `logkeeper_witness_ahead_seconds` and `logkeeper_witness_stuck` (alert `LogkeeperWitnessStuckAhead`). A stuck majority is the median and is not dropped | `count_at_most`, `witness_median`, `witness_inliers` (contract); the zone quorum, the evidence kept and the exporter Rust only | **Shipped-verified** (Verus) (rule), Tested (witness, check, exporter) | `witness-keeps-a-wild-answer`, `witness-drops-the-least`, `witness-bound-ignores-the-median`, `witness-median-is-the-highest` | `logkeeper_law::acceptance::tests::witness_inliers_keep_the_median_neighbourhood`, `tests::a_witness_drops_one_keeper_stuck_in_the_future`, `tests::a_witness_refuses_when_no_quorum_survives_the_drop`, `server/src/metrics.rs::metrics_tests::the_exporter_shows_a_last_witness_time_ahead_of_the_clock` |
| Q | The query combination is a pure function of the quorum (SPEC §5): `fenced` = any; `target` = max `accepted`; `commit` = max(min `accepted`, max `commit_seen`), capped at `target`; `last_masking` = max, capped at `target` | `summary_of`, `summary_join`, `answer` (used by `combine`) | **Shipped-verified** (Verus) (quorums of two and three) | `query-fenced-needs-all`, `query-commit-uncapped` | `logkeeper_law::segment::tests::q_combination_is_the_spec_table` |
| W1 | The writer appends nothing before it observed its own head CAS succeed, nor once broken or degraded | `installs`, `writer_may_append` | **Shipped-verified** (Verus) | `install-before-cas`, `append-while-broken` | `logkeeper_law::segment::tests::w_*`, `tests::no_append_before_the_writers_own_cas` |
| W3 | `K_S` genesis ordering (50cf34e1): a segment reaches the head CAS only from a `Ready` genesis, which needs `K_S` created; after a lost or ambiguous CAS its `K_S` is recorded as an orphan, never deleted, and an ambiguous CAS does not fence; orphaned keys are deleted only after a won CAS, never one in the installed segment's head chain or above its base | `genesis_step`, `after_cas`, `orphan_deletable` | **Shipped-verified** (Verus) | `genesis-ready-without-key`, `ambiguous-cas-deletes-orphans`, `lost-cas-forgets-the-key`, `ambiguous-cas-fences`, `orphan-in-head-chain-deleted` | `logkeeper_law::segment::tests::w3_*`, the `ambiguous_or_failed_cas` tests |
| W2 | The writer self-seals on `Fenced`, `NotFound` or `Expired` | `break_on`, `needs_reseal` | **Shipped-verified** (Verus) | `not-found-does-not-self-seal`, `broken-without-reseal` | `logkeeper_law::segment::tests::w_*`, `tests::partial_fence_liveness_writer_self_seals_and_readers_answer`, `tests::an_expired_empty_segment_makes_the_writer_self_seal` |
| CP-C | A `Committed` checkpoint is accepted iff `through ≥ genesis.base`, its batch seal verifies, `seal.last == through`, `seal.chain == chain` and `seal.commit ≥ through`; the first failed condition names the refusal (SPEC §3.2) | `committed_verdict` (contract) | **Shipped-verified** (Verus) | `committed-seal-elsewhere`, `committed-uncommitted` | `contract` checkpoint tests, `logkeeper_law::acceptance::tests::committed_accepts_exactly_a_matching_committed_seal` |
| CP-S | A `Sealed` checkpoint (and a predecessor's fence) is admitted only by a quorum certificate whose max accepted `E == through`, with the chain at `E`; a declared loss's certificate admits only the predecessor end, without a quorum | `certificate_admits` (contract) | **Shipped-verified** (Verus) | `sealed-below-e`, `sealed-without-quorum` |
| Fence | `FenceCertificate::check_for`: a certificate is accepted only if its replies are pairwise-distinct members, each signature verified (an input), each at or above the predecessor end (at it only with the base chain); `E` is the max `accepted` over them (or the predecessor end), every reply at `E` carries the same chain, and it is a quorum iff it has ≥ `QUORUM` replies, which with `MEMBERS = 3`, `QUORUM = 2` is more than half the members | `fence_end`, `is_member`, `seen_before`, `digest_eq` (contract) | **Shipped-verified** (Verus) | `fence-accepts-a-non-member`, `fence-counts-a-member-twice`, `fence-unsigned-reply`, `fence-chains-disagree-at-e`, `fence-quorum-of-one`, `fence-end-not-max`, `digest-eq-prefix`, `member-lookup-any` | `logkeeper_law::acceptance::tests::fence_end_is_the_max_over_distinct_signed_members` (contract), the fence and checkpoint tests | `contract` checkpoint tests ("Sealed checkpoint verifies only when max accepted E == through"), `logkeeper_law::acceptance::tests::a_sealed_certificate_needs_a_quorum_at_its_end` |
| Drop | `admit_drop` derives `E(S)` as the end a successor's genesis recorded, else a `Sealed` checkpoint of `S`'s own `through`, else the fenced quorum's `target`; `drop_admitted(coverage, E)` iff `coverage.through ≥ E`, so a drop is admitted only with coverage ≥ that `E` (≥ the recorded end whenever one exists) | `drop_end`, `drop_covers` (contract; walking the head chain to find a recorded end is Rust-tested) | **Shipped-verified** (Verus) (derivation, rule), Tested (chain walk) | `drop-uncovered`, `drop-end-ignores-recorded` | conformance `drop_segment_requires_verified_covering_checkpoint` |
| Roll | `roll_due(age, records, d_seg, max)` iff `age ≥ d_seg` or `records ≥ max` | `roll_due` (contract; `Duration`s compared as whole nanoseconds) | **Shipped-verified** (Verus) | `roll-late` | `keys::tests::roll_due_fires_on_age_or_record_bound` |

- **K3, bytes.** Not verified in Verus. The held records live in `Live` as a
  `VecDeque<Record>` whose payloads are `bytes::Bytes`, coupled with the chain digests, the
  seal map and the retained base, and `Live::extension`/`extend`/`trim` mutate them together.
  Verus has no specification of `Bytes` or of `Record` equality, and a proof over a `Seq`
  model would not be linked to that code. What is verified is the half that decides where a
  store lands (`held_prefix`: new records start at `accepted + 1`); that a store only appends
  and that offered held positions are compared byte for byte is checked by `law_tests`.

SV = Shipped-verified (Verus). K8 (forget, epoch keys, manifests, floors) was deleted with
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
| P1 | r4 proof-walk model: a verified proof implies the record is in history | **Proved (Lean, abstract model)** | `p1_proof_walk_sound` (below) |
| F1 | Keeper wire frames reject torn or corrupt input | Shipped-verified | `stream_frame` |
| T1, T2 | One writer at a time; fresh reads are linearizable (SPEC r4 §7) | **Proved (Lean, abstract model)**: T1(a), T1(b), T1(c), T2(i), T2(iii) | The theorems below; the TLA+ findings in SPEC r4 §7.2 |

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
| Q | `quorum_intersect` | Two quorums of one member list share a member (general `n`, quorum `> n/2`) | **Proved (Lean, abstract model)** |
| T1(a) | `t1a_acked_le_end`, `t1a_acked_in_history` | An acknowledged append on a segment later replaced by a seal is `≤` the `E` that seal recorded; it is the history's record at its position | **Proved (Lean, abstract model)** |
| T1(b) | `t1b_acked_positions_unique` | Acknowledged appends of different segments of one database never share a position | **Proved (Lean, abstract model)** |
| T1(c) | `t1c_committed_le_end` | Every record committed on a sealed segment `S` (held by a quorum, including after the CAS) is `≤ E(S)` | **Proved (Lean, abstract model)** |
| T2(i) | `t2i_fresh_read_covers_acks` | A fresh read answers at a cut `≥` every append acknowledged before it was invoked, under the one reader rule (a response received after invocation, from an all-unfenced quorum, with `commit ≥ target`), with stale cached `Hot` heads allowed and `Cold` read by a strong GET | **Proved (Lean, abstract model)** |
| T2(iii) | `t2iii_fresh_reads_monotone` | A fresh read invoked after another returned answers at a cut at least as large | **Proved (Lean, abstract model)** |
| Drop | `drop_safe`, `drop_requires_cover` | Dropping `S` happens only with a verified checkpoint whose `through ≥ E(S)`, and then every record committed on `S` is at or below `through` and equals the checkpoint root's record | **Proved (Lean, abstract model)** |
| P1 | `p1_proof_walk_sound` | A record verified by chain extension from its position `p` to a verified checkpoint's `through` is the history's record at `p`, and `p` is sealed history or committed on the current segment | **Proved (Lean, abstract model)** |
| Repair | `t1c_no_count_after_fence`, `keeper_holds_writer_prefix` | Once fenced, nothing a keeper receives (a `repair` included) changes what counts toward a commit; every keeper holds a prefix of the writer's log. T1 and T2 above hold with `repair` and re-replication in the model | **Proved (Lean, abstract model)** |
| Loss | `loss_freezes_appends`, `loss_no_commit_after` | Under `LossEvidence` (every member gone for good or fenced), nothing new commits on a lost segment after the declaration | **Proved (Lean, abstract model)** |
| Loss RPO | `loss_rpo` | After a declared-loss end the history ends at the durable checkpoint's `through`, equals its root and the lost segment's log up to it, and every acknowledged record of every other segment is at or below it: only the lost segment's records above `through` are lost | **Proved (Lean, abstract model)** |
| Restart | `empty_restart_silent` | A keeper that restarted empty for `S` never again accepts, is repaired, fences or answers for `S`. T1 and T2 above hold with durable and empty restarts in the model | **Proved (Lean, abstract model)** |
| Fork | `fork_child_agrees_parent` | A child root admitted under `Fork{parent: Checkpoint, cap}`, with the parent checkpoint verified, holds exactly the parent's history up to `cap` | **Proved (Lean, abstract model)** |
| Re-root, restore | `reroot_extends`, `reroot_extends_history` | A root admitted under `Reroot{prev, leaves}` equals `prev`'s root up to `prev.through` (the history, when `prev` is verified) and holds exactly the folded leaves above it; a cold restore is one `Restored` leaf | **Proved (Lean, abstract model)** |
| Adopt | `adopt_continuity` | Adopting the end of a pool move (after the adopter's check of the root's chain at `E` against the certificate's) is a CAS to `Cold{E, root}` with version `+1`; the history is unchanged and the root is the history up to `E` | **Proved (Lean, abstract model)** |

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
