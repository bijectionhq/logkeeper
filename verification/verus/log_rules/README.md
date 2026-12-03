# Segment keeper and writer laws (r4)

**Unverified.** The specs and laws were written without a Verus toolchain
and have never been run; expect first-run fixes (syntax of the
`verus_spec` attributes, `derive` handling of the rule structs and
enums, triggers, and the verified-function counts in `area.json`, which
are estimates). Every law is listed as unverified in
[`formal-inventory.md`](../../formal-inventory.md) until a run passes.

The harness imports the [shipped rules](../../../src/stream/log/rules.rs):
pure functions over scalars through which the keeper's step function
(`src/stream/log/keeper.rs`, `Segments::step`) and the writer
(`src/stream/log/mod.rs`, `Log::append`, `Log::seal`, `Log::query`)
decide. Their `verus_spec` attributes are compiled only under
`cfg(verus_keep_ghost)`; normal builds ignore them. Record bytes, chain
digests and Ed25519 seals reach the rules as booleans the caller computed
(`chain_extends`, `seal_valid`, `chain_matches`): the laws are about the
decisions, not the cryptography.

| Law | Rule (`rules.rs`) | Law (`laws.rs`) | Rust tests |
| --- | --- | --- | --- |
| K1 append admitted iff writer, ¬fenced, `at = accepted + 1`, chain extends, seal valid | `admits_append`, `held_prefix` | `k1_admitted_append_meets_every_condition` | `rules::tests::k1_*`, `law_tests` |
| K2 `fenced` monotone; once fenced no append, only repair moves `accepted` | `fenced_after`, `may_store`, `fence_wait` | `k2_fence_is_permanent_and_stops_appends`, `k2_outsiders_wait_for_silence` | `rules::tests::k2_*`, `law_tests` |
| K3 a held position never changes bytes or masking bit | `held_prefix` (stores land above `accepted`) | `k3_stores_land_above_accepted` | `law_tests` (bytes and bit, by reads), `keeper::tests::appends_come_only_from_the_writer_and_stop_at_the_fence` |
| K4 `last_masking` is the highest masking position ≤ `accepted`, or `masking_base`; monotone, across trim and drop | `masking_step` | `k4_last_masking_is_the_highest_masking_position` | `rules::tests::k4_*`, `law_tests` |
| K5 repair only as a sealed, chain-consistent continuation of the keeper's prefix | `seal_covers`, `repair_keeps` | `k5_repair_is_a_sealed_continuation`, `k5_cover_needs_chain_and_seal` | `rules::tests::k5_*`, `keeper::tests::repair_*`, `law_tests` |
| K6 trim only at or below `through`; expiry only of an empty, never-appended segment; tombstones permanent | `trim_floor`, `expires` | `k6_trim_stays_at_or_below_through`, `k6_expiry_needs_an_empty_segment` | `rules::tests::k6_*`, `keeper::tests::expiry_*`, `keeper::tests::a_dropped_segment_leaves_a_tombstone`, `law_tests` |
| K7 within a keeper incarnation, `commit_seen` never decreases (across a drop too); after a restart it restarts at ≥ the max commit over replayed seals | `commit_after` | `k7_commit_seen_is_monotone` | `rules::tests::k7_*`, `law_tests` |
| K8 `forget_epoch(day)` only when some hint exists, every keeper born by `day` published its manifest of `day` or is retired through it, and every manifest entry is covered by a verified floor through its held position, or by a floor proving the segment sealed (a successor's, a node's or a parker's; never an ordinary writer trim) | `keeper_accounted`, `entry_covered`, `forget_admitted` (through which `hints::forget_admitted` decides) | `k8_forget_needs_full_coverage` | `rules::tests::k8_*`, the `hints` and `store` forget tests |
| Q query combination (SPEC r4 §2.5) | `summary_of`, `summary_join`, `answer` | `q_two`, `q_three` | `rules::tests::q_*` |
| W no append before the writer's own CAS; self-seal on `Fenced`, `NotFound`, `Expired` | `installs`, `writer_may_append`, `break_on`, `needs_reseal` | `w_no_append_before_own_cas`, `w_self_seal_on_fenced_not_found_or_expired` | `rules::tests::w_*`, `tests::no_append_before_the_writers_own_cas`, `tests::partial_fence_liveness_*`, `tests::an_expired_empty_segment_makes_the_writer_self_seal` |

What Verus does not see, and Rust tests cover instead:

- **K3's byte comparison.** `Live::extension` compares held records
  (bytes and masking bit) with the offered ones; Verus sees only that
  stores start above `accepted`. `law_tests` re-reads every held position
  after every step of 300 random runs.
- **K4 and K7 across a drop.** A tombstone keeps `accepted`,
  `commit_seen` and `last_masking`; `law_tests` and
  `tests::a_tombstone_reports_no_scalar_below_its_live_segment` check no
  reported scalar decreases across a drop by expiry or `drop_segment`.
- **K6(c), tombstones.** `Slot::Tombstone` is only ever replaced by
  another tombstone, and `Created` replays with `or_insert`; checked by
  `law_tests` and the keeper tests, not stated in Verus.
- **K8's quantifiers.** `hints::forget_admitted` folds the per-keeper and
  per-entry rules over the hints and manifests with iterators; Verus sees
  the rules and the final conjunction, the folds are Rust-tested. The
  caller's two-day margin and "this keeper holds none of the day"
  (`SegmentStore::release_epochs`) are not in the law.
- **The step function's composition.** The laws are over the rule
  functions; that `Segments::decide` calls them at the right moments is
  checked by the Rust tests above (and each control below is also caught
  by them).

Every control mutates `rules.rs`; each was checked to compile and to fail
at least one Rust test. Its expected Verus failure is the mutated
function's postcondition.

```sh
python3 verification/verus/run.py --verus "$LK_TOOLS/verus" log_rules
```
