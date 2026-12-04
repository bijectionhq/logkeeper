# Proof tasks

The Codex proof lane's queue. Source lanes append; nothing here is edited after it is appended, except a
task's `status:` line, which the lane that claims it changes (`todo` → `claimed <who>` → `done <sha>`). A
correction is a new section that names the one it supersedes.

Format, one section per task:

```
## <id> <title>
status: todo
files: <paths the proof edits or reads>
obligation: <exact statement to prove>
maps-to: <Rust fn path or Lean def>
mutation-controls: <for Verus: each control as file + find/replace + expected diagnostic>
```

The shipped Rust is Verus-shaped as `law/src/segment.rs` and `law/src/acceptance.rs` are: types derive only
`Clone, Copy` under `verus_keep_ghost`, specs are `#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures ..))]`.
The `ensures` a source lane writes on a function is its statement of the table, unproved: the proof lane may
strengthen or restate it, but must keep the function's behaviour.

## API1-c1-transition-total The seal table: `law::transition` is total and equal to API-v1 §3
status: written 085377307286eba11735a2e2c91085ea1a6d53af
files: law/src/head.rs; verification/verus/log_rules/{proof.rs, laws.rs, area.json}; docs/endgame/API-v1.md §3, §6
obligation: Add `#[path = "../../../law/src/head.rs"] mod head;` to `proof.rs` and `--verify-module head` to
  `area.json`. Verify, as shipped, `fn transition(head: HeadShape, next: NextShape, recovered: Recovered) ->
  Result<Transition, Refusal>` and its private helpers `cut_at_end(given: Cut, recovered: Cut) -> Result<(),
  Refusal>`, `install_at(end: u64) -> Result<Transition, Refusal>`, `terminal_end(expected_end: u64, end: u64)
  -> Result<Transition, Refusal>`, `reroot(cold: u64, checkpointed: bool, through: u64, leaves: u64,
  fold_matches: bool) -> Result<Transition, Refusal>`: no panic, no arithmetic overflow, and each function's
  `ensures` (already written in the source, one clause per table section) holds. The clauses state the full
  table, rows evaluated top to bottom, first match wins:
  §3.1 End{kind, _} × any × any → Err(Ended{kind}).
  §3.2 Hot: Reroot → Err(InvalidBasis); End(Moved{None}) → Err(InvalidBasis); End(Lost{false}) →
  Err(UnprovenLoss); any other × NotRun → Ok(Fence); End(Lost{true}) × NoQuorum → Ok(DeclareLoss); any other ×
  NoQuorum → Err(Unreachable); End(Lost{..}) × Fenced → Err(NotLost); Hot{Some(t)}, t > E × Fenced(E,_) →
  Err(InvalidBasis); Hot{..}, E >= u64::MAX-1 → Err(Exhausted); Hot{..} → Ok(Install{base: E+1});
  Park{(t,c)}: t < E → Err(TailBeyondRoot{end: E}), t > E → Err(RootBeyondTail{end: E}), c != chain_E →
  Err(ChainMismatch), else Ok(Park{through: E}); End(Moved{Some((t,c))}): the same three refusals, else
  Ok(End{Moved, E}); End(Terminal{x}): x != E → Err(EndMismatch{actual: E}), else Ok(End{Terminal, E});
  Reroot or Moved{None} × Fenced (unreachable) → Err(InvalidBasis).
  §3.3 Cold{T, checkpointed}: any × Fenced or NoQuorum → Err(Inconsistent); Hot{Some} → Err(InvalidBasis);
  Hot{None}, T >= u64::MAX-1 → Err(Exhausted); Hot{None} → Ok(Install{base: T+1}); Park → Err(InvalidBasis);
  Reroot{t}, t <= T → Err(StaleRoot{through: T}); Reroot{t, n}, n != t-T → Err(InvalidBasis);
  Reroot{fold_matches: false} → Err(ChainMismatch); Reroot, !checkpointed → Err(InvalidBasis); Reroot{t} →
  Ok(Reroot{through: t}); End(Moved{Some}) → Err(InvalidBasis); End(Moved{None}) → Ok(End{Moved, T});
  End(Lost) → Err(UnprovenLoss); End(Terminal{x}), x != T → Err(EndMismatch{actual: T}); End(Terminal{T}) →
  Ok(End{Terminal, T}).
  Then add to `laws.rs` (names from API-v1 §6), each proved from `transition`'s `ensures`:
  `ended_is_absorbing(kind, end, next, recovered)`: `transition(End{kind, end}, ..) == Err(Ended{kind})`;
  `terminal_end_is_exact(head, next, recovered)`: `Ok(End{Terminal, end})` implies `next ==
  End(Terminal{expected_end: end})`, and for `head == Hot` also `recovered == Fenced(Cut{through: end, ..})`,
  for `Cold{through, ..}` also `through == end`;
  `fence_only_from_hot`: `Ok(Fence)` implies `head == Hot && recovered == NotRun`;
  `loss_only_without_quorum`: `Ok(DeclareLoss)` iff `head == Hot && next == End(Lost{evidence_covers: true})
  && recovered == NoQuorum`;
  `install_base_is_end_plus_one`: `Ok(Install{base})` implies `base < u64::MAX` and `base == E + 1` (Hot,
  `recovered == Fenced(E, _)`) or `base == T + 1` (Cold{T}).
  Raise `min_verified_functions` by the functions added (5 in head.rs plus the laws), counted on the run.
maps-to: logkeeper_law::transition (law/src/head.rs); helpers cut_at_end, install_at, terminal_end, reroot
mutation-controls: each in area.json's `controls`, `min_verified_functions` one below the new floor; the find
  text must occur exactly once in law/src/head.rs (the code, not the spec, which writes `out == Err(..)`):
  - terminal-wakes: law/src/head.rs find `        HeadShape::End { kind, .. } => Err(Refusal::Ended { kind }),`
    replace `        HeadShape::End { kind, .. } => match next {\n            NextShape::Hot { .. } =>
    Ok(Transition::Install { base: 0 }),\n            _ => Err(Refusal::Ended { kind }),\n        },` →
    transition: postcondition not satisfied.
  - terminal-any-end: find `    if expected_end != end {\n        Err(Refusal::EndMismatch { actual: end })\n
    } else {\n        Ok(Transition::End { kind: EndKind::Terminal, end })\n    }` replace `    Ok(Transition::End
    { kind: EndKind::Terminal, end })` → terminal_end: postcondition not satisfied.
  - loss-after-quorum: find `                        Recovered::Fenced(_) => Err(Refusal::NotLost),` replace
    `                        Recovered::Fenced(_) => Ok(Transition::DeclareLoss),` → transition: postcondition
    not satisfied.
  - park-off-the-end: find `    } else if given.through > recovered.through {\n        Err(Refusal::RootBeyondTail
    { end: recovered.through })\n` replace `` → cut_at_end: postcondition not satisfied.
  - reroot-stale: find `    if through <= cold {\n        Err(Refusal::StaleRoot` replace `    if through < cold
    {\n        Err(Refusal::StaleRoot` → reroot: postcondition not satisfied.
  - fence-a-cold-head: find `            Recovered::NotRun => match next {\n                NextShape::Hot {
    handover: Some(_) } => Err(Refusal::InvalidBasis),` replace `            Recovered::NotRun =>
    Ok(Transition::Fence),\n            Recovered::NoQuorum => match next {\n                NextShape::Hot {
    handover: Some(_) } => Err(Refusal::InvalidBasis),` → transition: postcondition not satisfied.
  - install-overflows: find `    if end >= u64::MAX - 1 {\n        Err(Refusal::Exhausted)` replace `    if end >=
    u64::MAX {\n        Err(Refusal::Exhausted)` (admits base == u64::MAX) → install_at: postcondition not
    satisfied.
  The diagnostic counts per control are the run's; if a mutation yields two diagnostics in one function, declare
  both, as `writer-key-out-of-scope` does.

## API1-c9-lean-endcold A cold head ends: `Step.endCold`, mapped to `law::transition`
status: written 2d332b6dd739ed5888ab873715254ea95a310193
files: verification/lean/Logkeeper/Ideal/System.lean (Step, Next, NextOk); verification/lean/Logkeeper/Ideal/Term.lean;
  verification/lean/Logkeeper/Ideal/Invariant.lean; verification/lean/Logkeeper/Ideal/Keys.lean;
  verification/lean/audit_axioms.py; docs/endgame/TRACE.md (rows S1 ↔ Lean, TM2, TM3); docs/endgame/API-v1.md §3.5
obligation: Add `Step.endCold` (API-v1 §7 c9, OQ-11): from `head = cold through root`, a seal to `Next.done
  expectedEnd` with `expectedEnd = through` gives `End{Terminal}` at `through` (root carried over, no fence, no
  key and no keeper change), and a seal to `Next.moved root` gives `moved` at `through` (the successor's
  `Step.adopt` follows as for a move from Hot). `expectedEnd ≠ through` is no step (EndMismatch). Then:
  extend every `Reachable` invariant (`Invariant.lean`, `Keys.lean`) over the new step; keep
  `done_has_no_successor_step`, `terminal_irrevocable`, `terminal_irrevocable_run`, `terminal_wake_refused`
  (already in `Term.lean`) true with the new constructor; add `terminal_seal_requires_cold`: entering
  End{Terminal} from `cold through _` is `endCold` with `expectedEnd = through`, final cut `through`. Reuse the
  Lean lane's `EndCause`/`EndedBy`/`Steps` in `Term.lean`; do not duplicate them. `audit_axioms.py` must stay
  clean.
maps-to: `logkeeper_law::transition` rows (law/src/head.rs): Cold{T} × End(Terminal{T}) × NotRun →
  Ok(End{Terminal, T}) is `Step.endCold (Next.done T)`; Cold{T} × End(Moved{None}) × NotRun → Ok(End{Moved, T})
  is `Step.endCold (Next.moved root)`; Cold × End(Terminal{x≠T}) → Err(EndMismatch) and Cold × End(Moved{Some})
  → Err(InvalidBasis) are no step. The other rows map as API-v1 §3.5's table. TRACE: fill the "S1 ↔ Lean" row's
  gap ("Cold×End(Moved|Terminal) has no step until c9") with the theorem names, and TM2/TM3's Lean cells.
mutation-controls: none (Lean). If `run_ideal_controls.py`-style controls exist for `Ideal`, add one that drops
  `expectedEnd = through` from `endCold` and must break `terminal_seal_requires_cold`.

## API1-c5-append-outcome An append is definite only if nothing was sent or nothing can be held
status: written f7b4bbd9e347196322ecc33d4adad68ff4bf24ab
files: law/src/segment.rs (`AppendOutcome`, `append_outcome`, its `ensures`); verification/verus/log_rules/{laws.rs,
  area.json}; docs/endgame/API-v1.md §5.2, §6
obligation: Verify, as shipped, `pub fn append_outcome(sent: bool, any_held: bool, any_fenced: bool, any_expired:
  bool) -> AppendOutcome` (module `segment`, already in the harness) and its `ensures`: `!sent ==>
  DefiniteUnreachable`; `sent && any_held ==> Unknown`; `sent && !any_held && any_fenced ==> Definite(Fenced)`;
  `sent && !any_held && !any_fenced && any_expired ==> Definite(Expired)`; `sent && !any_held && !any_fenced &&
  !any_expired ==> Unknown`. NOTE the last clause differs from API-v1 §5.2's text (which says
  `DefiniteUnreachable` there): the design partner's condition 5 makes `Unreachable` definite only when nothing
  was sent, so a sent batch every member refused for another reason is `Unknown`. Then add the law (API-v1 §6
  name) `append_outcome_definite_only_if_nothing_held(sent, any_held, any_fenced, any_expired)`: for every
  input, `append_outcome(..)` is not `Unknown` implies `!sent || !any_held`, and is `DefiniteUnreachable`
  implies `!sent`. Raise `min_verified_functions` by 2 (the function and the law), counted on the run.
maps-to: logkeeper_law::append_outcome (law/src/segment.rs); its caller `Log::writer_append` (src/log/writer_host.rs)
mutation-controls: append-unknown-as-definite: file law/src/segment.rs, find `    } else if any_held {\n
  AppendOutcome::Unknown\n    } else if any_fenced {` replace `    } else if any_fenced {` (ignores `any_held`),
  expect `{file: law/src/segment.rs, function: append_outcome, category: postcondition not satisfied}`;
  min_verified_functions one below the new floor.

## API1-c5-append-outcome-spec-aligned API-v1 §5.2 now matches the shipped rule
status: written f7b4bbd9e347196322ecc33d4adad68ff4bf24ab
files: docs/endgame/API-v1.md §5.2; law/src/segment.rs (`append_outcome`)
obligation: No new proof. The design partner accepted (2026-12-04) that a sent batch every member refused for a
  reason other than Fenced/Expired is `Unknown`; §5.2 is corrected to say so. Prove API1-c5-append-outcome exactly
  as its obligation states (last clause `sent && !any_held && !any_fenced && !any_expired ==> Unknown`); the NOTE
  there about §5.2 disagreeing no longer applies.
maps-to: logkeeper_law::append_outcome
mutation-controls: as in API1-c5-append-outcome

## SCALE-S1-rendezvous-best The rendezvous winner is the greatest untaken score, lowest index first
status: written fb2488910f070805dc08aa3d604c73998d4b9213
files: law/src/scale.rs; verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/SCALE-v1.md S1, S2, S3
obligation: Add `#[path = "../../../law/src/scale.rs"] mod scale;` to `proof.rs` and `--verify-module scale` to
  `area.json`. Verify, as shipped, `fn rendezvous_best(scores: &[u64], taken: &[bool]) -> Option<usize>` under
  `requires taken@.len() == scores@.len()`: no panic, no overflow, and its `ensures` (written in the source):
  `None` iff every index is taken; `Some(w)` names an untaken index whose score is at least every untaken score,
  and strictly greater than every untaken score at a lower index (ties go to the lowest index). Then add the
  law `rendezvous_walk_is_a_ranking`: calling it repeatedly, marking each winner taken, yields distinct indices
  in non-increasing score order (so the top `k` by `k` passes equals the first `k` of the stable descending
  sort), which S1's node buckets, S2's two candidates and S3's witness zones and keepers rely on.
maps-to: logkeeper_law::rendezvous_best; callers `logkeeper::bucket_rank` (src/hints.rs),
  `KeeperSet::choose` (src/log/mod.rs), `Log::witness` (src/log/clock.rs)
mutation-controls: rendezvous-ties-to-last: file law/src/scale.rs, find `Some(w) => scores[i] > scores[w],`
  replace `Some(w) => scores[i] >= scores[w],`, expect `{file: law/src/scale.rs, function: rendezvous_best,
  category: postcondition not satisfied}`; rendezvous-ignores-taken: find `let free = i >= taken.len() ||
  !taken[i];` replace `let free = true;`, expect the same diagnostic.
question: Both mutations can invalidate the winner of the scanned prefix before the loop exits. The controls
  expect a loop invariant diagnostic at that point. Confirm its wording in the final Verus pass.

## SCALE-S2-prefer-second Power of two choices compares load ratios without overflow
status: written ee2ddf190b06b7a62e305ca798d6eaa8a9b77907
files: law/src/scale.rs; verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/SCALE-v1.md S2
obligation: (Needs SCALE-S1-rendezvous-best's module wiring.) Verify, as shipped, `fn prefer_second(load_a: u64,
  capacity_a: u64, load_b: u64, capacity_b: u64) -> bool`: no overflow (the products are in `u128`), and its
  `ensures`: true iff `capacity_a == 0 && capacity_b != 0`, or both capacities are positive and `load_b *
  capacity_a < load_a * capacity_b` over the integers; never true when `capacity_b == 0`. Then state and prove the
  placement law `choose_one_per_zone` over a model of `KeeperSet::choose_scored` (src/log/mod.rs): its result,
  when `Some`, has exactly three members in three distinct zones, none in `exclude`, each from the lowest bucket
  rank of its zone among non-excluded candidates, and the scored count is at most twice the number of zones.
maps-to: logkeeper_law::prefer_second; caller `KeeperSet::choose_scored` (src/log/mod.rs)
mutation-controls: prefer-second-on-tie: file law/src/scale.rs, find `(load_b as u128) * (capacity_a as u128) <
  (load_a as u128) * (capacity_b as u128)` replace the `<` with `<=`, expect `{file: law/src/scale.rs, function:
  prefer_second, category: postcondition not satisfied}`; prefer-zero-capacity: find `    } else if capacity_b == 0
  {\n        false` replace `false` with `true`, expect the same diagnostic.

## SCALE-S4-orphan-gc Orphan K_S collection by per-database listing deletes no chain key (KS-ORPHAN-v1)
status: written 802adde4fd088cb5908b0f4270c80f632834c52e
files: law/src/segment.rs (`listed_orphan_deletable`, `orphan_deletable`, `after_cas`); src/log/maintenance.rs
  (`Log::drop_orphans`, `name_checkpoints`); verification/verus/log_rules/{proof.rs, area.json};
  verification/lean/Logkeeper/Ideal/{System.lean, Keys.lean}; docs/endgame/SCALE-v1.md S4; docs/endgame/SPEC.md §1
obligation: (1) Verus, as shipped: `listed_orphan_deletable(named, has_expected, expected, head, has_floor, floor)`
  verifies its written `ensures` (`out == !named && has_expected && expected < head && (!has_floor || floor <=
  expected)`); add it to the W3 entry of `area.json` and raise `min_verified_functions` by 1. (2) Lean, on the
  existing K_S lifecycle (`Sys.keys`, `kmade`, `orphan`, `installed`; steps `createKey`, `casFail`, `dropOrphan`;
  theorems `ks_delete_only_by_drop_or_orphan`, `ks_installed_kept_until_drop`, `ks_live_while_hot`): give
  `createKey` the head version its CAS expects (record it beside `kmade`), and add a step `dropListed` that, after a
  winning CAS to version `h` installed `S`, deletes the key of any `T` whose recorded version `e` satisfies the
  rule: `T` is not named by the head chain from `S` nor by a checkpoint or root that chain carries, `e < h`, and,
  if the modelled walk from `S` stopped at a segment `W` (not at the first segment), `e >= e(W)`. No in-process
  orphan record is required (the listing is the database's own keys, crash leftovers included); a key with no
  recorded version is never chosen. Prove that `ks_installed_kept_until_drop` and `ks_live_while_hot` still hold
  with `dropListed`: no key of a segment that is or will be installed is deleted, using that versions rise by one
  per CAS, that a chain segment installed by a CAS from `e` precedes every walked segment iff its `e` is lower, and
  that a CAS from `e < h` can no longer land once the head is at `h`. Also prove the per-database scope: `dropListed`
  for database `d` changes only keys of `d` (the listing is `d`'s prefix). Keep KEYREUSE-v1 (`ks_keys_distinct`).
maps-to: logkeeper_law::listed_orphan_deletable (law/src/segment.rs); its caller `Log::drop_orphans`
  (src/log/maintenance.rs), reached from `Log::seal_steps` (src/log/heads/seal.rs) only after `law::after_cas(Won)`;
  `SegmentKeys::list` (contract/src/keys.rs; keyhome `SegmentKeys::list_segment_keys`); Lean `Step.dropOrphan`
mutation-controls: listed-orphan-ignores-version: file law/src/segment.rs, find `!named && has_expected && expected
  < head && (!has_floor || floor <= expected)\n}` replace `expected < head` with `expected <= head`, expect `{file:
  law/src/segment.rs, function: listed_orphan_deletable, category: postcondition not satisfied}`;
  listed-orphan-deletes-named: replace `!named && has_expected` with `has_expected` in the same body, expect the same
  diagnostic; listed-orphan-ignores-floor: replace `(!has_floor || floor <= expected)` with `true` in the same body,
  expect the same diagnostic. Lean control: drop the `e < h` premise of `dropListed`, expect
  `ks_installed_kept_until_drop` to fail.

## SCALE-S3-witness-reuse A reused witness widens both ends, monotonically, never past MAX_WITNESS_STEP
status: written ee8c7f6367f69cd07c06376763186aa57fd4dd11
files: law/src/scale.rs; verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/SCALE-v1.md S3
obligation: (Needs SCALE-S1-rendezvous-best's module wiring.) Verify, as shipped, under `requires drift_ppm <=
  1_000_000`: `fn witness_drift(elapsed_us: u64, drift_ppm: u64) -> u64` equals `drift_bound(elapsed_us,
  drift_ppm) = ceil(elapsed × ppm / 10^6)` and is at most `elapsed_us`, with no overflow (u128); and `fn
  witness_reuse(lo: i64, hi: i64, elapsed_us: u64, reuse_us: u64, drift_ppm: u64, max_step_us: u64) ->
  Option<WitnessWindow>` meets its `ensures` (written in the source): `Some(w)` iff `lo <= hi`, `elapsed <= reuse`,
  `elapsed + d <= max_step`, `(hi − lo) + 2d <= max_step` and `hi + elapsed + d <= i64::MAX`, and then `w.lo = lo +
  elapsed − d`, `w.hi = hi + elapsed + d`, `lo <= w.lo <= w.hi`, `w.hi − hi <= max_step`, `w.hi − w.lo <=
  max_step`. Then prove the laws `witness_reuse_monotone`: for `e1 <= e2` both `Some`, `w1.lo <= w2.lo`, `w1.hi
  <= w2.hi` and `w1.hi − w1.lo <= w2.hi − w2.lo` (the widened bound only grows); and `witness_reuse_bounded`: every
  `Some` window is at most `max_step` wide and its `hi` moved at most `max_step`. Caller: `Log::bounded_time`
  (src/log/clock.rs) passes `WITNESS_DRIFT_PPM = 1_000`.
maps-to: logkeeper_law::{witness_drift, witness_reuse}; caller `Log::bounded_time`, `Log::reused_time`
  (src/log/clock.rs)
mutation-controls: reuse-shift-not-widen: file law/src/scale.rs, find `let new_lo = lo as i128 + elapsed -
  drift;` replace `let new_lo = lo as i128 + elapsed;`, expect `{file: law/src/scale.rs, function: witness_reuse,
  category: postcondition not satisfied}`; reuse-past-window: find `if lo > hi || elapsed_us > reuse_us {` replace
  `if lo > hi {`, expect the same diagnostic; drift-rounds-down: find `+ 999_999) / 1_000_000) as u64` replace `)
  / 1_000_000) as u64`, expect `{file: law/src/scale.rs, function: witness_drift, category: postcondition not
  satisfied}`.

## SCALE-S3-witness-sampling Sampling QUORUM + 1 zones keeps the witness success rule and the median-inlier bound
status: written 3066d5c8e6e3be39f7401cde12184abbf10fc7d5
answer (coordinator, 2026-12-04): keep the refusal precedence. A keeper's `NotInScope` is a definite caller error (wrong cell), so when a short quorum includes any `NotInScope` reply the witness returns `NotInScope`; otherwise `Unreachable`. Prove the obligation with that precedence; the foreign-cell regression stays. SCALE-v1 §S3 now says so.
files: law/src/acceptance.rs (`witness_median`, `witness_inliers`); law/src/scale.rs (`rendezvous_best`);
  src/log/clock.rs (`witness_picks`, `Log::witness`); docs/endgame/SCALE-v1.md S3
obligation: State over a model of `witness_picks` and `Log::witness`: the picked zones are `min(QUORUM + 1,
  zones)` distinct zones of the node's keeper set, each asked at most twice (so at most `2 × (QUORUM + 1)`
  requests), every answer counted is from a distinct keeper of a distinct picked zone; and the success rule is
  unchanged: `Ok` iff the `witness_inliers` of the counted answers span at least `QUORUM` distinct zones, with
  `lo`/`hi` the min/max of the inliers. Prove that the existing `witness_inliers` postcondition (kept iff at most
  `max_step` above the lower median; the least time always kept) holds for any answer multiset of size `<= QUORUM
  + 1`, hence a single answer stuck more than `max_step` ahead among `QUORUM + 1 = 3` is dropped, and with fewer
  than `QUORUM` inlier zones the result is `Unreachable`. Mapping only for the async caller; the law part is
  Verus over `witness_inliers` with `times@.len() <= 3`.
maps-to: logkeeper_law::{witness_inliers, rendezvous_best}; `Log::witness` (src/log/clock.rs)
mutation-controls: inliers-trust-one: file src/log/clock.rs (mapping check, not Verus): find `if
  Witnessed::zones(&Witnessed::inliers(&answers)) >= QUORUM {` replace `>= QUORUM` with `>= 1`; the test
  `a_witness_refuses_when_no_quorum_survives_the_drop` (tests/log/witness.rs) must fail.
question: SCALE-v1 §S3 and this obligation require `Unreachable` whenever fewer than `QUORUM` distinct
  inlier zones remain. `Log::witness` records a keeper's `NotInScope` reply (src/log/clock.rs:89) and
  returns `NotInScope` on a short quorum when any keeper refused (src/log/clock.rs:106–115). For
  example, all sampled keepers can refuse a foreign cell, leaving zero inliers. The existing
  foreign-cell regression expects `NotInScope` (tests/log/witness.rs:131–134). Should the contract
  preserve this refusal precedence or should the caller and regression change to `Unreachable`?

## SCALE-S6-split-membership Splitting a leaf puts every member in exactly one child, the one its hash descends to
status: written 8b01dff15377b8609b2aa27ff33878114e7fc426
files: law/src/scale.rs (`bucket_prefix`, `split_side`, `child_prefix`, `split_child`, `leaf_splits`, spec fns
  `prefix_of`, `side_of`); proto/src/hint.rs (`BucketMembers::partition`, `leaf_write`, `HintBucket`);
  verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/SCALE-v1.md S6
obligation: Verify, as shipped, the written `ensures` of `bucket_prefix` (`out == prefix_of(hash, depth)` for
  `depth <= 64`), `split_side` (`out == side_of(hash, depth)` for `depth < 64`), `child_prefix` (no overflow for
  `prefix < 2^63`) and `leaf_splits` (`out == (members > max && depth < 64)`); then `split_child`'s: for every
  `hash` and `depth < 64`, `split_child(hash, depth) == prefix_of(hash, depth + 1)` and its `>> 1` is
  `prefix_of(hash, depth)` (bit-vector reasoning: `(hash >> (64 - d)) << 1 | ((hash >> (63 - d)) & 1) == hash >>
  (63 - d)`, with `d == 0` separately). State and prove the membership law `split_partitions`: for any member
  set `M` of a depth-`d` leaf (every hash with `prefix_of(h, d) == p`), the sets `{h in M | !side_of(h, d)}` and
  `{h in M | side_of(h, d)}` are disjoint, their union is `M`, and each `h` lies in the child whose prefix is
  `prefix_of(h, d + 1)`. Add the S6 functions to the `log_rules` area and raise `min_verified_functions`.
maps-to: logkeeper_law::{bucket_prefix, split_side, child_prefix, split_child, leaf_splits}; callers
  `BucketMembers::partition`, `leaf_write`, `HintBucket::{of, child, holds}` (proto/src/hint.rs),
  `update_leaf` (server/src/hints.rs)
mutation-controls: split-wrong-bit: file law/src/scale.rs, find `(hash >> ((63 - depth) as u64)) & 1 == 1` replace
  `63` with `62`, expect `{file: law/src/scale.rs, function: split_child, category: postcondition not
  satisfied}`; split-at-bound: find `members > max && depth < HINT_HASH_BITS` replace `>` with `>=`, expect
  `{file: law/src/scale.rs, function: leaf_splits, category: postcondition not satisfied}`.

question: Changing `63` to `62` inside `split_side` breaks that function's own contract and underflows
  at depth 63. `split_child` verifies against the callee's postcondition. The control instead selects
  the adjacent bit at the `split_child` call site (wrapping only at depth 63), to target the requested
  postcondition while keeping shifts in range.

## SCALE-S6-descent A bucket walk terminates within MAX_BUCKET_READS and finds the target's leaf
status: claimed: codex-logkeeper 2026-12-04T16:14:55+0100
files: law/src/scale.rs (`bucket_walk`, `BucketSeen`, `BucketWalk`, `MAX_BUCKET_READS`, `member_lookup`,
  `MEMBER_LOOKUP_READS`, spec fn `walk_measure`); proto/src/hint.rs (`bucket_step`); src/hints.rs (`walk`,
  `read_leaf`, `resolve_member`); server/src/hints.rs (`find_leaf`); verification/verus/log_rules/{proof.rs,
  area.json}; docs/endgame/SCALE-v1.md S6
obligation: (1) Verify, as shipped, `bucket_walk`'s `ensures`: a `Leaf` is `Found`; a `Split` at `depth < 64`
  reads `depth + 1` descending, at 64 is `Empty`; a `Missing` while ascending at `depth > 0` reads `depth - 1`
  ascending, else `Empty`; and every `Read { depth: d', descending: x }` has `d' <= 64` and `0 <=
  walk_measure(d', x) < walk_measure(depth, descending)`. Conclude `walk_terminates`: from any start depth `<= 64`
  and any sequence of answers, a walk makes at most `MAX_BUCKET_READS` (130) reads. (2) Prove `walk_finds_leaf`
  over a model of a zone's trie (a set of nodes closed under parent, each `Leaf` or `Split{depth}` with both
  children present, as written children-first): from any cached depth `c <= 64`, if the trie holds a leaf on
  `target`'s path, the walk ends `Found` at that leaf (the bucket `prefix_of(target, d)` for the leaf's depth
  `d`); if the zone has no root it ends `Empty` at the root. (3) `member_lookup`'s `ensures` (the direct depth is
  `min(cached, 64)`, a walk follows iff the direct GET missed), so a lookup is at most `MEMBER_LOOKUP_READS` GETs
  per zone.
maps-to: logkeeper_law::{bucket_walk, member_lookup}; callers `bucket_step` (proto/src/hint.rs), `walk`,
  `resolve_member` (src/hints.rs), `find_leaf` (server/src/hints.rs)
mutation-controls: walk-reascends: file law/src/scale.rs, find `if descending || depth == 0 {` replace with `if depth
  == 0 {`, expect `{file: law/src/scale.rs, function: bucket_walk, category: postcondition not satisfied}`;
  walk-past-width: find `if depth < HINT_HASH_BITS {` replace `<` with `<=`, expect the same diagnostic.

## SCALE-S7-choose-active Placement never returns a Draining keeper
status: todo
files: law/src/scale.rs (`placeable`); src/log/mod.rs (`KeeperSet::choose_scored`, `Candidate.state`);
  src/hints.rs (`keeper_set_ranked`, `keeper_set`); verification/verus/log_rules/{proof.rs, area.json};
  docs/endgame/SCALE-v1.md S7
obligation: Verify, as shipped, `placeable`'s `ensures` (`out == (active && !excluded)`, `!active ==> !out`). Extend
  the placement law of SCALE-S2-prefer-second (`choose_one_per_zone`, over a model of `choose_scored`) with
  `choose_active`: every member of a `Some` result is a candidate whose state is `Active` and that is not in
  `exclude`; a zone whose candidates are all `Draining` or excluded contributes no member.
maps-to: logkeeper_law::placeable; caller `KeeperSet::choose_scored` (src/log/mod.rs)
mutation-controls: choose-draining: file law/src/scale.rs, find `    active && !excluded\n}` replace with `
  !excluded\n}`, expect `{file: law/src/scale.rs, function: placeable, category: postcondition not satisfied}`.

## SCALE-S7-draining-definite A Draining genesis refusal is definite: the keeper records nothing
status: todo
files: law/src/scale.rs (`draining_refuses`); keeper/src/core/genesis.rs (`Segments::genesis`);
  keeper/src/core/mod.rs (`Segments::{set_draining, draining}`); src/log/genesis.rs (`Log::prepare`);
  src/log/mod.rs (`refusal_error`); verification/verus/log_rules/{proof.rs, area.json};
  docs/endgame/SCALE-v1.md S7
obligation: (1) Verify, as shipped, `draining_refuses`'s `ensures` (`out == (draining && !already_live)`). (2) Prove
  over the keeper step model (`Segments::genesis`, as `law_tests.rs` models other steps) `draining_definite`: when
  the keeper is draining and holds no slot for the genesis's segment, `genesis` returns
  `Refused(SegRefusal::Draining)` with an empty event list, so its state is unchanged and no later read, fence or
  append finds the segment there; a slot it already holds live still answers `Created` (idempotent retry). (3)
  On the client, a `Draining` reply is definite: `Log::prepare` excludes the keeper and retries
  (`refusal_error` maps it to `Refusal::Full`, never to an unknown outcome), so it never contributes to the
  `QUORUM` of created members a head is installed on.
maps-to: logkeeper_law::draining_refuses; callers `Segments::genesis` (keeper/src/core/genesis.rs), `Log::prepare`
  (src/log/genesis.rs)
mutation-controls: draining-not-refused: file law/src/scale.rs, find `    draining && !already_live\n}` replace with
  `    false\n}`, expect `{file: law/src/scale.rs, function: draining_refuses, category: postcondition not
  satisfied}`; caller control: keeper/src/core/tests.rs `a_draining_keeper_refuses_new_segments_and_serves_its_own`
  fails if the refusal is removed from `Segments::genesis`.
