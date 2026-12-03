# Formal verification inventory

2026-12-03, revision 4. This inventory lists what is machine-checked for the r4 log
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
| P1 | r4 proof-walk model: a verified proof implies the record is in history | **Not started**, unverified | None yet. It replaces the deleted rev-3 Lean `Attest` model (`Attest/Exec.lean`, `attest_exec`) |
| F1 | Keeper wire frames reject torn or corrupt input | Shipped-verified | `stream_frame` |
| T1, T2 | One writer at a time; fresh reads are linearizable (SPEC r4 §7) | Not restated | The TLA+ findings in SPEC r4 §7.2; the Lean and TLC models below are rev-3 |

## Models not yet restated for r4

The Lean package (`verification/lean`: `Kernel`, `DurableAcceptor`, `PrefixAgreement`,
`JournalRefinement`, `Stream*`), the TLC studies (`119-stream-journal`, `117-shared-wal`,
`118-holds-vs-grace`, `29-read-index`) and the trace replay model the writer-driven rev-3
journal. None is linked to r4 code; restating them for the segment chain is open
(`verification/README.md`).

## Premises stated, not proved

Cryptographic hash and signature security (SHA-256 collision resistance; Ed25519 for batch
seals and fence certificates); filesystem and directory sync semantics; a strongly consistent
conditional put on the head register (`A-obj-cas`); fewer than a quorum of a segment's members
lost outside a declared loss; Tokio fairness; one well-formed TLS identity per keeper and
client.
