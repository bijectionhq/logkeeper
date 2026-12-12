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
maps-to: logkeeper_law::append_outcome (law/src/segment.rs); its caller `WriterCore::classify` (src/writer/append.rs)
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
answer: (c7, 2026-12-04) No action now: a note for the final Verus pass, which confirms the loop-invariant diagnostic's wording.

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
  `join_leaf` (proto/src/hint_trie.rs)
mutation-controls: split-wrong-bit: file law/src/scale.rs, find `(hash >> ((63 - depth) as u64)) & 1 == 1` replace
  `63` with `62`, expect `{file: law/src/scale.rs, function: split_child, category: postcondition not
  satisfied}`; split-at-bound: find `members > max && depth < HINT_HASH_BITS` replace `>` with `>=`, expect
  `{file: law/src/scale.rs, function: leaf_splits, category: postcondition not satisfied}`.

question: Changing `63` to `62` inside `split_side` breaks that function's own contract and underflows
  at depth 63. `split_child` verifies against the callee's postcondition. The control instead selects
  the adjacent bit at the `split_child` call site (wrapping only at depth 63), to target the requested
  postcondition while keeping shifts in range.
answer: (c7, 2026-12-04) Accepted: the control flips the adjacent bit at the `split_child` call site, keeping `split_side`'s contract and shifts in range.

## SCALE-S6-descent A bucket walk terminates within MAX_BUCKET_READS and finds the target's leaf
status: written b5a3f9977e616479a8ed475a8aa74ca8edb37296
files: law/src/scale.rs (`bucket_walk`, `BucketSeen`, `BucketWalk`, `MAX_BUCKET_READS`, `member_lookup`,
  `MEMBER_LOOKUP_READS`, spec fn `walk_measure`); proto/src/hint.rs (`bucket_step`); src/hints.rs (`walk`,
  `read_leaf`, `resolve_member`); proto/src/hint_trie.rs (`walk_leaf`); verification/verus/log_rules/{proof.rs,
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
  `resolve_member` (src/hints.rs), `walk_leaf` (proto/src/hint_trie.rs)
mutation-controls: walk-reascends: file law/src/scale.rs, find `if descending || depth == 0 {` replace with `if depth
  == 0 {`, expect `{file: law/src/scale.rs, function: bucket_walk, category: postcondition not satisfied}`;
  walk-past-width: find `if depth < HINT_HASH_BITS {` replace `<` with `<=`, expect the same diagnostic.

## SCALE-S7-choose-active Placement never returns a Draining keeper
status: written b46d042176c3f3f43e6d4dd1be302e2483f554ed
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
status: written eace16e806e359e0411b143c6f836c6b2fff65e8
answer (coordinator, 2026-12-04): yes: preserve the shipped precedence. Scope, format, shape, predecessor and membership validation come first; a live slot that is fenced answers `Fenced`, an unfenced live slot answers `Created` (idempotent retry); `Draining` applies only when no slot exists. On the client, a `Draining` respondent is excluded and not counted; state the retry only when `genesis_step` needs another round, and allow the final round to succeed with K_S plus a quorum of `Created` from other members (the existing rule).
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
question: `Segments::genesis` validates scope, format, shape, predecessor and membership before its
  drain check (keeper/src/core/genesis.rs:39–72). A live slot that is already fenced returns
  `Fenced`; only an unfenced live slot returns `Created`. Also, `Log::prepare` excludes a
  `Draining` respondent without counting it, but `genesis_step` can accept the final round with
  `K_S` created and two other `Created` replies (src/log/genesis.rs:80–107, law/src/segment.rs:713–729).
  Should the obligation preserve validation and fence precedence and describe retries only when
  another round is needed?
answer: (c7, 2026-12-04) Keep the existing precedence: validation, then fence, then drain. "Draining is definite" holds for a request that passed validation and is not fenced. Describe the retry only when another round is needed. No code change.

## HEADS-H2-previous-admission A keeper refuses a wrong `previous` definitely only when it holds `at - 1`; a contiguous append always holds it
status: written 34780587cf7334f1e977c46333ee5e09d1b483b2
answer (coordinator, 2026-12-04): the antecedent applies to every `Equivocated` refusal, not only the `previous` check: a keeper refuses `Equivocated` definitely iff it HOLDS the value compared (its chain at `previous_last` for the `previous` check; its held seal or chain at `last` for a Beacon) and the signed value differs. A Beacon that agrees at `previous_last` but signs a different `chain` at a held `last` is equivocation too. State the obligation over both comparisons. The keeper caller changes are now on main (809fbad6): prove against those branches.
files: law/src/segment.rs (`PreviousAdmission`, `previous_admission`, `previous_held`, `held_prefix`, `seal_span_valid`);
  keeper/src/core/{append.rs, fence.rs, live.rs} (`Segments::{append, beacon, repair}`, `Live::{admit_previous,
  evidence}`); verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/HEADS-v1.md H1, H2
obligation: (1) Verify, as shipped, the `ensures` of `previous_admission` (`Admit` iff `held && matches`,
  `Equivocation` iff `held && !matches`, `NotYet` iff `!held`), of `previous_held` (`out == (base <= at <= accepted
  + 1 && 1 <= at)`), and of `seal_span_valid`. (2) Prove `contiguous_holds_previous`: for all `base, accepted, at,
  len` with `base <= accepted + 1`, `held_prefix(accepted, at, len) is Some && base <= at && 1 <= at ==>
  previous_held(base, accepted, at, len)`, stated with `held_prefix`'s own `ensures`. So the "not yet" case of an
  append is exactly `Gap`, decided before the `previous` check. (3) Over the keeper step model (as `law_tests.rs`
  models the other steps), an Append, Beacon or Repair answered `Refused(Equivocated { .. })` returns no event
  and leaves the state unchanged, and is answered only when the keeper's chain at `seal.previous_last` was held
  and differs from `seal.previous`.
maps-to: logkeeper_law::{previous_admission, previous_held, seal_span_valid}; callers `Segments::{append, beacon,
  repair}` (keeper/src/core/{append.rs, fence.rs})
mutation-controls: admit-mismatch: file law/src/segment.rs, find `    } else if matches {\n        PreviousAdmission::Admit`
  replace with `    } else if true {\n        PreviousAdmission::Admit`, expect `{file: law/src/segment.rs, function:
  previous_admission, category: postcondition not satisfied}`; held-past-accepted: find `(at <= accepted || at -
  accepted == 1)` replace with `(at <= accepted || at - accepted <= 2)`, expect `{file: law/src/segment.rs,
  function: previous_held, category: postcondition not satisfied}`; caller control: keeper/src/core/tests.rs
  `a_keeper_refuses_a_wrong_previous_definitely` fails if the check is removed from `Segments::append`.
question: Does the held-and-different antecedent apply specifically to refusals from the
  `previous` check? HEADS-v1 H2 also has Beacons compare the held chain at `last` and check for
  equivocation against a held seal ending there. A Beacon can agree at `previous_last` and still
  have a different signed `chain` at the same end. The keeper caller changes are also pending
  after the contract-and-law commit `fc8c8db8`, so the precise refusal branches are not yet on main.
answer: (c7, 2026-12-04) Yes: the held-and-different antecedent covers the `previous` check. Beacon's same-end, different-`chain` comparison is a separate equivocation branch, also definite. State both branches once the keeper commits land.

## HEADS-H4-seal-link Seals that link pairwise form one hash chain under the writer key
status: written be600c2178a249fb4549ba4f045b06d03cbb14e4
files: law/src/segment.rs (`seal_link`, `seal_holds`); contract/src/segment.rs (`BatchSeal::{links_onto, holds}`);
  src/log/reads.rs (`Log::seals_after`, `checked_seals`); testkit/src/reference/reads.rs (`MemoryLog::seals_after`);
  verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/HEADS-v1.md H4
obligation: (1) Verify, as shipped, `seal_link`'s `ensures` (`out == (previous_last == prev_last && prev_last <
  last && linked)`) and `seal_holds`'s (`out == (previous_last < at && at <= last)`). (2) Prove `chain_of_links`:
  for a sequence of spans `s[0..n]` with `seal_link(s[i-1].last, s[i].last, s[i].previous_last, _)` for all `i >=
  1`, the spans are strictly ascending and disjoint, and every position in `(s[0].previous_last, s[n-1].last]` is
  held by exactly one `s[i]` (`seal_holds`). (3) State, as a model lemma over abstract digests, that if each link's
  `linked` is `s[i].previous == s[i-1].chain`, then `s[n-1].chain` determines every earlier `chain` up to a hash
  collision (the chain is a hash chain).
maps-to: logkeeper_law::{seal_link, seal_holds}; callers `BatchSeal::{links_onto, holds}` (contract/src/segment.rs),
  `Log::{seals_after, seal_holding}` (src/log/reads.rs)
mutation-controls: link-without-start: file law/src/segment.rs, find `    previous_last == prev_last && prev_last <
  last && linked\n}` replace with `    prev_last < last && linked\n}`, expect `{file: law/src/segment.rs, function:
  seal_link, category: postcondition not satisfied}`; holds-inclusive-start: find `    previous_last < at && at
  <= last\n}` replace with `    previous_last <= at && at <= last\n}`, expect `{file: law/src/segment.rs, function:
  seal_holds, category: postcondition not satisfied}`.

## HEADS-H7-equivocation Two seals of one writer key that disagree about a position are evident from the two seals alone
status: written 051295969f3932f7a8377432fa52ef2b5c489b4d
status: fixed e51e95c6, unrun
answer (coordinator, 2026-12-04): evidence must demonstrate the disagreement by itself. Return the held seal whose span overlaps the supplied one, here the covering `(1,3]`: by the shipped `seals_equivocate`, `(1,2]` vs `(1,3]` overlap (start 1 < end 2) and so equivocate, which is correct, since an honest writer's batches partition the segment. Fix `Live::evidence` (keeper/src/core/live.rs) to pick, among held seals, one with `seals_equivocate(supplied, held) == true` (prefer the one ending at `last`, else the covering one, else the one linking at `previous_last`), and return `held: None` only if no held seal equivocates with the supplied one. Prove the obligation with that rule: every `Equivocated` refusal's evidence pair satisfies `seals_equivocate`. A source lane implements the `Live::evidence` fix.
files: law/src/segment.rs (`SealSpan`, `seals_equivocate`); contract/src/segment.rs (`BatchSeal::equivocates`);
  verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/HEADS-v1.md H7
obligation: (1) Verify, as shipped, `seals_equivocate`'s `ensures`. (2) Prove `honest_never_equivocates`: model an
  honest writer as a partition of `(base - 1, end]` into batches, each with its `(previous_last, last, previous,
  chain)` where `previous` is the chain at `previous_last` and `chain` the chain at `last`; any two seals it signs
  (a seal is one batch, re-signed with any `commit`) give `seals_equivocate(..) == false`. (3) Prove
  `disagreement_is_evident`: if two seals' spans are not equal and not disjoint, or they share `last` and differ
  in `previous_last`, `previous` or `chain`, or one starts at the other's end with `previous` different from the
  other's `chain`, then `seals_equivocate(..) == true`, so no honest writer signed both. (4) Over the keeper
  model, a keeper's `Equivocated { held: Some(h) }` reply with the requester's seal `s` gives `h.equivocates(s)`
  or `s.links_onto`-failure evidence (`h` ends at `s.previous_last` with `h.chain != s.previous`).
note (2026-12-04, RTDB P29): the same-end, different-`previous` case is equivocation evidence. A writer that
  signs base -> A@1 and A -> B@2 and then re-signs B@2 with `previous = base` (span `(0, 2]`, or `(1, 2]` with
  another `previous`) signs two seals at `last = 2` that differ in `previous_last` or `previous`: case (1) of
  `seals_equivocate`, so the original B@2 alone, held by the keeper, is the `Equivocated { held }` evidence.
  `law::reseal_admission` is that case as the keeper's admission rule (HEADS-H8-reseal-keeps-previous).
maps-to: logkeeper_law::seals_equivocate; caller `BatchSeal::equivocates` (contract/src/segment.rs)
mutation-controls: resign-equivocates: file law/src/segment.rs, find `        !(a.previous_last == b.previous_last &&
  same_previous && same_chain)\n    } else if b.previous_last == a.last {` replace with `        !(same_previous &&
  same_chain)\n    } else if b.previous_last == a.last {`, expect `{file: law/src/segment.rs, function:
  seals_equivocate, category: postcondition not satisfied}`; overlap-missed: find `        start < end\n    }`
  replace with `        start + 1 < end\n    }`, expect the same diagnostic.
question: In a live keeper holding seals for `(0,1]` and `(1,3]`, Beacon can receive a validly signed
  seal `s` for `(1,2]` with the correct `previous` at 1 but a wrong chain at 2. The held-tip check
  refuses it (keeper/src/core/append.rs:136–139). With no seal ending at 2, `Live::evidence` returns
  the seal ending at 1 (keeper/src/core/live.rs:76–82). These two seals link successfully and do
  not equivocate. Should that branch return the covering seal `(1,3]` as evidence, or return
  `held: None` unless the supplied pair demonstrates the disagreement?
answer: (c7, 2026-12-04) FIX: return `held: None` unless the supplied pair demonstrates the disagreement from the two seals alone. The covering (1,3] seal does not show chain@2, so it is not evidence. The keeper still refuses `s` from its records (the held-tip check); it only cannot attach equivocation proof. Never return a pair that links cleanly.

question: The overlap control uses `start < end && end - start > 1` to miss exactly one-position
  overlaps. The proposed `start + 1` also overflows at `u64::MAX` for inputs allowed by the law's
  contract, adding a separate diagnostic.
answer: (c7, 2026-12-04) Accepted: the `end - start > 1` form.

## HEADS-lean-batch-payload Model the `SignKind::Batch` payload with `previous_last` and `previous`
status: written 1393d792378b6e4c4229ee57c33deef9ef9a9896
status: fixed 6253ce9f, unrun
files: verification/lean/Logkeeper/Ideal/System.lean (`Evidence.committed`, the batch seal); contract/src/segment.rs
  (`BatchSeal::payload`, `BATCH_SEAL_BYTES`); contract/src/sign.rs (`SignKind::Batch` context
  `logkeeper/batch/v2\0`); docs/endgame/HEADS-v1.md H1, H7
obligation: The Lean model has no byte-level seal yet: `Evidence.committed S` stands for "the writer's batch seal
  at exactly `through`". Add a `BatchSeal` structure `{ last, previousLast, previous, chain, commit }` signed over
  `(segment, last, previousLast, previous, chain, commit)` under `Batch` (injective payload: two seals with the
  same signature bytes under one key agree on every field), make `Evidence.committed` carry it, and restate
  the checkpoint-acceptance theorems with it (`last = through`, `chain` the chain at `through`, `commit ≥
  through`). Prove `seal_chain_injective`: two accepted seals of one segment with equal `last` and equal
  `chain` have equal `previous` (or they equivocate, H7). Re-run every Lean theorem that names
  `Evidence.committed`.
maps-to: Lean `Logkeeper.Ideal.System.Evidence`, `Checkpoint`; Rust `BatchSeal::payload`, `Checkpoint::verify_evidence`
mutation-controls: none (Lean); payload-order control: changing the field order in `BatchSeal::payload` must break
  contract/tests/log.rs `seal_chain_links_and_a_forged_chain_equivocates` (signature verification).

question: The named Rust regression signs and verifies with the same `BatchSeal::payload` function
  (contract/src/segment.rs:338–357, contract/tests/log.rs:591–608). It checks that changing fields
  invalidates a signature, but a permutation of the payload field order changes sign and verify
  together. An independently encoded reference payload or fixed signature is needed for the
  payload-order negative control.
answer: (c7, 2026-12-04) FIX: add an independent known-answer vector: a fixed key and fields, with the expected payload bytes and signature as literals, encoded by hand in the test, not via `BatchSeal::payload`. A field-order permutation then breaks it: that is the negative control.

## HEADS-reverify-seal-areas Re-run the Verus areas and TRACE rows that bind seal checks
status: deferred until final verification
files: verification/verus/log_rules/{proof.rs, laws.rs, area.json}; law/src/segment.rs (`seal_covers`,
  `repair_keeps`, `admits_append`); law/src/acceptance.rs (the checkpoint and committed-seal rules);
  keeper/src/core/{append.rs, fence.rs}; docs/endgame/TRACE.md § HEADS-v1
obligation: No existing Verus-bound function changed its signature: `seal_covers`, `repair_keeps`, `admits_append`
  and the acceptance rules keep their scalar inputs, and their callers now also pass seals that carry
  `previous_last` and `previous`. Re-run `log_rules` in full (`python3 verification/verus/run.py log_rules`) with
  its controls. Its `min_verified_functions` must rise by the six HEADS functions (`previous_admission`,
  `previous_held`, `seal_span_valid`, `seal_holds`, `seal_link`, `seals_equivocate`); raise the floor in
  `area.json` once the run shows the new count. Then mark the TRACE § HEADS-v1 rows "verified" with the run's
  commit.
maps-to: verification/verus/log_rules (whole area)
mutation-controls: the area's existing controls, unchanged; plus those of HEADS-H2, HEADS-H4 and HEADS-H7.
deferred: The proof brief reserves all prover runs for the end. The binding check resolves all six HEADS
  functions and controls, and the configured floor includes their additions. The final run must confirm the
  count and diagnostics before the TRACE rows can be marked verified.

## HEADS-H8-reseal-keeps-previous A re-signature of a batch end keeps that end's `previous_last` and `previous`
status: written 2cccaa4da3ec07f96693c463e9206ef19ec23087
status: fixed a5feb0d3, unrun
answer (coordinator, 2026-12-04): duplicate Append must check the held end immediately after signature verification, exactly as Beacon does: a validly signed duplicate whose seal differs from the held seal at that end in `previous_last`, `previous` OR `chain` is refused `Equivocated{held: original}` and its seal is not noted. A source fix is landing (keeper/src/core/append.rs); prove the obligation with that precedence.
files: law/src/segment.rs (`ResealAdmission`, `reseal_admission`, `seals_equivocate`); contract/src/segment.rs
  (`BatchSeal::reseals`); keeper/src/core/{append.rs, live.rs} (`Segments::{append, beacon}`,
  `Live::reseal_conflict`); src/writer.rs (`BatchEnd::seal`); src/writer/lanes.rs (`WriterCore::deliver_commits`);
  verification/verus/log_rules/{proof.rs, area.json}; docs/endgame/HEADS-v1.md H1, H2
obligation: (1) Verify, as shipped, `reseal_admission`'s `ensures` (`Admit` iff `sent_previous_last ==
  held_previous_last && same_previous && same_chain`, `Equivocation` iff any differs). (2) Prove
  `reseal_refusal_is_evidence`: for spans `held` and `sent` with `held.last == sent.last`,
  `reseal_admission(held.previous_last, sent.previous_last, p, c) == Equivocation` iff
  `seals_equivocate(held, sent, p, c, _, _)`, so a keeper's `Equivocated { held: Some(h) }` for a seal at a held
  end has `h.equivocates(s)`. (3) Over the keeper step model, a Beacon or duplicate Append whose seal ends at a
  held seal's `last` with another `previous_last`, `previous` or `chain` is refused `Equivocated { held:
  Some(original) }`, returns no event and leaves the state unchanged; one that keeps all three (any `commit`) is
  admitted. RTDB P29's case: base -> A@1, A -> B@2, B@2 re-signed with `previous = base` is refused.
maps-to: logkeeper_law::reseal_admission; callers `BatchSeal::reseals` (contract/src/segment.rs),
  `Live::reseal_conflict` (keeper/src/core/live.rs), `BatchEnd::keeps` (src/writer.rs)
mutation-controls: reseal-drops-previous: file law/src/segment.rs, find `    if held_previous_last ==
  sent_previous_last && same_previous && same_chain {` replace with `    if held_previous_last ==
  sent_previous_last && same_chain {`, expect `{file: law/src/segment.rs, function: reseal_admission, category:
  postcondition not satisfied}` twice (both `ensures` clauses); caller controls: keeper/src/core/tests.rs
  `a_reseal_with_another_previous_is_equivocation` fails if `Live::reseal_conflict` is removed from
  `Segments::beacon`, and contract/tests/log.rs `a_reseal_keeps_its_ends_previous` fails if `BatchSeal::reseals`
  ignores `previous`.
question: Duplicate Append calls `reseal_conflict` only if `previous` is admitted and the end chain
  already matches (keeper/src/core/append.rs:35–57). An authorized duplicate of a held batch with
  identical records, the original `previous_last` and `previous`, and a valid signature over a
  different `chain` takes the fallback `Accepted` path without noting the seal. Beacon checks
  `reseal_conflict` first (lines 130–139). Should duplicate Append check the held end immediately
  after signature verification, as Beacon does, or should the obligation describe this path's
  existing precedence?
answer: (c7, 2026-12-04) FIX: duplicate Append checks the held seal at the end immediately after signature verification, as Beacon does, BEFORE the records-match fallback. An authorized duplicate whose signed `chain` differs is equivocation (`Equivocated{held}`), never `Accepted`.

## HEADS-equivocation-reaches-writer An append reports equivocation, and definitely only when no member can hold the batch
status: written c0b5839ee53a53ea279c5707bd7a8ad1f5c82a74
files: law/src/segment.rs (`EquivocationReport`, `append_equivocation`, its `ensures`; `append_outcome` unchanged);
  verification/verus/log_rules/{laws.rs, area.json}; src/writer/append.rs (`WriterCore::classify`);
  docs/endgame/HEADS-v1.md "Equivocation reaches the writer", API-v1.md §5.2
obligation: (1) Verify, as shipped, `pub fn append_equivocation(sent: bool, any_held: bool, any_equivocated:
  bool) -> EquivocationReport` (module `segment`, already in the harness) and its `ensures`: `!(sent &&
  any_equivocated) ==> NotSeen`; `sent && any_equivocated && !any_held ==> Definite`; `sent && any_equivocated &&
  any_held ==> Unknown`; `Definite ==> sent && !any_held`. `append_outcome` and its `ensures` are unchanged and must
  still verify. (2) Add the law `append_equivocation_definite_only_if_nothing_held(sent, any_held, any_equivocated,
  any_fenced, any_expired)`: `append_equivocation(..) == Definite` implies `!sent || !any_held`, the same
  antecedent as `append_outcome_definite_only_if_nothing_held`; and `sent && any_equivocated` implies
  `append_equivocation(..) != NotSeen` (an equivocation after a send is always reported). Raise
  `min_verified_functions` by 2, counted on the run. The caller passes `any_held` exactly as for `append_outcome`
  (a member that accepted, even short, or never answered); an `Equivocated` member is a refusal, so not held.
maps-to: logkeeper_law::append_equivocation (law/src/segment.rs); its caller `WriterCore::classify`
  (src/writer/append.rs), which returns `WriteError::Definite(Refusal::Equivocated { held, sent })` on
  `Definite` and `WriteError::Unknown(Unknown { cause: UnknownCause::Equivocated { held, sent } })` on `Unknown`
mutation-controls: equivocation-unknown-as-definite: file law/src/segment.rs, find `    } else if any_held {\n
  EquivocationReport::Unknown\n    } else {` replace `    } else if false {` for the first line (ignores
  `any_held`), expect `{file: law/src/segment.rs, function: append_equivocation, category: postcondition not
  satisfied}`; min_verified_functions one below the new floor.

## HEADS-recovery-bound Recovery stops at the held seal

status: written 077272367dac70b70d9106ae6a49b9d328f69456

Verify `logkeeper_law::recovery_bound` in `law/src/segment.rs` as shipped. It returns `Some(held.last)` exactly
when `held.previous_last` equals the verified tip, `held.last` strictly advances it, and `held.previous`
equals its chain digest. Otherwise it returns `None`. Compose with `seal_link` by induction over verified
pages from a genesis or checkpoint anchor. A successful extension closes exactly at the held seal and covers
every intervening position without skipping a link. Changing the digest comparison to unconditional `true`
must violate the refusal postcondition.

The client uses this at `src/log/recovery_bound.rs::Log::read_held_chain` after checking each member's seal
pages against its ciphertext. Show that any successful `Log::recovery_bound` has this witness on distinct
keepers forming a quorum, even when another member serves a different signed history at the same end.

## S8-checkpoint-replay Keeper WAL cut and checkpoint replay

status: written ed0d10e499247410fbde78403a84597c9f0e91bc

Files: `keeper/src/store/{wal,checkpoint,format}.rs`, SCALE-v1 "Keeper WAL and group commit".

Show that at every crash point, loading CRC-checked slot images and replaying uncovered frames
recovers a prefix containing all acknowledged events. Include a crash after a subset of the slot
renames, after the cut rename but before the directory sync, and during covered-generation
unlink. An early slot image skips covered events only for its own ID. Its deletion marker
must remain until the global cut is durable. Commit floors replay independently of the
per-slot skip. A complete frame with a bad checksum or a gap in the uncovered generations
refuses startup. Move generation unlink ahead of cut publication as a negative control.

## S8-tombstone-retirement A retired ID cannot admit a late append

status: written a33d0196df960e245bb3fbd5bb66e72da4c2488a

Files: `keeper/src/core/retention.rs`, `keeper/src/store/{change,commit,checkpoint,wal}.rs`,
`src/log/{genesis,reads}.rs`, `src/writer/{append,pipeline}.rs`, HEADS-v1 "Keeper tombstone retirement".

For each absent slot admitted by Genesis, prove that its time is inside the admission window
and greater than the durable retirement floor. Dropping the tombstone durably includes its
issue time in that floor. Replaying the same Genesis is refused after retirement, including
with wall-clock rollback and after deleting covered WAL generations. A different issue time
commits to a different segment ID and cannot authorize an old batch. Compose the local rule
with quorum intersection and SEALREC-v1. At steady wall-clock progress the tombstone becomes
eligible at issue time plus `D_SEG` or earlier if the durable floor advances past it. On a
missing slot, prove that the client only derives `Fenced` from fence evidence and keeps a
post-send ambiguous outcome whenever a member may have stored the append. Remove the floor
comparison as a negative control.

## S8-group-commit Group sync covers acknowledgements and read publication

status: written d580007e6543f33ea2612a8718495aaaf568dc27

Files: `keeper/src/store/{commit,wal,witness}.rs`, SCALE-v1 "Keeper WAL and group commit".

Show that the decision order, WAL order and published event order agree. Every reply that
observes a pending same-slot change waits for the ticket covering it, including a duplicate
that generated no event. A successful data sync covers every event through its batch ticket.
A failed write or sync publishes none of the batch and stops later decisions. A read
linearizes at a published prefix and takes no lock used during WAL or witness I/O. Show that
a witness reply announces only a durably written time or the same already durable time.
Move read publication before data sync as a negative control.

question: `flush` returns a WAL write or sync error with the queue mutex released. `run` then
  waits for an in-flight checkpoint before the worker records `queue.failed`. During that
  interval `decide` can pass `queue.result()` and stage a later mutation, or return an
  eventless reply for an unrelated slot. Should decisions stop at the queue failure latch,
  or must source close this interval to satisfy the stated failure boundary?
answered: `flush` holds the queue mutex through the WAL write and data sync. On either error
  it records `queue.failed` and wakes ticket waiters before releasing the mutex, so `decide`
  refuses even while the worker is waiting for a checkpoint. The regression
  `failed_sync_stops_decisions_while_a_checkpoint_is_in_flight` injects a sync error while
  holding the checkpoint open and requires refusal of an eventless duplicate on another slot.
mutation-controls: Release the queue mutex before setting `queue.failed` and defer the latch
  to the worker after it joins the checkpoint. The duplicate must expose the reopened interval.

## S2-advance-continuity Verified feed evidence links to a database cut
status: written baa5c23dd52d42d02686b8042283dfd0bab91d45
files: contract/src/advances.rs; src/log/advances.rs; keeper/src/advances/owner.rs; docs/endgame/SPEC.md §11
obligation: Every entry returned by `PoolFeed::advances` is bound to the requested scope and feed-key interval and its
  genesis-derived segment id and verifies under that genesis's segment key. For entries verified for
  the same segment, `links_onto` implies either that the supplied predecessor position and digest
  equal the cursor's end and digest, or that the two seals bind an identical span and end and the
  second commit is strictly greater. Transport order and a valid signature cannot replace the
  database's continuity or authority check.
maps-to: `SealAdvance::{verifies, links_onto}`, `PoolFeed::advances`, `Log::advances_from`
mutation-controls: Drop the genesis-id or signature check, or compare the previous position without the
  previous digest. Each mutation must break its corresponding statement.

## S2-advance-retirement No silent keeper feed gap
status: written 7da9771431ddde0e9c0c0792d4bcccf0d2079a9d
files: keeper/src/core/apply.rs; keeper/src/advances.rs; keeper/src/advances/outbox.rs; keeper/src/store/{advance_checkpoint,checkpoint,change,commit,wal}.rs; docs/endgame/SPEC.md §11
obligation: Each published live Append that advances the held end, or admitted seal note that raises
  commit, contributes exactly one sequence entry. The ordered retention index is the suffix above
  the floor. A successful read contains the first requested scope entries after its input cursor,
  up to the limit. Its next cursor cannot move past an omitted entry of the requested range.
  A foreign store incarnation or out-of-range offset returns `OutboxRead::Gap` with the
  floor. A different stream or source is invalid input. Checkpoint publication and WAL replay,
  including when a per-slot image is ahead of the global cut, preserve the bounded stream and
  floor. A fresh store incarnation retires every outbox position from the previous one.
maps-to: `Segments::event_advance`, `AdvanceFeed::{record_at, evict_shard, select_outbox}`, `Checkpoint::{save, load}`, WAL replay
mutation-controls: Ignore the floor, advance to the high-water mark after a full nonempty page, or
  skip feed replay along with a covered slot event. Each mutation must break the no-gap statement.


## S2-feed-key-birth Birth keys survive every seal and are bound by writer signatures
status: written 4668b8c6999703ae780761acfcb77c8e661c42e6
files: contract/src/{feed_key,genesis,head,segment}.rs; src/log/{heads,heads/seal,genesis}.rs
obligation: From a successful birth, every successful CAS of that head preserves its feed key,
  including parking, waking, fencing and rolling. Each installed segment copies this key.
  The segment id commits to the key, so a valid batch seal cannot validate under a header
  with a different feed key, under the segment hash and signature assumptions.
maps-to: `Log::adopt_keyed`, `Log::seal_steps`, `Log::prepare`, `SegmentHeader::{put, id}`
mutation-controls: Remove the feed key from the canonical segment header or rederive the key from
  database id while waking. The binding or preservation obligation must fail, respectively.

## SPLIT-transition A split seals exactly the terminal cut

status: written 8dd2cbdb03c328dc77d834603b1cf3f349572c4c
files: law/src/head.rs; contract/src/verify.rs; src/log/heads/seal.rs; testkit/src/reference/heads.rs
obligation: For Hot, Split has the same pre-fence and no-quorum effects as Terminal and can settle
  only at the quorum's recovered cut. For Cold, it can settle only at the parked cut without a
  fence. The effect carries the Split kind. Once settled, every next shape is refused Ended.
  The client and the reference retain the fence certificate or parked basis at that cut.
maps-to: `transition`, `split_end`, `Log::seal_steps`, `MemoryLog::seal`
mutation-controls: Admit an expected end different from the recovered cut, or allow a split to wake.

## SPLIT-successors Bounded successor digests survive the head CAS and replay

status: written aaa5443b1f5a7341786fdac9807774264aff937b
files: law/src/head.rs; contract/src/{head,verify}.rs; src/log/heads/seal.rs; testkit/src/reference/heads.rs
obligation: Changing successor metadata at a fixed expected cut leaves the projection into
  `law::transition` unchanged. The contract refuses an oversized list, a repeated identity or
  a parent identity before any fence or head change. Each admitted pair contributes only its
  canonical `DbRef` and 32 opaque digest bytes to the settled head's split payload. The codec
  preserves caller order and refuses earlier formats and malformed records. Replay recognizes
  exactly the same cut and ordered pairs, including each digest.
maps-to: `Next::shape`, `transition`, `Ending::{check_metadata, settled_by}`, `HeadRecord::{bytes, decode}`
mutation-controls: Drop the pool-independent identity check, admit the v19 head tag, insert a
  filter length into the new pair layout, or ignore a digest when matching replay.

## SPLIT-source A settled split refuses source operations before sending

status: written f6ca19973f4de368d1c0b4c984b532d7f3b8b0b1
files: src/log/{mod,heads/seal,segment_io,maintenance}.rs; src/writer/{append,pipeline}.rs; testkit/src/reference/{heads,writer,maintenance,world}.rs
obligation: A source call invoked after a committed split observes the irreversible split or
  refuses before sending if the authority read fails. Appends, fences and seals that observe
  the split return definite Ended with the current head. Reseal yields no writer. For calls
  that overlap the split, fencing and quorum intersection preserve the cut and an ambiguous
  keeper outcome remains Unknown when a keeper may hold what was sent.
maps-to: `HeadAuthority::check_split_open`, `WriterCore::{send, dispatch}`, `Log::{fence, seal_steps, reseal_segment}`
mutation-controls: Remove the append authority check or let an ended reseal return its writer.

## SPLIT-anchor The fenced split header anchors its final segment

status: written 18640399581abd0d0595ba039a02b771b1b4f7aa
files: contract/src/{head,roles}.rs; src/log/reads.rs; verification/lean/Logkeeper/Split/Anchor.lean
obligation: A rootless split anchors only at the genesis whose id the sealed checkpoint binds.
  The feed follows predecessor links from that genesis. Reads of the final segment use the
  verified split end as the committed cap. A parked split reports its carried cut as history.
maps-to: `Head::split_segment`, `feed_via`, `SegmentReader::{genesis, find_recorded_end, read}`;
  `rootless_split_start_binds_genesis`, `feed_fetch_preserves_checked_link`, `split_read_never_yields_above_end`.
mutation-controls: Accept a keeper Describe with a different genesis id, or return a record above the split end.

## PLAIN-H1 Honest append signs the ciphertext chain and the plaintext root of one batch
status: written 1341a6e47cc59de6e47249b3e82523bc6f352c84
files: contract/src/{segment,plain}.rs; src/writer/append.rs; src/writer.rs; docs/endgame/HEADS-v1.md H1
obligation: An honest append starting at `at` signs v3 at exactly its span `(at - 1, last]`. Its
  root equals the RFC 6962-shaped root recomputed from the identical ordered caller commitments
  stored beside the encrypted records, at the same LSNs. Re-signing maintains span, `previous`,
  `chain` and `plain_root`. Commit publication re-signs an acknowledged batch end.
maps-to: `WriterCore::{send, dispatch, deliver_commits}`, `BatchEnd::seal`, `BatchSeal::reseals`
mutation-controls: replace the appended root by the empty root, or replace the acknowledged
  batch's stored root during re-signing. Each mutation violates the signed batch invariant.

## PLAIN-H7 Equivocation over the signed v3 payload
status: written 575487d5eb90d18cf4b657c514614afaab135751
files: contract/src/segment.rs; law/src/segment.rs; verification/verus/log_rules/; docs/endgame/HEADS-v1.md H7
obligation: Restate HEADS-H7-equivocation and HEADS-H8-reseal-keeps-previous for v3. For any two
  verified seals under the same segment key at one end, a disagreement in `previous_last`,
  `previous`, `chain` or `plain_root` is equivocation. Commit changes alone remain valid reseals.
  Adjacent and overlapping spans retain H7's existing rules. The pure law's same-end equality
  argument includes equality of both digests. A root mismatch alone carries no second signed seal.
maps-to: `BatchSeal::{equivocates,reseals}`, `Live::reseal_conflict`
mutation-controls: remove the `plain_root` comparison from either contract method and exhibit
  same-range, same-chain seals with different roots.

## PLAIN-lean-batch-v3 Model the batch v3 signing bytes
status: written 5d52132ed6628c5074d30a9900fdb758b522bc23
files: contract/src/{segment,sign}.rs; contract/tests/log.rs; verification/lean/
obligation: Supersede HEADS-lean-batch-payload with `logkeeper/batch/v3\0` and a 136-byte big-endian
  payload `segment ‖ last ‖ previous_last ‖ previous ‖ chain ‖ plain_root ‖ commit`. Model the
  ordered 184-byte seal encoding and recheck all seal, checkpoint, recovery and equivocation
  theorems under the amended payload. Match the independent three-leaf and empty-root vectors.
maps-to: `SignKind::context`, `BatchSeal::{payload,payload_of,put,decode}`
mutation-controls: omit or reorder the root in the signing payload. The v3 vector must disagree.

## PLAIN-leaf-index A verified path binds the commitment to one signed position
status: written 1afc8967885ab00ff59193a830ac94e2ded90eb1
files: contract/src/plain.rs; docs/endgame/HEADS-v1.md "Plaintext commitments"
obligation: Under SHA-256 collision resistance and Ed25519 unforgeability, the distinct leaf,
  node and empty domains separate their encodings. Verification uses the signed size and
  `lsn - (previous_last + 1)`; the path index equals that offset and its sibling count and
  ordering match the RFC 6962 tree. A witness for one LSN cannot be replayed at another. The
  verification inputs contain a public genesis signing key and no segment data key.
maps-to: `leaf`, `node`, `split`, `fold_path`, `BatchSeal::verifies_plain_commitment`
mutation-controls: omit the LSN bytes from the leaf, remove the explicit index check, or ignore
  extra siblings. The corresponding position, shape or exact-consumption property must fail.

## PLAIN-reader Every admitted batch matches the stored commitments
status: written cff5a4717956091690e8f7c4e17d32739133f14b
files: keeper/src/core/{append,apply,fence,live,read}.rs; keeper/src/store/{checkpoint,wal}.rs;
  src/log/{reads,maintenance/fence}.rs; testkit/src/reference/reads.rs
obligation: Append, repair and replay cannot admit a record in the absence of matching signed
  plaintext coverage. When a batch's commitments are available, every serving or restoring reader
  recomputes its root before accepting that batch. A mismatch refuses it on the writer-fault
  path, or refuses local store recovery before publication. Trim moves the same commitments to
  the retained prefix, and compaction/reopen preserve the exact batch spans and commitment order,
  so proofs for neighbours remain available after trim.
maps-to: `Live::{check_plain,check_state_plain,check_plain_extension,trim}`, `Segments::{read,plain_batch,replay_slot}`,
  `read_live`, `checked_seals`, `Log::plain_batch`
mutation-controls: skip the structural check in each reader, mutate a commitment without altering
  its ciphertext or signed seal, and require refusal. Discard the trimmed prefix and require the
  three-record retention regression to fail after restart. Skip the restored tip check while retaining
  the signed-watermark check. The corrupted checkpoint then reopens and fails the regression.

question: `read_live` copies `state.tip` into the restored slot without checking it. In a valid
  nonempty slot image, change only the tip's `plain_root` in the State frame and recompute
  that frame's CRC. The seal map and `state.signed` remain valid and pass the existing
  checks, so startup publishes the slot even though the restored tip disagrees with its
  available commitments. Should reopen run `check_state_plain` for the tip as well as
  the signed watermark before publishing the slot?
answered: `read_live` runs `Live::check_state_plain` before returning the restored slot. A
  mismatch in the tip or signed watermark refuses local recovery with invalid data. The
  regression `reopen_refuses_a_checkpoint_with_a_mismatching_tip_root` changes only the tip
  root in the State frame and recomputes that frame's CRC.

## PLAIN-covered-wal Slot coverage cannot bypass the retained WAL frame check
status: written 51dc8dfa613cd6eb07ffebf30a9ac70c6148c0fe
files: keeper/src/store/{change,checkpoint,wal}.rs
obligation: If a slot image covers a frame above the global WAL cut, replay checks every complete
  batch in that frame against its signed root before publishing an advance. A mismatch fails
  reopening even though the slot mutation would have been skipped.
maps-to: `Change::apply`, `check_covered_frame`
mutation-controls: Remove `check_covered_frame` from the covered replay path. The regression with
  a modified commitment in a covered frame must fail to refuse it.

## HEAD-ANNEX-transition An annex CAS preserves the head and serializes with seals
status: written ffe253f0d2a1301d2f928b51cc40d53bf421a4f5
files: law/src/head.rs; contract/src/head.rs; src/log/heads.rs; src/log/heads/seal.rs;
  testkit/src/reference/heads.rs; docs/endgame/HEADS-v1.md "Head annex"
obligation: `SetAnnex` yields `KeepHead` only on Hot or Cold with `Recovered::NotRun`, and
  any End refuses it. An admitted write uses the full observed tag and increments the version
  once without changing lifecycle state, seal nonce or writer installation epoch. Only an
  annex no larger than `MAX_HEAD_ANNEX` can enter the register. A seal copies the annex of the
  version its successful CAS replaces. With an annex-only CAS winner, a seal retries from a
  newer observation even when the annex bytes are identical. An ambiguous seal can recognize
  its nonce through later annex writes without attributing their version to its writer. An
  ambiguous annex may report settlement only after observing the requested bytes at an
  advanced version. The annex transition generates no keeper or lifecycle event.
  A seal's retry after an annex-only race re-issues the IDENTICAL head transition at the new
  version with only the annex carried forward; if anything other than the annex differs between
  the seal's expected head and the current head, the seal fails as before (design partner,
  2026-12-05).
maps-to: `transition`, `HeadRecord::decode`, `Versioned<Head>::differs_only_by_annex`,
  `HeadAuthority::{set_annex,put_head}`, `Log::{seal_steps,seal_attempt}`, `MemoryLog::set_annex`
mutation-controls: In law/src/head.rs change the Hot `SetAnnex` arm for `Recovered::NotRun`
  from `KeepHead` to `Fence` and require the open-head self-transition assertion to fail.
  In src/log/heads/seal.rs construct the CAS record with an empty annex or skip the retry
  after an annex-only win and require the carryover or retry regression to fail.
  In src/log/heads.rs change the nonce in `set_annex` or remove the byte equality from
  ambiguous annex settlement and require the corresponding register regression to fail.
  In src/log/heads/seal.rs retry when `differs_only_by_annex` is false and require the
  non-annex-change seal regression to fail.

## W2d-successor-admission A seal plan refines the admission table
status: written 48500897fcb4d22fd6c66dd6f3615309a602a03d
files: src/seal_plan.rs; law/src/head.rs
obligation: For checked inputs, prove that each refusal and effect of `successor`
  agrees with `law::transition`. A fence is requested only for a Hot head before
  it recovers. NoQuorum permits declared loss only with covering evidence. An
  End head returns the observed version and annex in its refusal.
maps-to: `successor`, `admission`, `law::transition`
mutation-controls: Admit loss after a successful fence or substitute a fresh
  observation in an Ended refusal. Each mutation must fail its obligation.

## W2d-successor-effects A seal plan carries the cut into the committed head
status: written 1f2f8367a56d7115ee069d3cea77809ec218b8da
files: src/seal_plan.rs; src/log/heads/seal.rs; testkit/src/reference/heads.rs
obligation: Prove that a plan either supplies the complete settled head or
  requests exactly the genesis or birth lookup needed to complete it. A hot
  install inherits the recovered predecessor cut, certificate and seal. Park,
  Moved, Terminal and Split preserve the admitted cut and its evidence. Reroot
  preserves the previous checkpoint and extends its chain. A loss uses its
  verified durable checkpoint or the birth walk's durable point, with Empty
  as the bounded walk's unavailable-predecessor fallback.
maps-to: `cold_successor`, `fenced_successor`, `BirthLoss::{step,finish}`
mutation-controls: Drop the certificate from a park, change its masking fold, or
  use a lost segment's volatile end as its durable point. Each mutation must fail
  its obligation.
obligation (added per the ruling and eeb6b497): a seal never commits a head that
  `Head::check_basis` rejects (`check_planned` before the CAS); a walked loss
  that discovers a checkpoint commits it only with its fetched root; an End
  (Terminal, Moved, Split) over a Cold `Lost` basis carries the same durable
  point and evidence and passes the End rules whenever the Cold head passed its
  own. Added controls: an End that drops the loss evidence (the mutation control
  for this clause, since no Rust mutation mechanism covers `check_basis`), and a
  walked checkpoint settled without its root.
proof: verification/lean/Logkeeper/SealPlan.lean. Shape: `commit_settled`,
  `fence_only_unfenced_hot`, `find_birth_only_uncheckpointed_loss`; install:
  `hot_install_inherits`; park and ends: `park_preserves_cut` (`ParkLaw`),
  `moved_preserves_cut`, `terminal_preserves_cut`, `split_preserves_cut`
  (`FencedEndLaw`), `cold_end_preserves`, `cold_lost_end_admitted`; reroot:
  `reroot_extends`, `cold_reroot_commits`; loss: `loss_with_checkpoint*`,
  `loss_without_checkpoint_walks`, `finish_verified`, `finish_unverified`,
  `finish_birth_basis`, `finish_root_rule`, `finish_end_rules`, `walk_durable`
  (`Records`, `unrecorded_volatile_end`); guard: `seal_never_commits_rejected`.
  Controls: `control_park_drops_certificate`, `control_park_masking_fold`,
  `control_volatile_end`, `control_end_drops_evidence`,
  `control_finish_without_root`. Regressions bound: contract/tests/log.rs
  `successor_carries_the_recovered_certificate_and_cut_into_a_park`,
  `a_loss_after_a_checkpointed_wake_settles_on_the_fetched_root_or_the_birth_basis`,
  `the_seal_guard_refuses_a_planned_head_that_fails_its_basis_check`,
  `an_end_of_a_cold_head_born_after_a_loss_carries_its_loss_evidence`;
  tests/log/declared_loss.rs
  `a_loss_after_waking_from_a_parked_head_keeps_its_fetched_root_or_falls_back_to_empty`,
  `an_end_of_a_cold_head_born_after_a_declared_loss_keeps_its_evidence`.

question (answered): What is the settlement rule when a covered loss with `durable: None` follows a
  wake from a checkpointed Cold head? `cold_successor` installs a
  `Predecessor::Checkpoint`, so `BirthLoss::step` finds that checkpoint even
  without any predecessor fetch. `BirthLoss::finish` sets `root: None`, and both
  seal implementations can commit the resulting `Lost` head.
  `Head::check_basis` then returns `InvalidBasis` for the checkpoint-backed
  `Lost` basis. API-v1 §4.2 describes using the durable checkpoint's fetched root,
  while SPEC §9 describes the omitted-checkpoint fallback as `Empty` or `Fork`.
  Should the walker verify and fetch the discovered checkpoint before CAS, or
  continue to an `Empty` or `Fork` birth basis?
ruling (logkeeper-c7, 2026-12-07): A seal must never commit a head that `Head::check_basis` rejects, so the current path is a defect. If the walker discovers a durable checkpoint, it verifies the checkpoint and fetches its root before the CAS, giving a checkpoint-backed Lost basis with that root (API-v1 §4.2). The SPEC §9 `Empty` or `Fork` fallback applies only when no durable checkpoint is discoverable, or when its verification or fetch fails definitely. Both seal implementations run `check_basis` on the planned head before the CAS. The source fix is routed; this task stays blocked on it.
fix (2026-12-07, `fix(seal): settle a walked loss on its checkpoint's fetched root`): `BirthLoss::finish(db, durable, verifier, roots)` verifies and fetches a discovered checkpoint (else `Empty`, or the walk's `Fork`), and both seals run `check_planned` before the CAS; regressions `a_loss_after_a_checkpointed_wake_settles_on_the_fetched_root_or_the_birth_basis` and `the_seal_guard_refuses_a_planned_head_that_fails_its_basis_check` (contract/tests/log.rs), `a_loss_after_waking_from_a_parked_head_keeps_its_fetched_root_or_falls_back_to_empty` (tests/log/declared_loss.rs), `a_loss_after_waking_from_a_parked_head_settles_on_its_root_or_the_birth_basis` (testkit/src/reference/faults/tests.rs).
fix (2026-12-07, `fix(seal): carry a cold head's loss evidence into its end`, design-partner ruling: the basis is a fact about the database's origin, and ending it does not change that): the guard above refused a Cold head born over `RootBasis::Lost` and then ended `Terminal`, `Moved` or `Split` with `UnprovenLoss`. `cold_successor` already copies the basis, so the End carries the same `RootBasis::Lost` and the same verified evidence, with no re-base and no wake. `Head::check_basis` now requires a `Lost` basis under a `Lost` cause, and admits a `Lost` basis under any other cause iff its evidence verifies, the check that admitted the Cold head; without it the result stays `UnprovenLoss`. `fenced_successor` needs no change: a Hot head carries no basis, and its ends seal a fresh fence checkpoint. Regressions `an_end_of_a_cold_head_born_after_a_loss_carries_its_loss_evidence` (also the mutation control: the planned End's basis must equal the Cold head's), `an_end_cause_disagreeing_with_its_basis_is_refused` and `the_seal_guard_refuses_a_planned_head_that_fails_its_basis_check` (contract/tests/log.rs), `an_end_of_a_cold_head_born_after_a_declared_loss_keeps_its_evidence` (tests/log/declared_loss.rs), and `an_end_of_a_cold_head_born_after_a_loss_keeps_its_loss_evidence` (testkit/src/reference/faults/tests.rs).

## W4d-local-segments Local segment states and bounded fence caching
status: written 570fedd2a7c0783afcee304a956aa3024a16408a
files: src/log/local.rs; src/log/heads/seal.rs; src/log/reads.rs; src/log/maintenance.rs
obligation: A segment has one local state. A winning head CAS may take the
  old writer and record its recovered end. A concurrent read cannot displace
  the writer, and releasing that writer cannot remove a recorded end.
  Only a certified or head-recorded end can enter the bounded FIFO. Eviction
  may require finding the end again from the register and its reachable
  lineage. Dropping the key forgets the cache entry. Orphan collection uses
  the key listing for the target database and retains a local orphan's base
  guard across failed or concurrent collection attempts.
maps-to: `LocalSegments::{settle,release,remember_retired_end,forget_end,orphan_base}`, `Log::drop_orphans`
mutation-controls: Let a read overwrite Writing, let release erase Fenced,
  or let FIFO eviction remove Orphan. Each mutation must fail the obligation.

## W4d-writer-lifecycle Writer authority and key release
status: written 7137cfcd20db563fe8f4d32f3fff54b8a03b3655
files: src/writer.rs; src/writer/append.rs; src/writer/lanes.rs; src/log/segment_io.rs
obligation: A writer starts only after its own successful installation. In
  the live state it may enqueue an append. A degraded writer can finish
  publishing an acknowledged commit. A broken writer keeps evidence keys
  and refuses new appends, retaining Fenced even after expiration. Release
  cancels its tasks, discards its keys and is absorbing under late replies.
  A head-directed reseal returns the original capability only on a refusal
  that permits retaining it before a fence leaves the process.
maps-to: `WriterCore::{start,send,deliver_commits}`, `Lifecycle::{break_with,degrade}`,
  `WriterHandle::drop`, `Log::reseal_segment`
mutation-controls: Let a late response make a released writer live or let
  expiration override a Fenced refusal. Each mutation must fail the obligation.

## W4d-fence-eviction Eviction requires durable writer retirement
status: written b874e1ec0ed81bb3e39fab964f8bfdbffbfd071b
files: src/log/local.rs; src/log/heads/seal.rs; src/log/reads.rs; src/log/segment_io.rs; src/writer/{append,pipeline}.rs
obligation: A fence end can enter the eviction queue only once a successful
  head CAS or the observed durable head chain excludes that writer epoch.
  Every new append first reads the head and can send only for its exact Hot
  segment ID. Annex CASes retain that identity. Evicting a retired end
  cannot re-admit its writer or an earlier writer. An append already in
  flight is bounded by the fence quorum. Retired keeper tombstones cannot
  recreate the old ID because their durable Genesis floor survives restart
  and clock rollback.
maps-to: `LocalSegments::{settle,remember_retired_end}`,
  `HeadAuthority::check_writer_epoch`, `WriterCore::{send, dispatch}`
mutation-controls: Evict an end while the head still names that writer epoch
  by bypassing the current-epoch check in `remember_retired_end`. The
  protected-epoch assertions in `evicted_fence_end_cannot_reopen_the_writer_epoch`
  must fail. Bypass the writer-epoch check after eviction and the same test's
  definite refusal and no-send assertions must fail.

## W4d-keeper-publication Advance and witness publication
status: written 533801d064ee298c1615ed9db860c0d6ece09ad0
files: keeper/src/store.rs; keeper/src/store/{commit,change,wal}.rs; keeper/src/witness.rs; keeper/src/advances.rs
obligation: Only synced events publish an advance, even when a checkpoint
  already covers the corresponding slot. Queries and feed reads observe a
  consistent published state. The independent WitnessSigner updates its
  watermark under the witness lock and can reply during a WAL sync after
  persisting its own watermark. Sharing the immutable KeeperIdentity does
  not couple witness decisions to segment custody or feed retention.
maps-to: `Change::apply`, `Committer::read`, `SegmentStore::witness`, `WitnessSigner::witness`
mutation-controls: Publish an advance into the decision queue before sync,
  or serialize witness dispatch with the WAL mutex. The held-sync regression
  must fail.

Startup replay shares this publication rule through the active-tail sync
in W4d-replay-publication.

## W4d-fencing-format Only a fenced state carries fence evidence
status: written bcc37b083341e6cada73509c5e85725c2a064d5a
files: proto/src/segment.rs; proto/src/wire/{encode,decode}.rs; keeper/src/store/{checkpoint,wal}.rs
obligation: A state has one fencing tag. Open carries no evidence. A fenced
  state may carry the signing keeper's certificate for its accepted position.
  Recovering an end requires a quorum of valid signatures. The durable slot
  image records the fence bit without a reply certificate. Readers reject
  retired wire, WAL, manifest and slot versions before interpreting the body.
maps-to: `Fencing`, `SegState::signed_fenced`, `SegmentReader::fence_recover`,
  `WireReader::state`, `Wal::open`
mutation-controls: Accept the retired fenced-reply tag or return a signed
  fence from an Open state. The respective canonical-wire or recovery test
  must fail.

## W4d-zone-domain One typed placement zone
status: written 9e1bfe22dc87c8098a6a61fcfa11e1dbe142d6f3
files: contract/src/{identity,segment,codec,api}.rs; proto/src/{hint,hint_trie}.rs
obligation: Every admitted member, hint and witness has a zone of 1 to 255
  UTF-8 bytes. The typed zone preserves the bytes of a valid genesis, hint or
  witness and defines the same distinct-zone and placement ordering.
maps-to: `Zone::new`, `SegmentHeader::well_formed`, `KeeperHint::decode`,
  `SignedWitness::message`
mutation-controls: Admit the empty name or a name of 256 bytes. The zone
  constructor regression must fail.

## W4d-keeper-directory One zone list and hint cache per directory
status: written fceeeffe2cdaea99b84843fe3631b1dec87cedb2
files: src/node.rs; src/hints.rs; net/src/transport/discovery.rs; tests/scale.rs; verification/lean/Logkeeper/KeeperDirectory.lean
obligation: Static discovery answers with its configured candidate list.
  Hint discovery uses the live cached endpoint set, then the configured
  candidates, then member lookup. Refresh and member lookup share a configured
  zone set and a cache that retains the later expiration. The refresh budget is
  positive and each warm refresh reads one leaf per configured hash point and
  zone. An expired hint never supplies endpoints.
maps-to: `StaticDiscovery::locate`, `HintDiscovery::locate`, `KeeperDirectory::{new,refresh}`, `MemberLookup::{new,hint,keep_hint}`; Lean `KeeperDirectory.lean` (`static_asks_only_configured`, `locate_cached_endpoints`, `locate_configured_endpoints`, `lookup_is_live`, `warm_refresh_reads`). The endpoint-set restatement awaits proof-runs.
mutation-controls: Let an earlier-expiring observation replace a later one
  or read the default budget instead of the directory budget. The address
  freshness or one-bucket directory regression must fail.

## W4d-cold-image One cut in a cold head
status: written 14f0471cd79bad6aa3ec16999e1f3d57fd4eb764
files: contract/src/{head,verify}.rs; src/seal_plan.rs; contract/tests/log.rs; tests/seal_plan.rs
obligation: Birth, a parked head and a recovered fence share the Cut value
  without changing which position, chain or masking point their transition
  admits. A cold head's canonical register encoding retains the root, cut
  position, chain, basis and masking position in their prior order.
maps-to: `Birth::initial_head`, `HeadRecord::{bytes,decode}`, `fenced_successor`
mutation-controls: Swap the cut position and masking position in the head
  encoder. The cold-image byte-order regression must fail.

## W4d-delayed-install A delayed writer install preserves retirement
status: written 18513ee28d5707372ee28dd3ff00647057971ea6
files: src/log/local.rs; src/log/genesis.rs; testkit/src/reference/writer.rs
obligation: Registering a writer after its head CAS cannot displace an
  observed fence end. A losing delayed install returns a fenced capability.
  Once a head moves, both the client and the reference log refuse every new
  append from the old epoch before touching its records.
maps-to: `LocalSegments::install`, `Log::install`, `HeadAuthority::check_writer_epoch`
mutation-controls: Let writer registration replace Fenced. The delayed
  installation assertions in the fence-eviction regression must fail.

## W4d-replay-publication The validated active WAL tail is synced before publication
status: written 06a9b508ddf5efb7aeedc405c1789a767bbd2364
files: keeper/src/store/wal.rs; keeper/src/store/tests.rs
obligation: A complete active WAL frame surviving an unacknowledged
  write is replayed only into private startup state. The file is synced
  before the replay becomes readable or covered generations are pruned.
  A failure aborts open. A subsequent successful open can publish the same
  valid tail once.
maps-to: `Wal::open_with_sync`, `wal::replay`, `SegmentStore::open_inner`
mutation-controls: Remove the active-tail sync. The startup regression
  with an injected sync failure must fail.

## AUDIT3-S13 Double-buffered WAL commit
status: written 02fddf0bcbaccc066e13ca672c020245c6ca7ea2
files: keeper/src/store/{commit,tests}.rs
obligation: A detached group owns a fixed ticket frontier. Decisions into
  the next buffer may observe staged state while the first group syncs.
  A mutation reply observing either buffer waits for its slot ticket.
  Only an ordered, synced group publishes records and advances. A failed
  write or sync latches under the decision mutex and refuses later
  decisions and outstanding tickets before checkpoint cleanup.
maps-to: `Committer::decide`, `flush`, `latch_failure`
mutation-controls: Hold the decision mutex over sync, acknowledge a
  next-buffer ticket after the first sync, or defer the failure latch
  until checkpoint cleanup. The blocked-sync regressions must fail.

## AUDIT3-S1 A gap names its interval and durable resume floor
status: written 87da00aecbd3b839cdc8a8600db07b0a0fda6cbe
files: keeper/src/advances.rs; keeper/src/store/{advance_checkpoint,change,checkpoint,wal,tests}.rs; src/log/advances.rs
obligation: Each keeper orders observations within a scope. A live shard
  outside an interval cannot raise that interval's exact discarded floor.
  A stale cursor refuses at that interval's index and returns the greatest
  discarded sequence in its range, subject to AUDIT4-B6's scope retirement
  watermark, as an exclusive resume cursor. Positive empty pages advance
  to the scope high water. Restarts preserve the feed
  generation, shard floors and sequences, including when slot and feed
  images have reached different cuts ahead of the manifest.
maps-to: `AdvanceFeed::{page,record_at,restore_shard}`, `Checkpoint::load`,
  `Wal::open_with_sync`, `Change::apply`
mutation-controls: Use a scope-wide discard floor for live shards, drop the persisted
  feed generation on reopen, or replay a covered feed frame. The interval
  isolation, expired-shard, or partial-checkpoint regression must fail.
ruling (logkeeper-c7, 2026-12-07): index part proved in `verification/lean/Logkeeper/Feed/RangeIndex.lean`
  (`visit_visits`, `Index.floor_spec`, `Index.floor_isolated`, `scopeFloor_isolated`,
  `Index.candidates`, and trie-invariant preservation by `insert`, `remove`, `set_floor`).
  Restart clause partly covered by Feed/Retention.checkpoint_and_tail_equal_full_feed,
  Feed/Retention.early_slot_snapshot_does_not_skip_feed and Feed/Retention.load_manifest:
  these prove, for one window, that image plus tail replay equals full replay and that the
  slot cut never changes feed replay. Retention does not model the persisted feed generation,
  per-key shard images at cuts different from the manifest, or per-shard floors and
  sequences; those became AUDIT3-S1-restart. Page clause partly covered by
  Feed/Retention.page_returns_first_entries_without_skipping, which proves the `take limit`
  spec skips nothing; the bounded top-`limit` loop in `RangeIndex::first` that must compute
  that spec became AUDIT3-S1-first-limit.

## AUDIT3-S1-restart Reopen preserves the feed generation, shard floors and sequences at mixed cuts
status: written 010395edab1118cce37c77ee592407bacdbb5993
files: keeper/src/store/{checkpoint,advance_checkpoint,wal,change}.rs; keeper/src/advances.rs
obligation: Let a crash leave a manifest at cut `c`, per-segment slot images at cuts `s(id) >= c`
  (cuts above `c` kept in `Cuts::slots`), per-key advance images at cuts `a(k) >= c` (kept in
  `Cuts::advances`) and WAL generations `c+1..=last`. (1) Generation: `Wal::open_with_sync`
  ends with the feed generation the manifest stored (`read_cut` → `set_generation`); a new one is
  drawn (`AdvanceFeed::fresh`) only when there is no manifest, `c = 0` and no image exists, and any
  image without a manifest is refused. (2) Feed replay: a WAL `Change::Advance` frame for key `k`
  at generation `g` calls `record_at` iff `g > a(k)` (with `a(k) = c` when `k` has no image
  above the cut), independently of the slot cut `s(id)`; every other frame leaves the feed
  unchanged. (3) Equivalence: for every crash point between the first image publish and the
  manifest publish in `Checkpoint::save`, the reopened feed is behind the live feed and the
  clean reopen from the previous manifest is behind the mixed-cut reopen: each shard has the
  same high water and sequences, its floor is at most the other's floor, and the other's live
  entries are a suffix of its entries (maintenance evictions are not logged, so floors are
  equal only when no eviction ran between the cuts); images at or beyond `last` are refused. (4) Slot replay uses only `s(id)` (`Replay::SlotCovered`
  verifies the seal and skips the slot update, as AUDIT3-S13 and PLAIN-covered-wal state).
  Key-locality of the skip for removed keys is AUDIT4-B6-replay.
maps-to: `Checkpoint::{load,save}`, `advance_checkpoint::load`, `read_cut`, `Wal::open_with_sync`,
  `wal::replay`, `Change::apply`
mutation-controls: Drop `set_generation` on reopen (a reopened cursor of the old generation must
  expire); compute `advance_covered` from the slot cut or the manifest cut instead of the key's
  own image cut; replay a covered feed frame (a sequence is recorded twice and `record_at` refuses);
  accept an image at generation `last`. The partial-checkpoint regression in
  `keeper/src/store/tests.rs` must fail for each of the first three, and
  `reopen_refuses_a_slot_or_feed_image_at_the_last_wal_generation` for the last.
ruling (logkeeper-c7, 2026-12-07): the weaker relation is ACCEPTED as the obligation (same high
  water and sequences, floor <= live, live entries a suffix). Unlogged evictions are safe because a
  lower floor means fewer expiries and no sequence is lost or reused. A regression for the
  "accept an image at last" control is routed. Proved in
  `verification/lean/Logkeeper/Feed/Restart.lean`: (1) `restart_keeps_generation`,
  `reopen_refuses_orphans`; (2) `replay_selects`; (3) `window_reopen_behind_live`,
  `window_clean_behind_reopen`.
note (2026-12-07): the "accept an image at `last`" regression landed:
  `reopen_refuses_a_slot_or_feed_image_at_the_last_wal_generation` in `keeper/src/store/tests.rs`
  (a slot image and a feed image at `last` = 2 are each refused; at cut 1 each is accepted).

## AUDIT3-S1-first-limit `RangeIndex::first` returns the `limit` least sequences above the cursor
status: written 5e96acec76fbcd684de7eb5f26c59de106150840
  first-limit-standalone: written f43963a9f33c0d55f5993f9aed9ca6d61958bada
files: keeper/src/advances/index.rs; verification/lean/Logkeeper/Feed/RangeIndex.lean
obligation: For any visit order of the prefix nodes that `visit` yields for a valid range, and
  any `after` and `limit`, the set `first` returns equals the `limit` least elements of the union
  of the visited `sequences` above `after` (Retention's `matching ... |>.take limit`). The early
  `break` drops only sequences not among those least elements, `pop_last` evicts only the
  greatest held element, and the result never exceeds `limit` elements (empty for `limit = 0`).
maps-to: `RangeIndex::first`
mutation-controls: Replace `last <= seq` by `last >= seq` (a full set then keeps the greater
  sequence) or drop `pop_last` (the set exceeds `limit`); the
  `prefix_ranges_include_the_start_and_exclude_the_end` test must fail for each. Restore the loop
  before ed7c9d5e (pop when full, then insert): `first_keeps_limit_distinct_entries_when_a_sequence_is_in_two_keys`
  and `first_with_limit_zero_is_empty_without_select` must fail.
ruling (logkeeper-c7, 2026-12-07): source fix routed. `first` returns empty for limit 0 and pops
  only when an insert grew the set. After it lands, re-prove without select's guard and without
  the disjointness premise (sub-status `first-limit-standalone`). Proved meanwhile in
  `verification/lean/Logkeeper/Feed/FirstLimit.lean` (`first_eq`, `first_least`, `ranking_sorted`,
  `ranking_mem`, controls `stop_and_pop_controls`, `limit_zero_control`) for `0 < limit` and
  pairwise disjoint visited sets; disjointness is AUDIT3-S1-visit-disjoint.
finding (LK-A, first-limit-standalone f43963a9): `Feed/FirstLimit.lean` now models the ed7c9d5e
  loop; `first_eq`/`first_least` hold for every `limit` with no select guard (`first_zero`) and no
  disjointness premise (`step_take`). Since `pop_last` now follows only a growing insert, dropping
  the `break` or the `limit == 0` return alone changes no result (the greater sequence is inserted
  and popped again); both are early exits, so the former "drop the `break` guard" control is not
  real and was replaced by the old-loop control (`old_loop_controls`). The new limit-0 regression
  likewise catches the old loop, not the removal of the early return alone.
note (source fix, 2026-12-07): landed; regressions `first_with_limit_zero_is_empty_without_select`
  and `first_keeps_limit_distinct_entries_when_a_sequence_is_in_two_keys` in
  `keeper/src/advances/index.rs`. `FirstLimit.lean`'s `scan` still models the old
  pop-before-insert loop until `first-limit-standalone` re-proves it.

## AUDIT3-S1-visit-disjoint The prefix nodes `visit` yields hold pairwise disjoint sequences
status: written 24550fd5fd2042bd2f37b42c0494c2b48450a09f
files: keeper/src/advances/index.rs; verification/lean/Logkeeper/Feed/RangeIndex.lean
obligation: Because `RangeIndex::insert` refuses a sequence the index already holds, the
  `sequences` sets of the nodes `visit` yields for a valid range are pairwise disjoint. State it
  in `Feed/RangeIndex.lean`'s `Visits`, so FirstLimit's disjointness premise is discharged.
maps-to: `RangeIndex::{insert,visit}`
mutation-controls: Let `insert` accept a held sequence (two visited sets then share it), or let
  `visit` yield a node and one of its descendants.

## UNBORN-FENCE An unborn fence and a birth never both succeed
status: written ebb463800ce2d3b63f9cdf2e142e907dad968acc
files: contract/src/head.rs; src/log/heads.rs; src/log/mod.rs
obligation (restated per the 2026-12-07 ruling): For one database,
  `retire_unborn` and `birth` both write the head key with
  `Condition::Absent`, so at most one of them installs a slot. Once a
  `RetiredUnborn` slot exists it never changes, and no later birth, seal or
  read installs or reports history over it. A birth that fails preflight
  (`NotInScope`, `Corrupted`, `RootUnavailable`) refuses with its own
  refusal and writes nothing. A birth that passes preflight refuses with
  `RetiredUnborn` whenever the register answers its put and its re-read; a
  register fault surfaces as `Busy`, a register refusal or
  `Unknown(Register)`, none of which installs or reports history. Seal,
  `set_annex` and head reads refuse at `read_head` before any CAS. An
  ambiguous retire resolves only to the identical receipt, an occupying head
  (`Occupied`), a `RetireUnbornConflict`, or `Unknown`. The receipt is
  unsigned: RTDB's fork-disposition register must hold only a receipt taken
  from this CAS reply (or its identical re-read). RTDB's staging-only disposal
  (b04dc7db30, `LogEnded::retired_unborn`) depends on this obligation.
maps-to: `HeadAuthority::retire_unborn`, `HeadAuthority::write_head_record`,
  `Log::read_head` (the `RetiredUnborn` refusal), `UnbornFenceReceipt::decode`
mutation-controls: Write the retired slot with `Condition::Any`, let a
  birth overwrite a retired slot, or settle an ambiguous retire as
  `RetiredUnborn` when the re-read finds a different receipt. The
  register regressions must fail.
proof: verification/lean/Logkeeper/UnbornFence.lean (`at_most_one`,
  `retired_forever`, `birth_run_over_retired`, `birth_answered_is_retired_unborn`,
  `read_head_over_retired`, `retire_reports_only_its_receipt`,
  `ambiguous_retire_resolves`, `settle_*`, `decode_encode_receipt`,
  `retired_tag_never_reports_history`; controls `control_retire_any`,
  `control_birth_overwrites`, `control_settle_other_receipt`). Register
  regressions: tests/log/register.rs
  `an_ambiguous_retirement_replays_the_receipt_and_fences_writes` (fails under
  all three controls) and `retirement_and_birth_compete_for_the_same_head_slot`.
  `an_ambiguous_retirement_reply_with_a_different_receipt_is_a_conflict` drives
  the `Ambiguous` reply (not only `Lost`) to a different receipt and to a born head.

question (answered): Should retirement take precedence over birth preflight? For an in-scope
  child with a stored `RetiredUnborn` slot, pass an empty `Birth` with
  `after: HeadVersion(u64::MAX)`. `Birth::initial_head` returns `Corrupted`
  on the version overflow, before `HeadAuthority::birth` reads or writes the
  head key. The basis check can likewise return `RootUnavailable` before
  the create-only put. The reference log has the same preflight order.
  Please specify whether the `RetiredUnborn` refusal is required before
  these checks or applies to births that pass them.
ruling (logkeeper-c7, 2026-12-07): The safety law is "no birth installs or reports history over a RetiredUnborn slot". A malformed birth may refuse earlier with its own preflight refusal (Corrupted, RootUnavailable), since it installs nothing either. Restate the obligation: every later birth, seal or read refuses without installing or reporting history, and a birth that passes preflight refuses with RetiredUnborn. No source change.

## AUDIT4-B2-streams Keeper replies stay on the authenticated request stream
status: written 8c9f4f3943da0beb580aa6b1351a23aef9acb930
files: net/src/kwire.rs; net/src/transport/{client,serve}.rs
obligation: Each complete request executes at most once per admitted stream.
  Every reply delivered on that stream comes from its decision under the TLS
  caller. A blocked decision and a stream reset leave other streams free to
  complete. The retired ALPN cannot dispatch a request.
maps-to: `exchange`, `admit_stream`, `serve_stream`, `receive_body`
mutation-controls: Serialize decisions or omit the required protocol check.
  The out-of-order and retired-ALPN regressions must fail.

## AUDIT4-B2-bytes Keeper byte admission covers all connections
status: written 4722410488f14a1846e1da7ab99b69db2590cca7
files: net/src/transport/{budget,serve}.rs; proto/src/wire/encode.rs
obligation: Admitted request bytes and retained encoded reply bytes each
  fit the keeper's corresponding shared budget. A request reserves before
  assembling its body and holds its charge through any detached decision.
  The counted reply size equals the encoded size. The reply's reservation
  outlives every queued DATA slice backed by it.
maps-to: `Budget::{request,reply}`, `serve_stream`, `encode_reply_reserved`
mutation-controls: Charge per socket, release the request at disconnect, or
  omit an encoded field from the count. The cross-connection and wire
  regressions must fail.

## AUDIT4-B2-lifetime Node pools follow load and keeper idle expiry
status: written 774c83210c3b20e046348b22ec6807c0a6272e0d
files: net/src/transport/{client,pool,serve}.rs
obligation: For each keeper and current certificate, the node selects from
  at most two connections. A second dial starts under load. A renewed
  certificate replaces the selection generation while existing streams
  drain. The keeper terminates an idle connection within the idle and
  shutdown deadlines. The node removes the retired connection from selection
  and releases a keeper entry after its drivers and calls leave.
maps-to: `Client::{channel,renew_identity}`, `KeeperPool::{select,install,remove}`, `serve_streams`
mutation-controls: Dial for each call or disable idle expiry. The TLS pool
  and keeper idle regressions must fail.

## POOLFEED-OWNER Owner-addressed advance streams (audit-4 B4; design, not built)
status: written (umbrella: every POOLFEED-OWNER-* / LKVIEW-* child is written; the implementation landed through dbb70fed and the LKVIEW-v1 commits; see each child for its proof sha)
files: (to be written) keeper advances, PoolFeed client, RTDB pool watch and feed_position
obligation: (a) Ingest completeness: every advance a live segment keeper accepts eventually appears
  in every live owner's sub-stream for its source and shard, and `complete_through >= T` implies
  every advance accepted before T is present at that owner. (b) Monotonicity: the owner `seq` is
  strictly increasing per (owner, stream, generation) and `src_seq` per (source incarnation,
  stream), both durable and never reused (including after an empty shard is removed); a
  state-losing restart takes a new incarnation id; reclaiming an empty stream folds each
  source's last discarded `src_seq` into the scope watermark and never resets
  a source's sequence. (c) Exactness: a page from the issuing owner
  returns exactly the entries after the cursor's seq, and no page or resume advances a source past
  a gap in that owner's per-source sub-stream. (d) Per-source readiness: an owner serves no
  resume point below a source's backfill floor before that source's backfill completes. (e) Split
  resumption never skips an entry. (f) superseded by LKVIEW-v1 below (S = (cell, pool, range_id); owners O_V(S)). (g) Cost: a selection over shards calls only those shards' owners.
  (h) Cursor stability: no membership change, hand-off or owner crash expires a cursor;
  `CursorExpired` arises only when no live owner holds a checkpoint of the issuing owner at or
  below the cursor, and names only the affected (shard range, interval). (i) Translation never skips: for a switch from `{A, g, p}` at owner B, with s the greatest checkpoint of
  A at or below p and `q0 = min over sources of Bseq(src, V_s[src] + 1)`, the translated page serves
  exactly the entries with B position at or above q0 and `src_seq > V_s[src]`, up to the limit, in B
  order; after it returns `{B, g, q}`, every entry at or below q was served or has `src_seq` at or
  below `V_s` for its source. A delta chain from the nearest full checkpoint reconstructs exactly the
  full V. (j) Duplicates across a switch are only A's prefix (s, p] (at most one A checkpoint interval)
  and B entries after q at or below `V_s` (per source at most the forwarding skew between A and B).
  (j) is a cost bound with a measurement, not a safety property; safety is (i) together with the
  client obligation that a repeated entry is a no-op by its (segment, end, commit) identity and
  `SealAdvance::links_onto`.
maps-to: (to be written)
mutation-controls: Start the translated page at the max instead of the min over sources (a test
  must observe a skip); return q from an unfiltered page started at B's checkpoint; compute q0 from
  A's sequence instead of B's; expire every cursor on an epoch change; advance past a per-source gap;
  renumber a source's entries at the owner; reconcile while another live owner can serve the
  cursor; translate from the least checkpoint
  above the cursor; compute a checkpoint's V as a max beyond its prefix; omit a changed source from a delta checkpoint; expire when another live
  owner holds a checkpoint at or below the cursor; reuse an incarnation id after a state-losing
  restart; serve before backfill completes; compute
  `complete_through` with max instead of min; block Append on forwarding (a latency or
  acknowledgement-order test must fail).

## POOLFEED-OWNER-RENDEZVOUS Ranking a stream against a membership snapshot
status: written 976465602da359ba2fbcd635a2ff7fcebd57ab6e
files: contract/src/advances.rs; contract/tests/advance_owners.rs
obligation: Return the first three distinct members in descending rendezvous rank with ties ordered
  by ascending keeper id. A membership permutation or duplicate input member cannot change the
  result. Both range endpoints, the end flag and the birth view participate in the hash (v2); the
  scope is bound by ranking only over the per-(cell, pool) membership snapshot of view V.
maps-to: `AdvanceStream::owners`
mutation-controls: Drop either range endpoint or the birth view from the hash, rank over a
  membership list not taken from the stream's own scope
  (`identical_range_ids_in_two_pools_rank_only_their_own_members` in
  `keeper/src/store/owner/views.rs` must fail), truncate the membership
  before ranking, or allow the same member to occupy more than one place.
ruling (logkeeper-c7, 2026-12-07): amend the obligation to the shipped v2 hash, per LKVIEW-v1
  (range_id = start, end, birth). Scope correctness comes from the per-scope view snapshot, and
  two pools never share a ranking input set. Cross-pool load correlation for identical range ids
  is a cost, not a safety property. No source change.
ruling (logkeeper-c7, 2026-12-07): a source regression (two pools, identical range ids, each
  ranks its own members) is routed. The inspected call sites stand meanwhile. Proved in
  `verification/lean/Logkeeper/Feed/OwnerRanking.lean` (`owners_eq`, `owners_sorted`, `owners_best`,
  `owners_congr`, `owners_perm`, `owners_duplicate`, `ownerKey_injective`, `message_injective`); the
  caller-scope control is observed by inspection of `Views::install`, `range_owner`, the
  `forwarding.rs` view loop and `AdvanceForwarder::new` until that regression lands.
note (2026-12-07): the two-pool regression landed for the `Views::install` call site:
  `identical_range_ids_in_two_pools_rank_only_their_own_members` in `keeper/src/store/owner/views.rs`
  (one range id in two pools with disjoint members; `Views::get` and `Views::routing` return each
  pool's own ranking). No Rust `range_owner` exists in this repo; the forwarding view loop and
  `AdvanceForwarder::new` remain covered by inspection.

## AUDIT4-B6 Advance shard reclamation preserves the resume floor
status: written cb7082508b8ae87e134e6c7b28e7a0d22b4de2d0
files: keeper/src/advances.rs; keeper/src/advances/{index,shard}.rs; keeper/src/store/{advance_checkpoint,checkpoint,commit,tests,wal}.rs
obligation: A shard leaves the live index only after it is empty and its last
  observation is past retention. Its final floor lifts the scope retirement
  watermark monotonically. An interval's resume floor is the maximum of
  that watermark and AUDIT3-S1's exact discard floor over the remaining keys.
  A cursor below this floor receives `CursorExpired` at that interval's index.
  Cursors resuming there only receive greater sequences. Each new observation
  exceeds the scope's high water even when the last shard has been removed or
  the same key reappears. The prefix queries refine the interval maximum and
  the ordered prefix of eligible live evidence. After any checkpoint crash,
  a removed key's advances are covered only by its own image or marker, and
  the durable scope watermark precedes unlinking the covered marker.
  Restated AUDIT3-S1 under reclamation (design partner, 2026-12-05):
  (1) live shards: the floor is exact per interval and an entry outside the
  interval never raises it; (2) reclaimed shards: the floor is the scope
  watermark, an upper bound on the exact floor, and expiry never loses data
  (every `CursorExpired` is followed by an interval reconcile); (3) staleness
  bound: a cursor falls below the watermark only if its interval went
  unpolled for longer than retention, because a positive-limit empty page
  advances the cursor to the scope high-water mark; (4) no reset: removing a
  reclaimed shard never restarts a sequence, and the watermark is durable and
  monotone.
maps-to: `AdvanceFeed::{evict_shard,page,record_at,restore_removed}`,
  `RangeIndex::{floor,first}`, `Checkpoint::{load,save}`, `Wal::open_with_sync`
mutation-controls: Drop the scope watermark, unlink before publishing the
  cut, apply a removal marker to the whole scope, include the exclusive
  end in a range, or load a checkpoint payload for a zero-limit poll; return
  an empty positive-limit page that does not advance to the high-water mark
  (an idle but polled interval then expires spuriously); let the watermark
  decrease after reopen; restart a removed shard's sequence at zero.
ruling (logkeeper-c7, 2026-12-07): the feed part is proved in
  `verification/lean/Logkeeper/Feed/Reclamation.lean`. The unmodelled replay and zero-limit
  parts became AUDIT4-B6-replay.

## AUDIT4-B6-replay WAL replay skips a frame only through its own key's image or marker
status: written 473dcb637624c70eb0599666755dcdfca899d896
files: keeper/src/store/{advance_checkpoint,checkpoint,wal,change}.rs; keeper/src/advances.rs
obligation: WAL replay skips a frame only through its own key's image or marker (`covered` in
  `advance_checkpoint::load`): a `Change::Advance` frame for key `k` at WAL generation `g` is
  skipped iff `k`'s own live image or removal marker has cut `>= g`; a scope floor file, another
  key's image or marker, or the slot cut never skips it. A marker at or below the manifest cut is
  unlinked; it covers nothing and restores no watermark. `select` loads no payload for a
  zero-limit poll.
maps-to: `advance_checkpoint::load`, `wal::replay`, `Change::apply`, `AdvanceFeed::select`
mutation-controls: Key `covered` by scope instead of shard key; restore a marker at or below the
  cut (it would lift the watermark from a stale file); load an entry payload when `limit = 0`.
ruling (logkeeper-c7, 2026-12-07): replace the two unreal controls ("keep a marker at or below the
  cut in `covered`", "let a `.floor` file enter `covered`") with the single real one, "restore a
  marker at or below the cut", and write it. Proved in
  `verification/lean/Logkeeper/Feed/ReplayCover.lean`: `covered_iff_own_image`,
  `floor_never_covers`, `other_key_never_covers`, `stale_never_covers`, `covered_matches_restart`,
  `zero_limit_loads_nothing`, with `scope_cover_control` and `missing_guard_control`.
  The ruled control is written in 551b3c07fd520de2939596332be72b778f18c1bd (`stale_marker_control`, with `restored_sound`,
  `stale_never_restored`).

## POOLFEED-OWNER-OUTBOX Durable source replay and exact acceptance times
status: written 4d71ef84cfc42aec2939a20bfc6cce22ef5688fd
files: keeper/src/advances/{outbox,shard}.rs; keeper/src/store/{advance_checkpoint,change,commit,tests,wal}.rs
obligation: An outbox observation is replayable in the same source incarnation and scope-wide
  offset after WAL sync, WAL replay and advance checkpoint publication. Preserve the original
  acceptance time through compaction even if the wall clock rolls back. Retention uses its
  monotone per-key timestamp. A page binds its position to the source and stream range. A
  position outside the retained prefix returns the indexed live-interval floor or scope
  retirement watermark, as applicable. A positive-limit empty page advances to the published
  scope high-water mark, and a zero-limit page preserves its position. Lazy payload loads
  occur outside the WAL publication lock. An I/O error publishes no resume position.
maps-to: `SegmentStore::advance_outbox`, `AdvanceFeed::select_outbox`, `RetainedAdvance::load`,
  `AdvanceShard::push`, `advance_checkpoint::{read_index,read_entries}`
mutation-controls: Publish staged advances before WAL sync, substitute the retention time for
  the acceptance time, reuse the cursor after switching source or range, apply a live floor
  outside its interval, or reset the high-water mark when reclaiming a shard.
finding (LK-A, 2026-12-07): proved in `verification/lean/Logkeeper/Feed/Outbox.lean`
  (`push_valid`, `evict_valid`, `push_exact`, `evict_keeps`, `chain_head_le`, `flush_published`,
  `replay_stamps`, `refuses_foreign`, `selection_bound`, `outside_gap`, `resume_*`,
  `load_error_no_position`, `loads_after_release`), with controls `rollback_control`,
  `early_publish_control`, `foreign_cursor_control` and `lock_control`. Two controls are proved
  elsewhere: a live floor outside its interval is `Feed/RangeIndex.scope_wide_floor_control`
  (`scopeFloor_isolated`), and a high-water reset on reclamation breaks
  `Feed/Reclamation.Step.high_monotone`. The incarnation across reopen is
  `Feed/Restart.restart_keeps_generation`; eviction differences after reopen are
  `Feed/Restart.window_reopen_behind_live`.

## POOLFEED-OWNER-INDEX Owner order and checkpoint reconstruction
status: written 07c6b5807e146ee219fc03dafdc6e4bde918bc88
files: contract/src/advances.rs; keeper/src/advances/owner.rs; keeper/src/advances/owner/{checkpoints,tests}.rs
obligation: A source entry acquires one owner position only after its predecessor for
  that incarnation. Replaying a known observation returns the same position. An indexed
  owner page never crosses an unfinished backfill, and a completeness time is the
  minimum of the registered sources' times. The greatest checkpoint at or below a
  cursor decodes to the source positions in its exact prefix. Translation takes the
  minimum first-undelivered owner position and seeks each source above its checkpoint
  mark. Merging the first eligible positions from those seeks yields the same page
  and plain cursor as filtering the owner's ordered stream there.
maps-to: OwnerStream::{ingest,watermark,page,translate}; Checkpoints::{record,replicate,at}
mutation-controls: Accept a gap, combine source incarnations, assign a new position to a
  retry, serve during backfill, take the maximum completeness time, seek from the greatest
  first-undelivered position, return a position from an unfiltered page, use a checkpoint
  above the cursor, or drop a source from a delta or reconstructed full vector.

finding (LK-A, 2026-12-07): proved in `verification/lean/Logkeeper/Feed/OwnerIndex.lean`:
  `ingest_new_position`, `retry_keeps_position`, `accepted_is_never_renumbered`, `step_inv`
  (`ingest`/`mark`/`begin_backfill`/retention keep `Inv`), `ordered_mono`,
  `page_never_crosses_backfill`, `complete_spec`/`complete_none`, `record_inv`/`note_inv`/
  `replicate_good`/`vectorAt_exact` with `full_marks_exact` and `mark_filter_iff`, and
  `translate_exact`/`translated_never_skips`. Controls: `gap_control`, `incarnation_control`,
  `renumber_control`, `backfill_control`, `max_complete_control`, `above_cursor_control`,
  `delta_drop_control`, `full_vector_control`, `greatest_seek_control`, `unfiltered_cursor_control`.
  The full-vector filter relies on `backfill_floor <= retired_floor`, which `begin_backfill` and
  `discard` maintain.
re-proved d437f14558e48faef8280f2e4482f84d24a29284 (LK-A, against 221c0361): the merge is `FirstLimit.scan`, the loop of
  `RangeIndex::first` (pop only after an insert grew the set past `limit`); `merge_eq` keeps the
  `limit` least distinct positions with no disjointness premise, and `scanOld_eq_scan`/`foldOld_take`
  are retired. `translate_limit_zero`: after the Busy and expired checks and the empty-`starts`
  return, `limit == 0` is an empty page at cursor `first - 1`. Regressions bound as controls in
  `keeper/src/advances/owner/tests.rs`: `translate_vector_with_limit_zero_is_empty`
  (`limit_zero_control`) and `translate_vector_keeps_limit_distinct_entries_when_a_position_is_in_two_sources`
  (`old_merge_control`, the old pop-before-insert loop `FirstLimit.scanOld` returns two entries).

## POOLFEED-OWNER-WAL Durable owner positions and checkpoint deltas
status: written aa29f61992055798644f57ac51d0c8b3884f7894
files: keeper/src/store/{owner,tests}.rs; keeper/src/store/owner/codec.rs
obligation: An acknowledgement or read reflects only the synced owner prefix. A synced
  replay restores the same owner generation, source positions and times, and local and
  replicated checkpoint chains. A replayed local checkpoint must equal the vector
  computed from its recorded prefix. An unsupported journal version or a journal for a
  different stream or owner is refused. Owner I/O never takes the segment WAL lock.
maps-to: OwnerJournal::{open,ingest,watermark,checkpoint,replicate_checkpoint,page}; store/owner.rs::replay
mutation-controls: Expose the unsynced prefix after a write or replay sync failure, renew the
  generation on ordinary reopen, omit the recorded owner sequence or checkpoint delta,
  or accept the header for a different stream or owner.
finding (LK-A, 2026-12-07): proved in `verification/lean/Logkeeper/Feed/OwnerWal.lean`:
  `write_keeps`, `fenced_refuses`, `read_reflects_synced`, `acked_is_synced`, `open_binds`,
  `open_refuses_foreign`, `open_needs_sync`, `reopen_restores`, `reopen_after_fence`, and the
  per-record replay agreement `accepted_replays`/`unrecorded_ingest_is_quiet`,
  `backfill_replays`/`unrecorded_backfill_is_quiet`, `watermark_replays`/
  `unrecorded_watermark_is_quiet`, `checkpoint_replays`/`unrecorded_checkpoint_is_quiet` with
  `replayed_checkpoint_exact`. Controls: `unsynced_read_control`, `renewed_generation_control`,
  `foreign_header_control`, `unsynced_open_control`, `omitted_position_control`,
  `omitted_delta_control`. "Owner I/O never takes the segment WAL lock": `SegmentStore::step`
  hands every owner request to `OwnerJournals` without entering `commit`, and `OwnerJournals`
  takes only its own mutexes and the per-stream `owner.lock`. `Replica`, `Marker`, `Closed`, `CheckpointFloor` and `Prune` replay the same
  deterministic operation from the same recorded arguments; only the generic
  `agree`/`quiet` premise covers them.
mutation-control (LK-A, 13cbbfa6): "Owner I/O never takes the segment WAL lock" is covered by the
  checked Rust control `owner_io_completes_while_the_segment_wal_lock_is_held` in
  `keeper/src/store/tests.rs`, no longer by inspection only: it holds the commit queue and published
  state (`Committer::hold_wal_locks`, cfg(test)) and shows owner backfills, forwards, watermarks, a
  page read and the position complete within a timeout. An owner path that takes the segment WAL
  lock deadlocks and fails it. `Feed/OwnerWal.lean`'s header says so.

## POOLFEED-OWNER-SOURCE Source sequence assignment survives retries and retention
status: written a8b0f4930506665cdabc43b31a930b493e9111b0
files: keeper/src/store/{source_wal,wal,tests}.rs
obligation: A source WAL assigns each selected observation one sequence in its stream and keeper
  incarnation, in indexed segment WAL order. The returned assignment is covered by the saved source
  head and its durable pages. Replay returns the same numbering and evidence, including when a page
  was written ahead of the head. Retention advances a monotone source floor, and an unassigned
  prefix loss reserves a floor position that a retry of the old tail cannot pass silently. A floor
  is durable before unlinking covered pages. Publishing the source head and pages waits for the
  segment WAL it references. Append acknowledgement is independent of source WAL reads and writes.
maps-to: `SegmentStore::source_advances`, `StreamWal::{stage,replay,advance_floor,reclaim}`
mutation-controls: Use the scope-wide offset as the stream sequence, reuse the sequence after reopen,
  publish a head before its pages, unlink a page before persisting its floor, advance past unassigned
  retention without reserving a gap position, or make Append acquire the source WAL stripe.

## POOLFEED-OWNER-FLOORS Indexed owner and source retention
status: written 9d4865d48800fe5d57af2a5e542dd382cc3964cf
files: keeper/src/advances/owner.rs; keeper/src/advances/owner/{retention,tests}.rs; keeper/src/store/{owner,tests}.rs; keeper/src/store/owner/codec.rs
obligation: A live key raises the owner and each affected source floor only inside the
  key's interval. An empty aged key contributes its discarded positions to monotone
  stream retirement watermarks before losing the key. Positive-limit empty reads move
  to the high water. Removing or reopening an empty shard never restarts either sequence.
  A translation that lost an observation outside its requested interval can seek from
  the first retained successor. A missing eligible observation causes local expiry,
  and a cursor below a backfill floor still returns Busy.
maps-to: OwnerStream::{page,translate,prune,discard}; OwnerRetention::{record,expire,reclaim}; OwnerJournal::prune
mutation-controls: Apply a live key's floor across the stream, drop a reclaimed floor,
  reset a source high water on deleting its final observation, or leave the empty page's
  cursor at its input position.

## POOLFEED-OWNER-SOURCE-TIME A source watermark closes a numbered WAL prefix
status: written 2c626acccfbbe7a81290377e303198efc6296169
files: keeper/src/store/{commit,source_wal,tests}.rs; keeper/src/store/source_wal/tests.rs
obligation: Sampling a scope cut includes staged observations in both WAL buffers. A source
  returns a watermark only when the forwarded source tail covers the sampled scope offset.
  The published time is durable and monotone across opens. A later source assignment uses
  at least that time, even when the wall clock rolls back. Earlier assigned times remain
  stable on replay. The cut requires no source I/O in Append admission or publication.
maps-to: `Committer::source_cut`, `SegmentStore::source_watermark`,
  `StreamWal::{watermark,stage,replay}`
mutation-controls: Sample only the published offset while a batch is syncing, close a partially
  numbered prefix, skip the time-floor sync, stamp a new entry below the published source time,
  or recalculate an old entry's time on retry.

## POOLFEED-OWNER-SAMPLED-CUT Keep the source cut fixed during drain
status: written 3bba07e30c90ee927f3e121b4ae8a0c57d749f98
files: keeper/src/store/{commit,source_wal,tests}.rs; keeper/src/store.rs
obligation: A source cut binds a decided offset and time to its keeper, incarnation and
  scope. Any stream in the same scope can certify that time when its forwarded tail
  covers the offset. A staged newer batch cannot postpone an already-covered cut.
maps-to: `SegmentStore::{sample_source_cut,source_watermark}`, `Committer::source_cut`
mutation-controls: Resample the cut when closing it, compare against the latest decided
  scope offset, or accept a cut across source incarnations or scopes.

## POOLFEED-OWNER-POLL Owner preference and expiry agreement
status: written bb925e69625051c13c1fb3b060e92b758ea6cc94
files: src/owner_feed.rs
obligation: Poll only the ranked live owners supplied by the membership snapshot, beginning
  with the issuing owner if present. Send the original cursor unchanged to each fallback.
  Return an expiry only when every candidate confirms one for the queried stream, and verify
  the returned page's owner, position, interval and writer evidence before exposing it.
maps-to: poll_advance_owners; owner_feed.rs::page_verifies
mutation-controls: Reconcile on the first CursorExpired, count Busy or an unavailable
  owner as an expiry, compare the new owner's sequence to the old owner's sequence, or use
  the first owner's expiry floor as the cursor handed to the next owner.

## POOLFEED-OWNER-RECEIVE Authenticated and durable owner mutations
status: written 1aa167f0b42b48f4e8f931e95dbcda1e2376eacd
files: keeper/src/store/owner/incoming.rs; keeper/src/store/{owner,tests}.rs; proto/src/wire/{encode,decode,tests}.rs
obligation: A same-cell keeper certificate authorizes mutations for its own source or checkpoint
  issuer only. An owner reopens the named stream lazily and acknowledges its durable position.
  A retransmitted registration returns the existing source high water without rebasing it to a
  later floor. A missing predecessor blocks the forward or watermark. A checkpoint delta cannot
  be acknowledged before its base. Owner journal opening and syncing use locks independent of
  the segment WAL. Request and reply decoders refuse the retired wire version.
maps-to: OwnerJournals::receive; store/owner/incoming.rs::apply; wire::{encode_request,decode_request}
mutation-controls: Accept a pool-node or different keeper as the source, accept a different cell,
  register a fresh source when an acknowledged prefix already exists, advance past a gap,
  acknowledge a watermark before backfill completes, or accept a delta without its base.
note (LK-B, 2026-12-07): c5763bef gives `OwnerJournal::record_checkpoint_floor` its own
  `writable` check. `Feed/OwnerReceive.lean` models it directly as `recordFloor`
  (`record_floor_failed_refuses`, `record_floor_durable`, `record_floor_writes`) with no
  call-order premise on `replicate_checkpoint`. Regression bound here:
  `checkpoint_floor_on_a_failed_handle_refuses_and_records_nothing` in `keeper/src/store/owner.rs`.

## POOLFEED-OWNER-COMPACT Atomically replace one owner journal prefix
status: written e014663d874ebe09c381ac52577c738fb7f439c4
files: keeper/src/advances/owner/{snapshot,checkpoints,retention}.rs; keeper/src/store/owner.rs
obligation: A published image and its replayed tail restore the same owner generation, high water,
  per-source readiness, watermarks, retained entries, exact live floors and retirement watermarks.
  Local and replicated checkpoint chains survive compaction. The next local delta uses the same
  changed source marks and cadence as before reopen. An interrupted replacement leaves a complete
  old or new image. A failed publication fences the old append descriptor, and a torn image is
  refused even though the active tail can be truncated at an incomplete record.
maps-to: OwnerJournal::{open_with_sync,compact,prune}; OwnerStream::{write_image,read_image,finish_image}
mutation-controls: Renumber retained positions, drop a live floor, reset a retired floor or source
  high water, lose a replicated checkpoint, replay a truncated snapshot, or append through the
  old descriptor after a failed rename or directory sync.

## POOLFEED-OWNER-SEND Bound one source's authenticated forward turn
status: written 232dd52c833ce8cd05def15662eb8b27fc4df14f
files: server/src/advance_forwarder.rs; server/src/serve/serve_tests.rs; keeper/src/store/source_wal.rs; net/src/transport/client.rs
obligation: A turn addresses only a ranked keeper in the source's cell. Numbering advances by a
  bounded page and waits for the sampled cut to sync. Each owner resumes from its own durable
  source high water and receives a watermark only after accepting the whole covered prefix.
  A stalled owner delays neither another owner's turn nor the segment Append acknowledgement.
  A retry after a lost reply uses the same durable source sequences and time.
maps-to: AdvanceForwarder::{new,forward,send}; StreamWal::prepare_backfill; Client::open
mutation-controls: Forward to a nonowner, authenticate a different cell, close a partially
  synced cut, wait for a stalled owner before another owner advances or Append acknowledges,
  or invent a new source position when the acknowledgement is lost.

## POOLFEED-OWNER-CHECKPOINT-SEND Replicate a durable checkpoint chain per peer
status: written 611d41318d309919819f20e161a22fc34f97e459
files: server/src/advance_forwarder.rs; server/src/serve/serve_tests.rs; keeper/src/store/owner.rs
obligation: Each checkpoint replication turn sends the next synced link for that replica.
  A due local checkpoint is persisted before returning it to the sender. The issuer sends only
  to another ranked owner. A fresh replica can start at the full base, and replication progress
  in an older issuer generation restarts at the new generation's base. A reply for a different
  checkpoint position cannot advance replication progress.
maps-to: AdvanceForwarder::replicate_checkpoint; OwnerJournal::next_checkpoint; Checkpoints::next_local
mutation-controls: Use the latest delta for a fresh replica, omit the sync, use one replica's
  acknowledgement for another replica, send a replica's checkpoint as the issuer's, or treat
  an acknowledgement of a different position as progress.

## POOLFEED-OWNER-MAINTENANCE Schedule journal work by deadline
status: written 35d93ad7b1f44a511b17a8a97913a2b06df2b412
files: keeper/src/store/{owner,tests}.rs; keeper/src/store/owner/incoming.rs; server/src/serve.rs
obligation: An open journal contributes one deadline for its next due key or compaction.
  Maintenance seeks only due journals and bounds its work per turn. The journal's lock
  serializes schedule changes with source mutations. Maintenance keeps sequences and retirement
  watermarks durable and runs independently of the segment WAL worker. After an owner journal
  write failure, a later mutation can reopen and sync the valid prefix before it acknowledges.
maps-to: OwnerJournals::{maintain,reschedule,with_journal}; OwnerJournal::maintenance_due
mutation-controls: Remove the deadline when a live key remains, reclaim before retention,
  run compaction on the segment WAL worker, or acknowledge through a failed journal descriptor.

## POOLFEED-OWNER-READ Owner-only pool feed wire

status: written 433ce28b375599d655ecd861b7d6f36de388d8b5
files: src/log/advances.rs; src/owner_feed.rs; keeper/src/store/owner/incoming.rs; proto/src/wire/{decode,encode,tests}.rs; keeper/src/store/tests.rs
obligation: Authenticated reads bind the caller to the requested stream scope.
  A cold or backfilling journal refuses both pages and tail reads until it can
  serve. Each successful page binds the issuing keeper, shard, position and
  source evidence. A tail read returns the same exclusive high water without
  fetching retained evidence. Version 0xE5 refuses the retired keeper-local wire.
maps-to: PoolFeed::{advances,advance_position}; OwnerJournals::{page,position}; OwnerStream::position
mutation-controls: Serve a foreign pool, expose an empty tail during backfill,
  omit the issuing owner from the cursor, advance a same-owner zero-limit probe,
  use a cursor from another shard, or accept a retired keeper-local request.

## POOLFEED-OWNER-RETAIN Expire superseded checkpoint runs by deadline

status: written 6732496b570520a2702b93fe0094a64521349f54
files: keeper/src/advances/owner/{checkpoints,snapshot}.rs; keeper/src/store/owner/{codec,incoming}.rs; keeper/src/store/owner.rs
obligation: A full checkpoint and its deltas retire only after the next full
  checkpoint has survived the retention interval at this owner. The surviving
  runs decode independently. Snapshot and tail replay preserve their receipt
  times and refuse a retransmission below the surviving base. A known history
  can establish that a cursor precedes its oldest surviving base. An owner
  without that history answers Busy. Local checkpoints schedule maintenance
  after the entry threshold or elapsed deadline.
maps-to: Checkpoints::{replicate,at,prune,next_record_at}; OwnerJournal::{maintain,open_with_sync}
mutation-controls: Drop a base before its deltas, expire the newest run, extend
  a run on duplicate receipt, resurrect an expired full base after reopen, or
  treat an unknown issuer history as a certified retirement.

## LKVIEW-v1 Logkeeper view chain, membership fencing, owner readiness and range splits
status: written (umbrella: every POOLFEED-OWNER-* / LKVIEW-* child is written; the implementation landed through dbb70fed and the LKVIEW-v1 commits; see each child for its proof sha)
files: (to be written) keeper directory chain, logkeeper-proto view delta, keeper advances, PoolFeed
obligation: VIEW-CHAIN: per (cell, pool) the deltas form a total order with exactly one delta per V,
  V strictly +1, each naming V-1 and bound to its proposer's signature. MEM-FENCE: no `src_seq` is
  assigned under incarnation I once now + drift >= its lease deadline, and removal waits for
  deadline + drift + G_rm; a removed incarnation never resumes. A source also stops assigning under I as soon
  as its follower observes I removed in any applied V, whatever its lease says, and rejoins with a
  fresh incarnation; this holds across a restart with persisted state (a reopened view fences
  a removed incarnation from its persisted lease before assigning any `src_seq`). VIEW-CHAIN includes idempotent proposal: a proposer whose delta won but whose head
  CAS lost reports success, and repeating a won proposal is a no-op. OWNER-READY: no non-`Busy` page for S
  at V without a forwarded watermark from every member of V, and `complete_through` is the minimum
  over members(V). MEM-COVER: every acknowledged advance is forwarded by each acceptor from its WAL
  outbox, and some live member covers each removed incarnation's acknowledged advances. RANGE-SPLIT:
  each source entry lies in exactly one of predecessor or successor; a predecessor closes only with
  every member's marker; a successor is ready for a source only with that source's markers; merge is
  symmetric. NO-SKIP-ACROSS-VIEWS: POOLFEED-OWNER law (i) holds for any client cursor sequence across
  view changes, splits, merges and owner switches.
maps-to: (to be written)
mutation-controls: Become ready with one member's watermark missing; remove a member without the
  drift margin; serve a successor before its marker; let a removed-but-live incarnation's marker
  substitute for a current member's marker; resume an incarnation after its removal; keep assigning after observing one's own
  removal; report a won proposal as failed when a helper advanced the head first; reopen with a
  removed incarnation's persisted lease and assign before fencing.

## LKVIEW-CHAIN Signed directory publication and following

status: written 1ee9ccd4f7e67fb403115cebff76613908c0c691
files: proto/src/directory/{view,view_chain}.rs; proto/src/directory/view/codec.rs; net/src/s3_objects.rs
obligation: A view delta binds one scope, a strictly succeeding epoch and the digest of its immediate predecessor. A conditional create fixes the only candidate for that epoch. A CAS publishes it, and any proposer can complete publication of a verified winning candidate after a crash. A new follower opens the published signed snapshot and ordered deltas. A live follower applies each intervening epoch in order in bounded turns. A failed verification publishes no state. An unchanged head requires only a conditional read.
maps-to: `ViewFollower::{propose,refresh}`; `SignedView::{sign,verify,decode}`.
mutation-controls: overwrite a staged delta after losing a create, publish before creating the signed delta, accept another scope's keeper certificate, accept a delta naming the wrong predecessor, follow a live view by skipping to a snapshot, or fetch a delta on an unchanged head.

## LKVIEW-LEASE Incarnation leases fence source numbering

status: written 5d3589e602f8ef01efb75672de96e725188b08d1
files: proto/src/presence.rs; proto/src/directory/{view,view_chain,view_lease}.rs; keeper/src/store/{source_lease,source_wal}.rs; server/src/membership.rs
obligation: An admission binds one scope and source incarnation to a keeper session and durable store generation. Numbering requires both the current view and the confirmed, unexpired keeper advertisement. Renewal and expiry fencing compete on the same keeper advertisement CAS. Expiry waits for deadline plus drift plus three times TTL. Rotation retains the old fence before replacing the advertisement. A completed scoped drain supplies the source's signature. Every removal references a prior fence, and every join uses its own epoch. A stale advertisement or wall rollback cannot restore an ended numbering window. Numbered entries remain replayable while reserved evidence is retained.
maps-to: `KeeperPresence::{publish,fence_expired}`; `LeaseDirectory::{admit,current_lease,complete_drain}`; `PoolView::refresh`; `SourceLeases`; `StreamWal::{stage,advance_floor}`.
mutation-controls: renew through a successful fence, omit the drift or flap window, rotate without retaining the prior fence, reuse a removed admission, change the store generation in a renewal, reassign a position after expiry, or delay Append on a presence lookup.

## LKVIEW-PROPOSE Settle a view proposal at its explicit base

status: written 9bbd91d97b6d220f146625c151d9c2ee3438afb2
files: proto/src/directory/view_chain.rs; server/src/membership.rs; keeper/src/store/source_lease.rs
obligation: A proposal is identified by its base, proposing keeper and changes. Losing the head CAS to a helper succeeds when that proposal won at its target epoch. Repeating it preserves the epoch. Observing the departure of the installed incarnation revokes that local numbering lease before the follower uses the new directory view.
maps-to: `ViewFollower::propose_observing`; `fence_departed`; `SourceLeases::revoke`.
mutation-controls: rebase a retry onto the current tip, report a fixed-epoch winner as failed after a helper CAS, or keep the local lease active after its incarnation leaves the applied view.
verify (LK-A audit, 2026-12-07): the `Verify:` trailer of 9bbd91d97b passes two test filters to one
  `cargo test`, which accepts one. Run instead: `cargo test -p logkeeper-proto a_helper_winning_the_head_cas_still_acknowledges_the_original_proposal` && `cargo test -p logkeeper-proto losing_the_head_cas_follows_a_helpers_later_view_and_settles_the_original_join`.

## LKVIEW-DISPATCH WAL and checkpoint delivery follow the signed view

status: written cb10d217869c77a9de2e49b8ede9e275e02a39a6
files: server/src/{forwarding,membership,serve}.rs; server/src/forwarding/{dispatch,routes,views}.rs; server/src/forwarding/routes/start.rs; keeper/src/advances.rs; keeper/src/store/owner/incoming.rs
obligation: Each acceptor queues its own synced WAL evidence. The queue coalesces keys and reopens from checkpoint metadata without loading evidence payloads. A serving keeper uses the active view's range birth and rendezvous owners, independently delivers to every ranked owner, and replicates a synced local checkpoint to each peer. No forwarding request can delay an Append acknowledgement. An idle scheduling turn takes only bounded local work.
maps-to: `AdvanceFeed::take_dispatch`; `Route::start`; `source_lane`; `checkpoint_lane`; `AdvanceStream::owners`.
mutation-controls: queue before sync, ignore a recovered key or non-owner acceptor, reuse a retired range identity, wait on a stalled owner before driving another, or require forwarding before Append acknowledges.

## LKVIEW-READY View-certified readiness and owner hand-off

status: written 44d4b7b5a26c2acf308fc695ae4053a5cfc4abeb
files: keeper/src/advances/owner.rs; keeper/src/store/owner/{incoming,views,codec}.rs; server/src/advance_forwarder.rs; server/src/forwarding/{routes,views}.rs; server/src/forwarding/routes/start.rs
obligation: A current read uses only durable watermarks from authenticated members of the requested view. The complete-through time is their minimum, and an unavailable view or partial backfill returns Busy without a cursor. Only a previous ranked owner may relay checkpoint histories to a current ranked owner. The first later checkpoint received at a replica is not a retention proof. An actual source retention gap advances an explicit owner floor before any suffix is exposed. Snapshot and tail replay preserve watermarks, floor evidence and ordering.
maps-to: `Views`; `OwnerStream::complete_view`; `Checkpoints::{next_carried,at,record_floor}`; `views::install`; `Route::start`; `handoff_lane`.
mutation-controls: count a watermark from the wrong view, take the maximum time, let a non-owner relay history, treat the first later full checkpoint as expired, or return an owner page across a known source gap.

## LKVIEW-RANGE Durable boundaries and terminal pages

status: written 411c1641d5062cc21ff0524d69a0fc2cd1530241
files: proto/src/directory/{view,view_chain}.rs; keeper/src/store/{source_routes,source_wal}.rs; keeper/src/store/owner/{incoming,views,traffic}.rs; server/src/forwarding/{dispatch,routes,views}.rs; server/src/range_policy.rs
obligation: Each signed split or merge replaces exactly the same interval. A source durably records one published WAL cut for all of that transition's predecessor and successor streams. Its predecessor marker consumes the next source sequence after its retained prefix. A successor starts numbering above the cut and each owner refuses its source mutations until the predecessor markers are durable. A predecessor returns terminal successor starts only after all unfenced participating sources have marked in its current view. An earlier cursor cannot jump to a successor before the matching predecessor is drained. Compaction and reopen preserve the marker, terminal and retention decisions.
maps-to: `RangeChange`; `SourceRoutes::apply`; `StreamWal::prepare_backfill`; `OwnerStream::mark`; `OwnerJournals::{receive,page}`; `finish_range`.
mutation-controls: publish the cut before syncing it, sample a separate cut for each child, admit successor entries before a marker, close with a missing current marker, skip a merge parent, forget boundaries on reopen, or expire the predecessor before the post-closure retention window.

## LKVIEW-ROUTING Scoped, interval-only directory lookup

status: written 41a399a5e4ce7b1b3a82f39b212114fad916d466
files: keeper/src/store/owner/{incoming,views}.rs; proto/src/wire/{encode,decode}.rs; src/log/advances.rs
obligation: A caller can resolve the signed applied view for its own pool's interval and the predecessors named by its held cursors. Entries are routed using that view's ranking and carry that epoch. An unavailable view is retryable. The lookup scans the intersecting interval index and explicitly held positions only.
maps-to: `Views::routing`; `OwnerJournals::routing`; `Log::advance_routes`.
mutation-controls: look up another scope, scan every range for one bounded interval, drop a held predecessor, or synthesize an active route for a missing view.

## LKVIEW-DRAIN Completed source drain

status: written 21efc7b949d0cff787d71d98c74671050ffc8dd3
files: keeper/src/store/{commit,source_wal}.rs; server/src/membership.rs; server/src/forwarding/{routes,views}.rs
obligation: A completed drain samples the final WAL cut after local admission for segments ends and every live segment has left the store. Every ranked owner acknowledges that cut, including required predecessor markers, before the keeper signs its drain fence. Losing the publication of a removal retries from the signed fence. A draining empty keeper never rejoins itself.
maps-to: `Committer::drain_cut`; `drain_routes`; `PoolView::finish_drain`; `LeaseDirectory::complete_drain`.
mutation-controls: fence while the keeper still accepts an append, complete with one ranked owner missing, use a completion from a different view, or rejoin an empty drained keeper.

## LKVIEW-GRACE Separate watermarks for overlapping owner views

status: written 3e461eb23a740c11f5031642c41e659d5dd1e506
files: keeper/src/advances/{owner.rs,owner/snapshot.rs}; keeper/src/store/owner/{incoming,views,codec}.rs
obligation: Installing a newer view does not erase the previous view's already certified completeness while the prior ranked owner can still serve it. Each view retains its own minimum across exactly its members. A real source gap invalidates that source's certificates before returning any page in the affected view. Expired grace views are reclaimed with a bounded journal turn.
maps-to: `OwnerStream::{watermark,begin_backfill,complete_view,release_views_before}`; `Views::{get,oldest_readable}`.
mutation-controls: replace instead of preserving the older view watermark, copy a watermark into a new view without a new source delivery, compact away a live view's watermark, or let a source gap leave prior readiness intact.

## LKVIEW-CAS-RECOVERY Follow the published head after a lost CAS

status: written 17e7cef7b01e012e6d3e80be8b767c09d1644eda
files: proto/src/directory/view_chain.rs; proto/src/directory/view_chain/tests.rs
obligation: Losing the head CAS refreshes the signed applied view before settling the proposal. Success names the immutable record at the proposed epoch even when the head has already advanced farther. Repeating the same proposal at the same base creates no record and changes no epoch.
maps-to: `ViewFollower::{propose,refresh}`, `same_proposal`.
mutation-controls: return success from an unverified head, acknowledge a different proposal's record, leave the follower behind when a helper advances the head, or advance another epoch on retry.

## LKVIEW-APPLY-FENCE Apply a view only after fencing a departed source

status: written b22636cbf253903adce7750c039bbe55a3c3dee6
files: proto/src/directory/view_chain.rs; server/src/membership.rs; keeper/src/store/{source_routes,source_wal}.rs
obligation: Before a verified view prefix becomes current, locally revoke any installed incarnation it removed, even while its lease remains valid. The revocation serializes with the source WAL commit point for entries, retention gaps and split markers. An overlapping assignment either commits before removal applies or fails the revoked lease. A catch-up prefix can remove the keeper and rejoin it with a fresh incarnation, so matching only the keeper id is insufficient. One delta cannot remove and re-add the same keeper.
maps-to: `ViewFollower::{refresh_observing,propose_observing}`; `fence_departed`; `SegmentStore::fence_source_lease`; `SourceRoutes::synchronize`.
mutation-controls: keep assigning after observing own removal, match the replacement by keeper id alone, publish the view before the local fence, or admit removal and rejoin in one delta.

## LKVIEW-REOPEN-FENCE Recover the source identity before following the directory

status: written 272ef32f34808bac5779818f003ab28b74e6e7e7
files: keeper/src/store/{source_lease,wal,checkpoint}.rs; server/src/membership.rs
obligation: Sync the incarnation and store binding before giving it local numbering authority. A reopen recovers only the identity. Before applying a verified prefix, membership revokes a recovered incarnation absent from the prefix, or records that it is still a member. A recovered member needs a confirmed live advertisement from the admitted keeper session to gain numbering authority. Catch-up follows the same rule until the follower reaches the current view.
maps-to: `SourceLeases::{recorded,observe,install}`; `refresh_source_view`; `fence_departed`.
mutation-controls: omit the durable record, restore active numbering authority on reopen, skip the recovered incarnation in the observer, activate it before renewal, or accept a source lease for another scope or WAL generation.

## LKVIEW-MEMBER-IDENTITY Certify closure and completeness by incarnation

status: written e2aa3d88499cc35004c1e32cee2dd10ee39ab689
files: keeper/src/advances/owner.rs; keeper/src/advances/owner/watermarks.rs; keeper/src/store/owner/incoming.rs
obligation: A predecessor closes only after its durable boundary contains the marker for each current incarnation born by the transition epoch. Markers from departed incarnations cannot substitute for a live member's marker. Newer incarnations do not participate in an earlier transition. For each readable epoch, the watermark index certifies the exact signed member identities and returns the minimum of their watermarks, or Busy if any member is missing. Rebinding after replay preserves this identity check.
maps-to: `OwnerStream::{has_predecessor_marks,complete_view}`; `ViewWatermarks::{bind,insert,complete}`.
mutation-controls: Count markers instead of checking identities, compare only keeper ids, count a non-member watermark, or return the maximum certified watermark.

## LKVIEW-PREDECESSOR-RETENTION Route grace cannot expire a retained cursor

status: written d8897fd5105917d1c0dbd7821223cf62e6f558ff
files: keeper/src/store/owner/{incoming,views}.rs; keeper/src/store/owner/tests/ranges.rs
obligation: A closed predecessor serves its retained entries and then its terminal successor starts. Its ordinary indexed retention floors and checkpoint evidence govern cursor expiry. Expiring an old owner route requires a fresh route lookup and has no effect on the cursor's data retention.
maps-to: `OwnerJournals::page`; `OwnerStream::read_page`; `Views::get`.
mutation-controls: Synthesize a cursor floor from closure age, return successor starts before the prefix is drained, or keep serving on an expired view route.

## LKVIEW-IDLE-WATERMARK Certify a new view without an advance

status: written b8fff524f42f8bf46818b25853b5fc278b300219
files: server/src/forwarding/{routes,views}.rs; server/src/forwarding/routes/start.rs; server/src/serve/serve_tests.rs
obligation: Installing a signed route starts source delivery for its epoch even when the source WAL is idle. After a failed delivery a live source retries with a fresh sampled cut. A drain retries its fixed final cut. A stalled lane does not interfere with other owners' independent delivery.
maps-to: `views::install`; `ActiveView::drain`; `Route::start`; `source_lane`; `try_deliver_cut`; `drain_routes`.
mutation-controls: Wait for an Append to certify the route, retry a failed idle watermark from the original sample, send it under the previous epoch, or resample a drain cut.
verify (LK-A audit, 2026-12-07): the `Verify:` trailer of b8fff524f4 passes two test filters to one
  `cargo test`, which accepts one. Run instead: `cargo test -p logkeeper-server idle_sources_retry_a_fresh_watermark_after_a_view_change` && `cargo test -p logkeeper-server graceful_directory_drain_waits_for_every_owner_acknowledgement`.

## LKVIEW-BOUNDED-CERTIFICATION Bound owner certification work per request

status: written d31e4be950b065d463d5aa40400b3bf21ec01c87
files: keeper/src/advances/owner.rs; keeper/src/advances/owner/watermarks.rs; keeper/src/store/owner/incoming.rs
obligation: A predecessor closure turn checks a bounded prefix of the outstanding incarnation identities. It resumes after the verified prefix for the same immutable view and restarts the check on a new view. After owner journal replay, a request classifies only a bounded set of replayed watermarks against that view. New watermarks join the ranked time index after checking their identities.
maps-to: `OwnerStream::has_predecessor_marks`; `ViewWatermarks::{bind,insert}`.
mutation-controls: Rescan the checked frontier on every request, reuse it for another view, bind every replayed watermark in one request, or return a page before every expected watermark is certified.

## POOLFEED-OWNER-REPLAY Keeper-floor selection survives live retirement
status: written 9ba8e0cd94ab975716d83de4a20bc2be91d05234
files: keeper/src/advances/owner/{replay,snapshot}.rs; keeper/src/store/owner/codec.rs; src/log/advances.rs
obligation: Each persisted owner prefix resolves to its exact exclusive source vector.
  A read of a logical range covers every selected writer in the pinned source span through live retirement, restart and replacement by a ranked owner with the span.
  A gap or replay eviction intersecting that span returns its floor, and a partial replica response cannot establish loss.
  The continuation revalidates the original span, and every entry preserves the source generation and writer segment.
  A source cut stabs the first retained occurrence of each affected segment and the selection names that segment's final cut in the span.
  A live resume from the repaired vector skips delivered source positions through owner reorder.
maps-to: OwnerStream::{replay_vector,replay_page}; ReplayIndex::{restore_record,page}; Log::replay_advances
mutation-controls: Compare owner ordinals across generations, collapse source incarnations, count an out-of-range entry, ignore a backfill jump, or advance through a retired prefix.
ruling: yes. Restore must refuse an image whose gap_after < the source's last restored position (a fresh source's Some(0) stays allowed). Fixed in 27641e95; Chained is discharged from that restore check in ed84034388b651d2cf68127f6223274b644de990.

## HELD-ADVANCE-WAKE A held tail read is woken exactly when its cursor is passed, and its waiters are bounded
status: todo
files: keeper/src/store/owner/holds.rs; keeper/src/store/owner/incoming.rs; proto/src/segment.rs
obligation: (1) No lost wake-up: `OwnerJournals::hold` admits a waiter only under the stream's journal slot lock after reading a tail that does not pass the hold, and every journal operation, including a failed open and owner maintenance, publishes the stream's tail or releases its waiters under that same lock before the lock is released; so every tail that passes an admitted waiter's position is either seen before admission (answered at once) or wakes it.
  (2) Exactness: `Holds::publish(stream, g, s, closed)` wakes a waiter at place (g', s', _) iff closed or g' != g or s' < s, i.e. iff `AdvanceHold::passed_by` holds for the tail (g, s); `take_passed` leaves every other waiter registered, and no other stream's waiter.
  (3) Bounds: the number of live `AdvanceWake` values never exceeds the limit; `admit` beyond it returns `Refused::Full`; after `end`, every admission returns `Refused::Ended` and no waiter remains registered; dropping an `AdvanceWake` decrements the count exactly once and removes its place, and an empty stream entry is removed.
  (4) Poll: once `woken` is set, the next `poll` returns `Ready`; a wake racing with `poll` (between its first check and storing the waker) is observed by the second check.
maps-to: `Holds::{admit, publish, release, release_scope, end}`; `take_passed`; `AdvanceWake::{poll, drop}`; `OwnerJournals::{hold, decide_position, with_journal, publish, maintain, install_view}`; `AdvanceHold::{passed_by, ahead_of, bounded}`.
mutation-controls: Publish after releasing the slot lock; admit before reading the tail; split at `(g, s + 1, 0)` (wakes the waiter at the tail); skip later generations (no `checked_add` branch); count a woken waiter as released before its drop; skip the release on a failed journal open; drop the second `woken` check in `poll`.

## KEYHOME-FOLLOW Success implies the secondary is at or past the primary; erasure completes only in both buckets
status: todo
files: keyhome/src/home.rs; keyhome/src/segment.rs; keyhome/README.md
obligation: Model the key home as two maps from path to (revision, payload | tombstone), with conditional primary
  writes, monotone secondary writes, plain deletes in both, and failures at any point.
  (1) When `KeyHome::{write, tombstone, settle}` or `SegmentKeys::create_segment_key` succeeds,
  the secondary holds that path at the observed or written primary revision or a later one. This includes a retry
  that finds its change at the primary. Segment-key creation also requires a replicated wrapping KEK.
  (2) A successful retry establishes (1), including a retry after the primary accepted a tombstone and following
  it to the secondary failed. A secondary-served copy cannot establish settlement.
  (3) Follow never lowers a secondary revision. Acknowledged deletion removes the key from both buckets.
  A tombstone is permanent and prevents any future key creation at the same path.
  (4) An availability fallback cannot return a key erased by an acknowledged operation. It can return a revision
  preceding an unacknowledged erasure until the primary's change reaches the secondary.
  RTDB owns the publication-keyring puncture and fork-family destruction obligations over this storage law.
maps-to: `KeyHome::{read, write, follow, settle, tombstone, delete}`;
  `SegmentKeys::{pool_kek, create_segment_key, delete_segment_key}`
mutation-controls: Let `settle` use a secondary-served copy as settlement (breaks (1)); skip following
  an existing tombstone (breaks (2)); allow `follow` to replace a higher secondary revision (breaks (3) and (4));
  skip KEK settlement before wrapping a segment key (breaks (1)).

## PIPELINE-APPEND An ordered, bounded append pipeline: no gap, prefix-closed commit, definite-failure propagation
status: todo
files: src/writer/{append,pipeline}.rs; src/writer.rs; src/writer/lanes.rs; contract/src/{roles,api,error}.rs; keeper/src/core/{append,live}.rs; law/src/segment.rs (`admits_append`, `held_prefix`, `append_outcome`, `append_equivocation`); verification/lean/Logkeeper/{FenceEviction,WriterLifecycle}.lean; docs/endgame/API-v1.md §5.4
spec: SPEC §9.3 A4. Model one writer, three members with QUORUM = 2, per-member FIFO lanes that carry one request at a time, lossy and duplicating keeper calls, a keeper `step` that accepts only at `accepted + 1` chained onto what it holds (K1, K8), fences at any time, and a head register that may move between any two steps. Prove for every interleaving:
obligation: (1) **No gap.** For every member k and every batch N of this writer, if k holds batch N + 1 then k holds batch N, with this writer's chain. A quorum that holds N + 1 holds N. This follows from K1 (`law::admits_append`, `held_prefix`), the per-member position-order dispatch in `WriterCore::dispatch`, and the one-request-at-a-time lane (`WriterCore::lane`).
  (2) **Prefix-closed durability and reporting.** `WriterCore::advance` decides and delivers outcomes strictly front to back. A `Pending` is resolved `Ok` only if a quorum holds its batch, shown by member acks with accepted >= last, possibly from answers to later batches. The writer's `commit` advances only over batches delivered `Ok`, in position order. So the set of sends reported committed is a prefix of the sends, `commit` never names a position some quorum does not hold, and no batch is reported committed after an earlier one was reported failed.
  (3) **Definite-failure propagation.** If batch N is decided `Definite` after sending (every member refused it, and `law::append_outcome` or `law::append_equivocation` is definite), no member holds N in any future state. Therefore no member holds any later batch of the writer in any future state, and reporting every later sent batch `WriteError::for_later_append` (definite) is sound. Every batch never handed to a lane (`fail_unsent`, `abandon`) is held by no member. If N is decided `Unknown`, every later sent batch is reported `Unknown(Append)`, never `Definite` and never `Ok`. The §5.3 reseal settles them: the recovered `E` is a batch end, and batch M landed iff `E >= M.last`. The writer is broken after any failure, so `send` refuses before claiming.
  (4) **The head gate still holds (W4d-fence-eviction, re-stated).** Every batch handed to the lanes was claimed before a `check_writer_epoch` read began, and that read returned `Ok` for its segment, so per-append authority is unchanged. One read now serves a whole dispatch round. A failed read, or a broken or released writer at dispatch, fails every unsent batch definitely and rewinds `next`/`chain` to the first of them. No batch end, seal or beacon of a rewound batch has left the process: `ends` gains a batch only at dispatch, and `deliver_commits` re-signs only acknowledged ends.
  (5) **Bounded depth.** The number of claimed, undelivered entries never exceeds `tuning.pipeline_depth`. Each holds one semaphore permit, released only when it is delivered or abandoned. At the bound, `send` refuses `Definite(Busy)` with no state change: `next`, `chain`, `encryptions` and `ends` are unchanged. `ready()` resolves once a permit is free, or once the writer is halted.
  (6) **Liveness of delivery.** Every `Pending` resolves. Every entry is decided by a quorum, by its members' answers (each lane answers or times out after at most `retries + 1` calls), by propagation, or by `abandon` when the core stops. A claim racing the pipeline's exit either wakes its worker or starts the next one. Enqueuing a request racing a member lane's exit leaves exactly one worker responsible for it.
maps-to: `WriterCore::{send, classify, heed}` (src/writer/append.rs); `WriterCore::{run, dispatch, answer, settle, advance, abandon}`, `Pipeline::{stage, begin_round, fail_unsent, open, ack}` (src/writer/pipeline.rs); `WriterCore::{post, lane, deliver_commits}` (src/writer/lanes.rs); `WriteError::for_later_append` (contract/src/error.rs); `Writer::{send, ready}` (contract/src/roles.rs).
mutation-controls: Each mutation must fail the named obligation and its regression. (a) Dispatch a round in reverse order: (1), `tests/log/pipeline.rs::pipelined_appends_commit_in_send_order`. (b) In `Pipeline::ack`, count an ack for an entry whose `last` is above `accepted`: (2). (c) In `advance`, skip the `failed.is_some()` arm, so later batches report their own quorum: (2) and (3), `a_timeout_is_unknown_and_so_is_every_later_sent_append`. (d) Make `for_later_append` map `Unknown` to `Definite(Unreachable)`: (3), the same test. (e) Push the batch end to `ends` at claim time instead of dispatch: (4), where a beacon can re-sign a rewound batch. (f) Skip the head read when the previous round's read succeeded ("once per epoch"): (4), `src/log/local.rs::evicted_fence_end_cannot_reopen_the_writer_epoch` and `a_fence_mid_pipeline_fails_the_rest_and_sends_nothing_after_it`. (g) Use `acquire` (unbounded wait) in place of `try_acquire_owned`, or skip the permit: (5), `send_refuses_busy_at_the_depth_bound_and_ready_waits_for_room`. (h) In `advance`, return after the first delivery instead of continuing: (6), and `pipelined_appends_commit_in_send_order` never completes.

## R88-SCOPE Domain-wide reads, fences, repair and drop; writes stay in their own pool
status: todo
files: law/src/segment.rs (`VerbClass`, `in_scope`, `writer_authorized`); keeper/src/core/mod.rs (`in_scope`, `verb_class`, `authority`); keeper/src/core/{genesis,read,retention}.rs; net/src/certificate.rs (`named`); contract/src/identity.rs (`DomainId`, `Caller::in_domain`); verification/verus/log_rules/{laws.rs,area.json}
spec: R88 contract §1-§2, §4 (RTDB `holistic-rtdb/implementation/status/r88-logkeeper-contract.md`); IDEAL L7 as amended in SPEC "Identity" and CONTRACT §2. A certificate names `{cell, domain, pool, node}`; a data-pool certificate names exactly one domain, a reserved pool's none. `in_scope(class, same_cell, same_domain, same_pool, reserved) = same_cell && same_domain && !reserved && (class == Domain || same_pool)`.
obligation: (1) **Law.** `in_scope` meets its Verus ensures, and `writer_authorized(key, in_scope(Own, ..)) ==> key && same_cell && same_domain && same_pool && !reserved` (`k1_writer_key_needs_scope`). A domain verb is in scope iff same cell, same domain and not reserved; an own verb implies a domain verb (`r88_domain_verbs_stay_in_the_domain`). Shells and the mutation controls below are written; running Verus is owed.
  (2) **Keeper classification.** Every `SegRequest` that touches a segment is classified by `verb_class`: `Genesis`, `Append`, `Beacon`, `Trim` are `Own`; `Query`, `Read`, `Describe`, `PlainBatch`, `Fence`, `Repair`, `Drop` are `Domain`. No request reaches a segment handler unless `authority` returned `Some`, and `authority` returns `Some((writer, scoped))` only with `writer ==> in_scope(Own, ..)` and `writer || scoped`. Prove that no `Append`, `Beacon`, `Trim` or `Genesis` is admitted from a caller out of own scope, and no request at all from another cell or domain or from a reserved pool.
  (3) **Genesis domain attestation.** A keeper admits `Genesis{g}` only if `caller.domain == Some(g.domain)`, so every admitted segment's domain is its creator's certificate domain (`Segments::genesis`, `Segments::durable_step`).
  (4) **Certificates.** `named` returns a caller iff the certificate has exactly one node, cell and pool SAN, at most one domain SAN that parses as a `DomainId`, a domain iff its pool is not reserved, and no unknown `urn:logkeeper:` kind; a renewal keeps node, scope and domain (`ReloadingIdentity::reload`).
maps-to: `law::{VerbClass, in_scope, writer_authorized}`; `keeper::core::{in_scope, verb_class, authority}`; `Segments::{live_request, read_durable, genesis, durable_step}`; `logkeeper_net::named`; Lean, if modelled, next to `verification/lean/Logkeeper/Ideal/System.lean`.
mutation-controls: `reserved-pool-in-scope` (drop `!reserved`), `own-verb-crosses-pool` (`VerbClass::Own => true`), `verb-crosses-domain` (drop `same_domain`), `writer-key-out-of-scope` (drop `scoped`) in `verification/verus/log_rules/area.json`. Keeper level, each must fail a named regression: classify `Trim` as `Domain` (`another_pool_of_the_domain_reads_fences_and_drops_but_never_writes`); drop the `(!writer && !scoped)` arm of `authority` (the same test, `Beacon`/`Trim` from a neighbour pool); pass `true` for `same_domain` in `keeper::core::in_scope` (the same test, the `stranger` rows, and `a_keeper_serves_its_cell_by_pool_and_refuses_other_cells`); accept a data-pool certificate without a domain in `named` (`a_data_pool_certificate_must_name_one_domain`).

## R88-GC Cross-pool references: no drop before coverage along a Moved edge; a split parent stays until every successor re-roots
status: todo
files: law/src/acceptance.rs (`drop_coverage_admitted`, `split_successor_releases`, `drop_end`, `drop_covers`); contract/src/roles.rs (`admit_drop`, `successor_releases_parent`, `basis_checkpoints`, `predecessor_checkpoints`); src/log/maintenance.rs (`drop_orphans`, `drop_orphan_key`); keyhome/src/segment.rs (`envelope`, `open_payload`, `list_segment_keys`)
spec: R88 contract §5 (RTDB `holistic-rtdb/implementation/status/r88-logkeeper-contract.md`); SPEC "Guarded drop across pools". A checkpoint covers a drop of `S` iff it names `S.db`, or, only along `End { cause: Moved { to } }` recorded in `S`'s head with `to.1 == S.db.db`, the database `(S.db.cell, to.0, to.1)` with a segment of `S`'s storage domain, and `through >= E(S)`. A Hot split's parent keeps every segment until each successor head is read, names no checkpoint of the parent's database, and rests on a verified checkpoint of its own.
obligation: (1) **Law.** `drop_coverage_admitted` and `split_successor_releases` meet their Verus ensures (written as source postconditions; shells owed).
  (2) **No drop before coverage along the edge.** For every reachable state, `admit_drop(S, cp) = Ok` implies `drop_coverage_admitted(cp.db == S.db, cp.db == edge(S), same_database, same_domain)` and `cp.through >= E(S)`, where `E(S)` is the end recorded by the predecessor that names `S` in the Hot chain at `S`'s own head or at the head the edge leads to, else the sealed end, else the fenced quorum's target. No checkpoint of a pool off the edge, another database or another domain is admitted.
  (3) **Split retention.** If `S` belongs to a database whose head is a Hot split (`split_segment().is_some()`), `admit_drop(S, _) = Ok` implies every successor head was read and `split_successor_releases(true, false, true)` held for it at that read. An unborn, unreadable or out-of-scope successor head, or a Hot successor chain whose walk stops at an unreadable predecessor, refuses `Needed`.
  (4) **Keys.** A listed key is reported with pool `p` only if its v3 envelope opens under KEK `p` with AAD `(p, db, segment, expected)`; `get(db, S)` never returns a key wrapped under a pool other than `db.pool`. A moved predecessor named by its successor's chain (its predecessor segment, or a checkpoint it woke from) is never deleted by `drop_orphans` or `drop_orphan_key`.
maps-to: `law::{drop_coverage_admitted, split_successor_releases}`; `logkeeper_contract::admit_drop`; `Log::{drop_segment, drop_orphans, drop_orphan_key}`; `keyhome::SegmentKeys::{leased_segment_key, list_segment_keys}`; Lean `Step.drop`/`Step.dropOrphan` if extended to pools.
mutation-controls (to write): `coverage-off-edge` (`along_moved => true`), `coverage-crosses-domain` (drop `same_domain`), `split-released-unread` (`read => true`), `split-released-before-reroot` (drop `own_basis`). Each must fail a named regression: `tests/log/cross_pool_gc.rs::a_moved_segment_is_dropped_under_the_target_pools_checkpoint` (first two), `a_hot_split_parent_survives_until_every_successor_reroots` (last two); and the law tests `drop_coverage_follows_only_a_recorded_move_in_the_domain`, `a_split_successor_releases_the_parent_only_once_rerooted`.

## R88-TAKEOVER Live cross-pool move: strictly rising epoch, the old writer loses three ways
status: todo
files: law/src/head.rs (`transition`: Hot × `Moved { checkpoint: None }`); src/seal_plan.rs (`fenced_successor`); contract/src/head.rs (`EndCause::Moved { last }`, `HeadRecord::{bytes, decode}`); src/log/mod.rs (`HeadAuthority::{scoped_own, scoped_domain, foreign_ending, scoped_foreign_head, live_move}`); src/log/heads/seal.rs (`seal_steps`); src/log/heads/take_over.rs (`take_over`, `adopt`); verification/verus/log_rules/laws.rs (`successor_refines_admission`)
spec: R88 contract §2-§4 (RTDB `holistic-rtdb/implementation/status/r88-logkeeper-contract.md`); API-v1 §3.2 and §3.6.
obligation: (1) **Law.** `transition(Hot, End(Moved { checkpoint: None }), r)` is `Fence` for `NotRun`, `Unreachable` for `NoQuorum`, `End { Moved, E }` for `Fenced(E, _)`; the table stays total and the other rows are unchanged (the Verus ensures of `transition`, and `successor_refines_admission` commits it). Running Verus is owed.
  (2) **Epoch.** A take-over observing `head/p` at `v` installs exactly `End { Moved { to: (q, db), last: S } }` at `v + 1` in `head/p` and `Hot { S' }` at `v + 2` in `head/q`, with `S'.predecessor = Segment { S, end: E, chain, fence }`, `S'.base = E + 1`, the same domain and feed key. No other write ever creates `head/q` for `db` at a version `<= v + 1`.
  (3) **The old writer loses.** After step 1 (a quorum fenced `S`), (a) no `Append` to `S` is admitted at a quorum (keeper K-fence), (b) its CAS on `head/p` from `v` fails (the register is at `v + 1`, an `End`, and every seal of an `End` is refused), and (c) it cannot create `head/q` (create-only; and it is not in pool `q`). Hence no record above `E` is ever committed under `S`, and the history continues only in `S'`.
  (4) **Adoption is unique and idempotent.** Any number of adopters racing from the same `End { Moved }` create exactly one `head/q`; each loser's `S'` is fenced unused (lost CAS) or recorded as an orphan (ambiguous), never installed (`law::after_cas`).
  (5) **Scope.** A seal from a pool other than `db.pool` is admitted only for `End(Moved { to: (own pool, db.db), checkpoint: None })` from `Hot`, `End(Terminal)` and `End(Lost)`, and only when the head names the sealer's domain; every other foreign seal is `NotInScope`; a live move anywhere else is `InvalidBasis`; an `End { Moved { last } }` whose `last.domain` is not the adopter's is never adopted.
maps-to: `law::transition`; `seal_plan::{successor, fenced_successor}`; `Log::{seal_steps, take_over, adopt}`; Lean `verification/lean/Logkeeper/Ideal/Term.lean` (`Head.moved (some S)`) and `System.lean` (`Step.adopt`).
mutation-controls: Each must fail a named check. (a) Restore the pre-fence `InvalidBasis` row for Hot × `Moved { checkpoint: None }`: (1), `law/src/head.rs::tests::transition_matches_the_api_v1_table`, `tests/log/live_move.rs::a_live_move_takes_a_hot_log_into_another_pool_of_the_domain`. (b) Create `head/q` at `ended.version` (not `+ 1`): (2), the same test (`v + 2`). (c) In `adopt`, use `Condition::Matches` or skip the `head/q` presence check and put unconditionally: (4), `an_interrupted_live_move_is_completed_by_one_adopter`. (d) In `foreign_ending`, admit `Next::Hot`: (5), `a_foreign_pool_may_only_end_a_head`. (e) Drop the `last.domain` check in `adopt`: (5), `a_live_move_into_another_domain_is_not_adopted`. (f) In `live_move`, drop `to.1 != db.db`: (5), `a_foreign_pool_may_only_end_a_head`.

## R88-FEED Pool-feed reads are domain-wide, learned only from attested sources
status: todo
files: keeper/src/store/owner/incoming.rs (`OwnerJournals::{feed_reader_in_scope, learn_domain, authorize_read, read_access, routing, receive}`); keeper/src/store/owner/domains.rs (`PoolDomains::{open, learn}`, `decode`); server/src/forwarding/demand.rs (`PoolDemand::observe`); src/log/advances.rs (`check_advance_scope`, `advances_from`, `Refused`, `keeper_refusal`); testkit/src/memory.rs (`admits_advance`), testkit/src/advance_feeds.rs (`pool_domain`)
spec: R88 contract §2 (`await_advance` and every pool-feed read are `Domain` verbs).
obligation: (1) **Admission.** An owner serves a read of stream `(c, p)` (`Read`, `Tail` and its held form, `Replay`, `ReplayCursor`, `Routes`) iff `c` is its cell, `p` is a data pool, and either the caller's scope is `(c, p)` or the caller is a data-pool node of `c` whose certificate domain equals the domain the owner has bound to `(c, p)`.
  (2) **Binding only from attested sources.** `(c, p) ↦ d` is bound only from an own-pool caller's certificate domain or from an applied `Forward` whose genesis names `db = (c, p, _)` and `domain = d` (keepers admit that genesis only from a creator certified in `d`). Two different observations make the pool `Conflicting`, never readable across pools again. An unbound pool is refused (fail closed).
  (2b) **Durability.** A binding or conflict is durable before memory holds it (a failed write leaves it unlearned), and a reopened owner restores exactly the stored bindings before serving; stored records that disagree for one pool restore `Conflicting`. So the admitted set after a restart includes every binding admitted before it, and a conflict is never lost.
  (3) **Client.** Every page entry a client accepts names its own domain; an owner's `NotInScope` is the client's `NotInScope`.
  (4) **Discovery demand.** An authorized owner read that needs a missing local view signals discovery before refusing `Busy`. A refusal at scope admission signals nothing. Discovery can start a follower and never refreshes its existing idle deadline.
  The Lean projection `verification/lean/Logkeeper/Feed/OwnerRead.lean` (`authorizeRead`, `authorized_binds_scope`) still models the exact-scope rule and must be restated: an authorized read binds the caller to the stream's cell and either its pool or its bound domain.
maps-to: `OwnerJournals::feed_reader_in_scope`; Lean `Feed/OwnerRead.lean`.
mutation-controls: Each must fail a named check. (a) In `feed_reader_in_scope`, admit a caller with no domain or skip the binding comparison: (1), `keeper/src/store/tests.rs::authenticated_owner_forwarding_resumes_after_a_reopen`. (b) Learn the domain from a cross-pool reader: (2), the same test (the first other-pool read is refused). (c) Drop the page-domain check in `advances_from`: (3), none yet (owed: a fake owner serving another domain's entries). (d) Keep bindings in memory only (skip `PoolDomains::open`'s restore or `learn`'s publish): (2b), `keeper/src/store/owner/tests/domains.rs::a_reopened_owner_keeps_its_pool_domains`. (e) Restore disagreeing records as the first or last one: (2b), `keeper/src/store/owner/domains.rs::tests::disagreeing_records_restore_as_conflicting_and_garbage_refuses`.

## R128-IPV6-ONLY Member addresses are IPv6 only; hints and the signed presence carry the IPv6 endpoint set
status: todo
files: proto/src/member.rs (`member_address`, `member_endpoint`); proto/src/hint.rs (`KeeperHint::{bytes, decode}`, `canonical_addresses`, `addresses_encodable`); proto/src/directory/view_lease.rs (`LeaseDirectory::endpoints`); server/src/forwarding.rs (`DirectoryDiscovery::locate`); server/src/config.rs (`Config::{validate, bind}`, `HintConfig::advertised`); server/src/serve.rs (`admit_peer`, `accept_connections`); net/src/transport/discovery.rs (`dial`, `StaticDiscovery::{parse, locate}`); net/src/transport/client.rs (`Client::open`); src/node.rs (`HintDiscovery::locate`); verification/lean/Logkeeper/KeeperDirectory.lean
obligation: Supersedes R109-DUAL-STACK (deleted with the dual-stack code). (0) **Member rule.** `member_address(a)` is `Ok` iff `a` is IPv6 and not IPv4-mapped (`::ffff:0:0/96`); `member_endpoint(t)` is `Ok` iff `t` parses as a socket address `a` with `member_address(a)` `Ok`, a unicast non-unspecified address, a nonzero port and no zone id. (1) **Codec.** `KeeperHint::decode (bytes h) = some h` for every hint whose address list is canonical (strictly increasing, 1 to `MAX_HINT_ADDRESSES`, each `member_endpoint`-valid and equal to its endpoint's canonical text); `bytes` is `None` and `decode` is `None` for any other list. So a decoded hint, and the signed `KeeperPresence` that carries it, never names an IPv4 or IPv4-mapped address. (2) **Authentication.** `LeaseDirectory::endpoints` and `DirectoryDiscovery::locate` return exactly the address set of the unfenced signed presence of the admitted session, never an address outside it (hence IPv6 only, by (1)). (3) **Dialer.** `dial(xs, deadline, connect)` calls `connect` only with addresses `a` for which `member_address(a)` is `Ok`, each at most once, in the order given (literals) or resolved (names). An endpoint refusal can determine `NotMember(reason)` only before any attempt. If at least one connection was attempted and none opened, the dial returns `Unreachable` with every attempted endpoint and its outcome. (4) **Listener and admission.** `Config::bind` and `Config::serve` refuse a listener address that fails `member_address`; `Config::bind` sets `IPV6_V6ONLY`; `accept_connections` hands a socket to TLS only when `admit_peer(peer)` is `Ok`. (5) **Identity is address-free.** `Client::open` accepts a connection iff the answering certificate's URN SANs name the dialed keeper in the `keepers` pool of the node's cell, whatever IPv6 address answered.
maps-to: `member_address`; `member_endpoint`; `KeeperHint::{bytes, decode}`; `LeaseDirectory::endpoints`; `DirectoryDiscovery::locate`; `dial`; `admit_peer`; Lean `KeeperDirectory.lean` (`IPv6EndpointSet`, `authenticated_endpoints_exact`). The Lean projection takes canonical parsing and authenticated session evidence as premises. Its run is queued for proof-runs.
mutation-controls: Each must fail a named check. (a) In `member_address`, accept IPv4-mapped addresses: (0), `proto/src/member.rs::tests::only_ipv6_is_a_member_address` and `server/src/serve/serve_tests.rs::the_accept_loop_refuses_ipv4_mapped_and_ipv4_peers`. (b) In `addresses_encodable`, drop the `member_endpoint` check: (1), `proto/src/hint.rs::tests::a_hint_with_an_ipv4_address_neither_encodes_nor_decodes`. (c) In `addresses_encodable`, drop the strictly-increasing or canonical-text check: (1), `proto/src/hint.rs::tests::hints_carry_every_ipv6_endpoint_of_a_keeper`. (d) In `LeaseDirectory::endpoints`, return the first address only: (2), `server/src/forwarding.rs::tests::forwarding_resolves_only_the_endpoint_authenticated_by_keeper_presence`. (e) In `dial`, enqueue a refused address: (3), `net/src/transport/discovery.rs::tests::an_ipv4_address_is_refused_and_never_dialed`. (f) In `Config::bind`, skip `listen_address` or turn `IPV6_V6ONLY` off: (4), `server/src/config.rs::tests::{an_ipv4_listen_is_refused, an_ipv6_listen_binds_ipv6_only}`. (g) In `Client::open`, skip the node check: (5), `server/src/serve/serve_tests.rs::an_ipv6_keeper_answers_as_itself_and_never_over_ipv4`. (h) Let an admission refusal hide a failed IPv6 attempt: (3), `net/src/transport/discovery.rs::tests::a_dial_reports_attempted_endpoints_even_when_an_address_is_refused`.
