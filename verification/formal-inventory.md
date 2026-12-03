# Formal verification inventory

2026-12-04, revision 4. This inventory lists what is machine-checked for the r4 log
(`docs/endgame/SPEC-r4-authority.md` §2 and §7, `docs/endgame/CONTRACT.md` rev 4), what is
written but not yet checked, and what remains. The rev-3 rows (J1 to J6, C1 to C6, R1, R2) and
the Verus areas they cited (`stream_keeper`, `stream_writer`, `stream_proposer`,
`stream_chain`, `stream_wal`) and their Lean link equivalences were deleted with the rev-3
code in phase 2; they remain in the git history.

## Status vocabulary

| Status | Meaning |
| --- | --- |
| **Shipped-verified** | Verus proves the shipped Rust function against laws, and each control that mutates the shipped source fails at its declared law. |
| **Unverified** | The Verus spec and law are written over the shipped function but have never been run. Rust tests check the law today. |
| **Pending** | The spec is written; the shipped code it governs has not landed, so the function is a stub (`external_body`) and nothing calls it. |
| **Not started** | Named, with no spec or model yet. |
| **Tested** | Checked by Rust unit, property or integration tests only. |
| **Proved (Lean, abstract model)** | A Lean theorem over the abstract §0 model in `verification/lean/Logkeeper/Ideal`, with no `sorry` and no declared axiom. It is not linked to the shipped code. |
| **Premise** | Stated assumption, not proved. |

## Verus areas

| Area | Status | Production code |
| --- | --- | --- |
| [`stream_frame`](verus/stream_frame/README.md) | Shipped-verified | `src/stream/kwire/layout.rs`: frame fields, length and checksum |
| [`log_rules`](verus/log_rules/README.md) | **Unverified** | `src/stream/log/rules.rs`: the r4 keeper step's and writer's rules |

## r4 segment keeper laws (`log_rules`)

Each law is a pure function in `src/stream/log/rules.rs` that the keeper's step function
(`Segments::step`, `src/stream/log/keeper.rs`) or the writer (`Log`, `src/stream/log/mod.rs`)
decides through, a Verus spec on it, a law in `verification/verus/log_rules/laws.rs`, and Rust
tests. `law_tests` is `src/stream/log/law_tests.rs`: 300 random runs of the shipped step
function (appends that skip this keeper, conflicting retries, fences, genuine and forged
repairs, trims, beacons, drops and expiry), checking K2 to K7 after every step and replay at
the end.

| ID | Law | Rules | Status | Rust tests |
| --- | --- | --- | --- | --- |
| K1 | An append is admitted iff the caller holds the writer key, ¬`fenced`, `at = accepted + 1`, the records chain onto the keeper's last, and the batch seal verifies | `admits_append`, `held_prefix` | **Unverified** | `rules::tests::k1_*`, `keeper::tests::appends_come_only_from_the_writer_and_stop_at_the_fence`, `law_tests` |
| K2 | `fenced` is monotone; once fenced, no append is admitted and only repair changes `accepted` | `fenced_after`, `may_store`, `fence_wait` | **Unverified** | `rules::tests::k2_*`, `law_tests` |
| K3 | A held position never changes bytes or masking bit | `held_prefix` (stores land above `accepted`); the byte comparison is Rust only | **Unverified** (Verus half), Tested | `law_tests` |
| K4 | `last_masking` is the highest masking position ≤ `accepted`, or `masking_base`; monotone, including across trim and drop | `masking_step` | **Unverified** | `rules::tests::k4_*`, `law_tests` |
| K5 | Repair is accepted only as a chain-consistent continuation covered by a valid writer seal, never diverging from the keeper's prefix | `seal_covers`, `repair_keeps` | **Unverified** | `rules::tests::k5_*`, `keeper::tests::repair_*`, `law_tests` |
| K6 | Trim removes only at or below the floor given; expiry applies only to an empty, never-appended segment; tombstones are permanent | `trim_floor`, `expires`; tombstones Rust only | **Unverified** (trim, expiry), Tested (tombstones) | `rules::tests::k6_*`, `keeper::tests::expiry_*`, `keeper::tests::a_dropped_segment_leaves_a_tombstone`, `law_tests` |
| K7 | Within a keeper incarnation, `commit_seen` never decreases (a drop keeps it); after a restart it restarts at ≥ the max commit over replayed seals. Beacon commits are not persisted | `commit_after` | **Unverified** | `rules::tests::k7_*`, `law_tests`, `tests::a_keeper_restart_lowers_beacon_commit_and_readers_wait` |
| K8 | A keeper calls `forget_epoch(day)` only when some hint exists, every keeper whose hint is born by `day` has published its coverage manifest of `day` or is retired through it, and every `(S, p)` entry of the non-retired manifests is covered by some keeper's verified floor ≥ `p`, or by a floor proving `S` sealed (successor, node, parker; T1(c): nothing above a sealed end was committed) | `keeper_accounted`, `entry_covered`, `forget_admitted` (folded by `hints::forget_admitted`) | **Unverified** | `rules::tests::k8_*`, the forget tests of `hints` and `store` |
| Q | The query combination is a pure function of the quorum (SPEC r4 §2.5): `fenced` = any; `target` = max `accepted`; `commit` = max(min `accepted`, max `commit_seen`); `last_masking` = max over records ≤ `target` | `summary_of`, `summary_join`, `answer` (used by `combine`) | **Unverified** | `rules::tests::q_combination_is_the_spec_table` |
| W1 | The writer appends nothing before it observed its own head CAS succeed | `installs`, `writer_may_append` | **Unverified** | `rules::tests::w_*`, `tests::no_append_before_the_writers_own_cas` |
| W2 | The writer self-seals on `Fenced`, `NotFound` or `Expired` | `break_on`, `needs_reseal` | **Unverified** | `rules::tests::w_*`, `tests::partial_fence_liveness_writer_self_seals_and_readers_answer`, `tests::an_expired_empty_segment_makes_the_writer_self_seal` |

Notes on the statements as shipped:

- **Q, `commit`.** The shipped combination caps `commit` at `target`
  (`min(max(min accepted, max commit_seen), target)`); SPEC r4 §2.5 states it uncapped. The
  cap only lowers a value above `target`, which a fresh read would not use (it answers once
  `commit ≥ target`), so T2 is unaffected. The law states the shipped form.
- **K4 and K7 across a drop.** A tombstone keeps the live segment's `accepted`,
  `commit_seen` and `last_masking` (and reports `floor = accepted`), so no scalar a keeper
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
`> n/2`; a head register `Hot`/`Cold`/`End`/`End{successor}` whose CAS is one atomic step and bumps the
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
| Loss RPO | `loss_rpo` | After `End{lost}` the history ends at the durable checkpoint's `through`, equals its root and the lost segment's log up to it, and every acknowledged record of every other segment is at or below it: only the lost segment's records above `through` are lost | **Proved (Lean, abstract model)** |
| Restart | `empty_restart_silent` | A keeper that restarted empty for `S` never again accepts, is repaired, fences or answers for `S`. T1 and T2 above hold with durable and empty restarts in the model | **Proved (Lean, abstract model)** |
| Fork | `fork_child_agrees_parent` | A child root admitted under `Fork{parent: Checkpoint, cap}`, with the parent checkpoint verified, holds exactly the parent's history up to `cap` | **Proved (Lean, abstract model)** |
| Re-root, restore | `reroot_extends`, `reroot_extends_history` | A root admitted under `Reroot{prev, leaves}` equals `prev`'s root up to `prev.through` (the history, when `prev` is verified) and holds exactly the folded leaves above it; a cold restore is one `Restored` leaf | **Proved (Lean, abstract model)** |
| Adopt | `adopt_continuity` | Adopting a pool move's `End{successor: root}` (after the adopter's check of the root's chain at `E` against the certificate's) is a CAS to `Cold{E, root}` with version `+1`; the history is unchanged and the root is the history up to `E` | **Proved (Lean, abstract model)** |

`Logkeeper.Ideal.Example.run` is a concrete reachable run (wake, write, commit on 2 of 3,
acknowledge, fence, seal) showing the hypotheses are satisfiable.

**What the model covers and does not.**
- It is an abstract transition system, **not linked to the shipped Rust code**: nothing
  checks that `Segments::step`, `Log` or the reader implement these steps. The Verus `log_rules`
  laws (K1 to K7, Q, W1, W2) are the bridge on the code side and are unverified.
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
