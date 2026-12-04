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
status: claimed: codex-logkeeper 2026-12-04T13:03:39+0100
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
