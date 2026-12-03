# Segment keeper, writer and contract rules (IDEAL §0)

**Shipped-verified.** Verus `0.2026.11.22.1ce6a59` with Z3 `4.16.0`
verifies 55 functions (the shipped rules and the laws over them), and each
of the 26 controls below fails at exactly its declared postcondition
(54 verified each). Nothing under proof uses `assume`, `admit` or
`external_body`.

The harness imports two shipped files:

- [`src/stream/log/rules.rs`](../../../src/stream/log/rules.rs): pure
  functions over scalars through which the keeper's step function
  (`src/stream/log/keeper.rs`, `Segments::step`) and the writer
  (`src/stream/log/mod.rs`, `Log::append`, `Log::seal`, `Log::query`)
  decide;
- [`contract/src/rules.rs`](../../../contract/src/rules.rs): the contract's
  acceptance rules, through which `Checkpoint::verify_evidence`,
  `FenceCertificate::admits_for`, `drop_admitted`, `roll_due`,
  `sealed_masking` and `Record::masking_matches_sealed` decide.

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
| K1, K2 writer scope: the writer key authorizes only under a certificate of the genesis's cell and pool, never a reserved pool (ba6b00b6) | `in_scope`, `writer_authorized` | `k1_writer_key_needs_scope` | `writer-key-out-of-scope`, `reserved-pool-in-scope` |
| K2 `fenced` monotone; once fenced no append, only repair stores; outsiders wait out `q` | `fenced_after`, `may_store`, `fence_wait` | `k2_fence_is_permanent_and_stops_appends`, `k2_outsiders_wait_for_silence` | `fence-unset`, `outsider-fences-without-waiting` |
| K3 stores land only above `accepted` (held positions are compared, never written) | `held_prefix` | `k3_stores_land_above_accepted` | `store-lands-on-a-held-position` |
| K4 `last_masking` is the highest masking position ≤ `accepted`, or the base; monotone | `masking_step` | `k4_last_masking_is_the_highest_masking_position` | `masking-lowered` |
| K4 masking binding: a record is accepted only if `masking == sealed[0]` | `masking_of`, `masking_bound` (contract) | `k4_masking_is_bound_to_the_sealed_byte` | `masking-bit-unbound`, `masking-from-any-byte` |
| K5 repair only as a sealed, chain-consistent continuation of a fenced keeper's prefix | `seal_covers`, `repair_keeps` | `k5_repair_is_a_sealed_continuation`, `k5_cover_needs_chain_and_seal` | `repair-unfenced`, `cover-without-a-seal` |
| K6 trim reclaims only positions ≤ the covering checkpoint's `through` (and ≤ `accepted`): the retained base becomes `min(through, accepted) + 1` and never decreases; expiry only of a never-appended segment | `trim_base`, `expires` | `k6_trim_reclaims_only_covered_positions`, `k6_retained_base_never_decreases`, `k6_expiry_needs_an_empty_segment` | `trim-past-through`, `expire-a-written-segment` |
| K7 `commit_seen` never decreases within a keeper incarnation | `commit_after` | `k7_commit_seen_is_monotone` | `commit-regresses` |
| Q query combination (SPEC §5) | `summary_of`, `summary_join`, `answer` | `q_two`, `q_three` | `query-fenced-needs-all`, `query-commit-uncapped` |
| W1 no append before the writer's own CAS, nor while broken | `installs`, `writer_may_append` | `w1_no_append_before_own_cas` | `install-before-cas`, `append-while-broken` |
| W2 self-seal on `Fenced`, `NotFound`, `Expired` | `break_on`, `needs_reseal` | `w2_self_seal_on_fenced_not_found_or_expired` | `not-found-does-not-self-seal`, `broken-without-reseal` |
| Checkpoint `Committed`: `seal.last == through`, `seal.chain == chain`, `commit ≥ through` (and `through ≥ base`, seal verifies) | `committed_verdict` (contract) | `checkpoint_committed_needs_a_matching_committed_seal` | `committed-seal-elsewhere`, `committed-uncommitted` |
| Checkpoint `Sealed`: a quorum certificate whose max accepted `E == through` | `certificate_admits` (contract) | `checkpoint_sealed_needs_a_quorum_at_e` | `sealed-below-e`, `sealed-without-quorum` |
| Drop: `drop_admitted(coverage, end)` iff `coverage.through ≥ end` | `drop_covers` (contract) | `drop_admitted_iff_covered` | `drop-uncovered` |
| Roll: `roll_due(age, records, d_seg, max)` iff `age ≥ d_seg` or `records ≥ max` | `roll_due` (contract; `Duration`s as whole nanoseconds) | `roll_due_iff_a_bound_is_reached` | `roll-late` |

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
- **K6, the checkpoint gate.** `Log::trim` sends the keepers a `through`
  only after `coverage.db == *segment.db()` and `Checkpoint::verify`, and
  sends `coverage.through`; Verus proves the keeper's rule over that
  `through`, the gate itself is Rust- and conformance-tested.
- **The callers.** The laws are over the rule functions; that
  `Segments::step`, `Log`, `Checkpoint::verify_evidence`,
  `FenceCertificate::check_for` (the per-reply checks that compute
  `quorum` and `E`), `admit_drop` (which finds `E(S)`) and the writer's
  roll checks call them at the right moments with the right inputs is
  checked by the Rust and conformance tests.
- **Cryptography.** Batch-seal and fence-reply signatures, chain digests
  and the AES-GCM payload seal are inputs (booleans), not proved.

Every control mutates one shipped rule; its expected Verus failure is the
mutated function's postcondition (Verus reports one diagnostic per failed
`ensures` clause, so some controls expect two or three).

```sh
VERUS_Z3_PATH=/path/to/z3 python3 verification/verus/run.py --verus /path/to/verus log_rules
```
