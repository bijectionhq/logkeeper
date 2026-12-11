# Segment keeper, writer and contract rules (IDEAL §0)

**Unverified at the current source revision.** The [area manifest](area.json)
defines the baseline verification floor and lists the required controls with
their exact diagnostics. The previous run predates head annexes and split
admission.

The harness imports the two source files of the shipped `logkeeper-law`
crate (`law/`, no dependencies), as they ship, not a copy:

- [`law/src/segment.rs`](../../../law/src/segment.rs): pure
  functions over scalars through which the keeper's step function
  (`keeper/src/core/mod.rs`, `Segments::step`), and the client calls through
  `Log::writer_append` (`src/log/writer_host.rs`), `Log::seal_steps`
  (`src/log/heads/seal.rs`) and `Log::query` (`src/log/reads.rs`)
  decide;
- [`law/src/acceptance.rs`](../../../law/src/acceptance.rs): the contract's
  acceptance rules, through which `Checkpoint::verify_evidence`,
  `FenceCertificate::admits_for`, `drop_admitted`, `roll_due`,
  `sealed_masking`, `Record::masking_matches_sealed` and
  `Witnessed::inliers` (so `Witnessed::of`, `Witnessed::check` and
  `Log::witness`) decide.

The crate root `law/src/lib.rs` only declares the two modules and
re-exports them; the keeper, the writer and `logkeeper-contract` call the
rules as `logkeeper_law::*`.

Their `verus_spec` attributes are compiled only under
`cfg(verus_keep_ghost)`; normal builds ignore them. Under Verus the rule
types derive only `Clone` and `Copy`: `Debug`, `PartialEq` and `Eq` are
derived for normal builds only (`cfg_attr(not(verus_keep_ghost), ...)`),
because Verus cannot verify derived formatting or enum discriminant
comparison, and the laws compare values with spec equality instead.
Record bytes, chain digests, signatures and Ed25519 seals reach the rules
as booleans or bytes the caller computed (`chain_extends`, `seal_valid`,
`chain_matches`, `quorum`, the sealed record's leading byte): the laws are
about the decisions, not the cryptography.

| Law | Rule | Law (`laws.rs`) | Controls |
| --- | --- | --- | --- |
| K1 append admitted iff writer, ¬fenced, `at = accepted + 1`, chain extends, seal valid | `admits_append`, `held_prefix` | `k1_append_admitted_iff_every_condition` | `append-after-fence` |
| K1, K2 writer scope: the writer key authorizes only under a certificate of the genesis's cell, domain and pool, never a reserved pool (ba6b00b6); R88: domain verbs (read, fence, repair, drop) reach every pool of the genesis's storage domain and nothing outside it | `in_scope`, `writer_authorized` | `k1_writer_key_needs_scope`, `r88_domain_verbs_stay_in_the_domain` | `writer-key-out-of-scope`, `reserved-pool-in-scope`, `own-verb-crosses-pool`, `verb-crosses-domain` |
| K2 `fenced` monotone; once fenced no append, only repair stores; outsiders wait out `q` | `fenced_after`, `may_store`, `fence_wait` | `k2_fence_is_permanent_and_stops_appends`, `k2_outsiders_wait_for_silence` | `fence-unset`, `outsider-fences-without-waiting` |
| K3 stores land only above `accepted` (held positions are compared, never written) | `held_prefix` | `k3_stores_land_above_accepted` | `store-lands-on-a-held-position` |
| K4 `last_masking` is the highest masking position ≤ `accepted`, or the base; monotone | `masking_step` | `k4_last_masking_is_the_highest_masking_position` | `masking-lowered` |
| K4 masking binding: a record is accepted only if `masking == sealed[0]` | `masking_of`, `masking_bound` (contract) | `k4_masking_is_bound_to_the_sealed_byte` | `masking-bit-unbound`, `masking-from-any-byte` |
| K5 repair only as a sealed, chain-consistent continuation of a fenced keeper's prefix | `seal_covers`, `repair_keeps` | `k5_repair_is_a_sealed_continuation`, `k5_cover_needs_chain_and_seal` | `repair-unfenced`, `cover-without-a-seal` |
| K6 trim refuses exactly at overflow (`through == u64::MAX`, `TrimOutcome::Overflow`); otherwise it reclaims only positions ≤ the covering checkpoint's `through` (and ≤ `accepted`): the retained base becomes `min(through, accepted) + 1` and never decreases; expiry only of a never-appended segment | `trim_base`, `expires` | `k6_trim_reclaims_only_covered_positions`, `k6_retained_base_never_decreases`, `k6_expiry_needs_an_empty_segment` | `trim-past-through`, `trim-saturates-at-max`, `expire-a-written-segment` |
| K7 `commit_seen` never decreases within a keeper incarnation | `commit_after` | `k7_commit_seen_is_monotone` | `commit-regresses` |
| T witness time: a keeper signs `max(now, last)` (≥ its last signed time, so monotone per keeper) and refuses iff `now > last + max_step` (`MAX_WITNESS_STEP` plus the monotonic time since its last signature) | `witness_time` | `t_witness_time_is_monotone_and_refuses_a_jump` | `witness-signs-backwards`, `witness-signs-a-jump` |
| T witness inliers: a witness keeps the answers at most `max_step` (`MAX_WITNESS_STEP`) above the lower median of their times (the least time at or above which at least `n - n / 2` of them lie) and drops the rest before `lo`/`hi`; no kept answer exceeds `median + max_step`, every dropped one is above the median, and the least time is always kept, so `lo` is unchanged by the drop. A stuck majority is the median and is not dropped | `count_at_most`, `witness_median`, `witness_inliers` (contract; spec `times_at_most`, lemma `lemma_times_at_most_all`) | `t_witness_inliers_bound_hi_and_keep_lo` | `witness-keeps-a-wild-answer`, `witness-drops-the-least`, `witness-bound-ignores-the-median`, `witness-median-is-the-highest` |
| Q query combination (SPEC §5) | `summary_of`, `summary_join`, `answer` | `q_two`, `q_three` | `query-fenced-needs-all`, `query-commit-uncapped` |
| W1 no append before the writer's own CAS, nor while broken | `installs`, `writer_may_append` | `w1_no_append_before_own_cas` | `install-before-cas`, `append-while-broken` |
| W2 self-seal on `Fenced`, `NotFound`, `Expired` | `break_on`, `needs_reseal` | `w2_self_seal_on_fenced_not_found_or_expired` | `not-found-does-not-self-seal`, `broken-without-reseal` |
| Checkpoint `Committed`: `seal.last == through`, `seal.chain == chain`, `commit ≥ through` (and `through ≥ base`, seal verifies) | `committed_verdict` (contract) | `checkpoint_committed_needs_a_matching_committed_seal` | `committed-seal-elsewhere`, `committed-uncommitted` |
| Checkpoint `Sealed`: a quorum certificate whose max accepted `E == through` | `certificate_admits` (contract) | `checkpoint_sealed_needs_a_quorum_at_e` | `sealed-below-e`, `sealed-without-quorum` |
| Drop: `drop_admitted(coverage, end)` iff `coverage.through ≥ end` | `drop_covers` (contract) | `drop_admitted_iff_covered` | `drop-uncovered` |
| K6 trim gate: `Log::trim` sends the covering checkpoint's own `through`, only if it is of the segment's db and verified | `trim_through` | `k6_trim_is_gated_on_a_covering_checkpoint` | `trim-ungated`, `trim-past-coverage`, `trim-gate-passes-max` |
| Fence certificate (`check_for`): distinct signed member replies, `E` = max `accepted`, all chains at `E` agree, quorum ≥ `QUORUM` (> half of 3 members) | `fence_end`, `is_member`, `seen_before`, `digest_eq` (contract) | `fence_certificate_quorum_and_end` | `fence-accepts-a-non-member`, `fence-counts-a-member-twice`, `fence-unsigned-reply`, `fence-chains-disagree-at-e`, `fence-quorum-of-one`, `fence-end-not-max`, `digest-eq-prefix`, `member-lookup-any` |
| Drop `E(S)` (`admit_drop`): recorded end, else a `Sealed` checkpoint's `through`, else the queried target; admitted only with coverage ≥ it | `drop_end`, `drop_covers` (contract) | `drop_admitted_only_with_coverage_of_e` | `drop-end-ignores-recorded` |
| W3 `K_S` genesis ordering: `Ready` needs `K_S` created; a lost or ambiguous CAS keeps `K_S` as an orphan (never deleted), an ambiguous one does not fence; orphans are deleted only after a won CAS, outside the head chain, at or below its base | `genesis_step`, `after_cas`, `orphan_deletable` | `w3_key_created_before_cas`, `w3_key_never_deleted_after_a_failed_or_ambiguous_cas` | `genesis-ready-without-key`, `ambiguous-cas-deletes-orphans`, `lost-cas-forgets-the-key`, `ambiguous-cas-fences`, `orphan-in-head-chain-deleted` |
| W3 listed orphan GC (KS-ORPHAN-v1, verification pending): a key is unnamed, has a recorded version below the winning head's version, and is at or above any walk floor | `listed_orphan_deletable` | Source postcondition | `listed-orphan-ignores-version`, `listed-orphan-deletes-named`, `listed-orphan-ignores-floor` |
| Roll: `roll_due(age, records, d_seg, max)` iff `age ≥ d_seg` or `records ≥ max` | `roll_due` (contract; `Duration`s as whole nanoseconds) | `roll_due_iff_a_bound_is_reached` | `roll-late` |

W2d successor admission runs the shipped `transition` against the projections
used by `seal_plan::{admission, successor}`. `successor_refines_admission`
checks the refusal payloads and the dispatch of all admitted effects. The
`loss-after-quorum` control mutates the law. The contract test
`successor_requests_the_birth_lookup_only_after_a_covered_loss` checks the same
case through the planner. For the observation control, construct a fresh
`Versioned` with version zero and an empty annex in `Refusal::from_law`'s
`Ended` arm. That change must fail
`successor_preserves_the_observed_head_on_ended_refusal`.

What Verus does not see, and Rust tests cover instead:

- **K3's byte comparison.** `Live::extension` compares held records
  (bytes and masking bit) with the offered ones; Verus sees only that
  stores start above `accepted`. `law_tests` re-reads every held position
  after every step of 300 random runs.
- **K4 and K7 across a drop.** A tombstone keeps `accepted`,
  `commit_seen` and `last_masking`; `law_tests` and
  `tests::a_tombstone_reports_no_scalar_below_its_live_segment` check no
  reported scalar decreases across a drop by expiry or `drop_segment`.
- **K6, tombstones.** `Slot::Tombstone` is only ever replaced by another
  tombstone, and `Created` replays with `or_insert`; checked by
  `law_tests` and the keeper tests, not stated in Verus.
- **K6, `Checkpoint::verify`.** The gate's decision is verified
  (`trim_through`); the verification itself (signatures, root fetch)
  reaches it as a boolean.
- **The callers.** The laws are over the rule functions; that
  `Segments::step`, `Log` (append, seal, trim, the CAS), the contract's
  `Checkpoint::verify_evidence`, `FenceCertificate::check_for` and
  `admit_drop` (whose head-chain walk finds a recorded end) call them
  with the right inputs is checked by the Rust and conformance tests.
- **K3, bytes.** Held records are a `VecDeque<Record>` of `bytes::Bytes`
  inside `Live`, mutated together with chain digests, seals and the
  retained base; Verus has no specification of `Bytes` or `Record`
  equality, and a `Seq` model would not be linked to that code.
- **Cryptography.** Batch-seal and fence-reply signatures, chain digests
  and the AES-GCM payload seal are inputs (booleans), not proved.

Every control mutates one shipped rule; its expected Verus failure is the
mutated function's postcondition (Verus reports one diagnostic per failed
`ensures` clause, so some controls expect two or three); in the looping
`fence_end` and `digest_eq` it is the loop invariant or assertion that
carries the postcondition. `proof.rs` enables `proc_macro_hygiene` so the
loop invariants can be written as `verus_spec` attributes on the shipped
`while` loops.

```sh
VERUS_Z3_PATH=/path/to/z3 python3 verification/verus/run.py --verus /path/to/verus log_rules
```
