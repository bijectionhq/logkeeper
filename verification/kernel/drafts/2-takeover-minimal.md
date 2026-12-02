# Boundary 2: takeover and liveness, "who may seal" (minimalist draft)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d` (checkout `/Users/sachaichbiah/code/lk-kernel-design`).
Inputs: `verification/kernel/00-guarantees.md` (**GL**), `verification/target-journal.md` (**TJ**),
`verification/formal-inventory.md` (**FI**), `verification/writer-driven-endgame.md`, the RTDB doc
`origin/main:dev/doc/rtdb-multi-writer-driven.md` (**RTDB §n**), and the code cited inline.

Lens: minimalist. Every mechanism must name the guarantee that forces it, or go.

---

## 0. Summary

The design rests on one idea. **The kernel has no sealing policy.** Any identity in a
keeper's `writers` may call `seal`. Safety comes from G2 alone, and that holds for every
interleaving of sealers. The three sealers named in the task reduce to two policies,
each a pure function, and neither one lives inside the kernel:

| Today | After |
| --- | --- |
| Live writer seals when its consumer decides | Unchanged. **RTDB owns "who should be writing"** (lease records, clock agreement, `competing_seal`). Logkeeper reads none of it. |
| RTDB lease records "in-stream" | Not a sealer. They are opaque consumer records that feed RTDB's decision to call `seal`. |
| Repairer seals idle streams (`src/stream/repair.rs`) | **Logkeeper owns "does the stream have `n` healthy copies"** (G14). The only Logkeeper seal policy is one pure function, `repair::decide(Probe) -> Decision`, verified in Verus and linked to Lean. |
| Operator CLI seals the journal stream at `promised + 1` (`writer/reconfigure.rs:361-367`, TJ §18) | A consumer of the journal stream, like RTDB. It is an explicit operator action, under the same G2 safety and the same repairer back-off. |

The live writer's lane-loss detection never seals (TJ §5.4). It becomes a second pure
function, `writer::due::lane_due`.

Three repository findings motivate the changes. All three are verified in code.

- **F1. The repairer can fence twice, and can fence a writer that is not quiet.**
  `repair_stream` (`src/stream/repair.rs:631-677`) loops `ATTEMPTS = 3` times. On
  `Fenced { current }` from either `seal` or `reconfigure_lost`, it seals again at
  `current + 1` without re-testing idleness. Suppose a live writer, or an RTDB candidate
  that just took over, re-seals after the repairer's first seal. The repairer then fences
  it a second time. That breaks GL G14.3 ("at most one fence per move, and only of a
  writer quiet for at least `idle_after`") and A7. The `Unavailable` arm also re-reads
  `promised` and re-seals.
- **F2. Idle streams on retired, re-keyed or quarantined members are never moved by the
  daemon.** `daemon.rs:158-163` declares a keeper lost only when it is unreachable for
  `lane_timeout`. A quarantined copy answers `NotFound` (`keeper/mod.rs:911-913`), and a
  retired or re-keyed keeper stays reachable, so the daemon never lists them. This is
  wider than the quarantine gap in TJ §18. The endgame §4.10 table (lines 582-583) promises
  that "writers, and the repairer for idle streams" handle rotation and retirement.
- **F3. The only clock in keeper stream state exists to feed the repairer.**
  `KeeperState.touched: Instant` (`keeper/state.rs:573, 829, 1630, 1677`) becomes
  `StreamView.idle_ms` (`wire.rs:270-271`). It sits outside every model: Lean
  `StreamJournal.Keeper` has no time. It is reset by a keeper restart. Every mutation,
  including the repairer's own failed promise, resets it.

---

## 1. Guarantees delivered and assumptions

| G | What this boundary owns | Part |
| --- | --- | --- |
| **G2** | That safety does not depend on who seals. The repairer is just another proposer. | Law T1 (meta) |
| **G9** | The repairer and the operator are authenticated `writers`. Clients never seal. | Unchanged |
| **G11.1** | The repairer never acts on a minority: no seal without a majority of the governing ensemble answering. | Law T6 |
| **G13.1–13.5** | Progress for the holder, obstruction-free `seal`, `head(Acknowledged)` after writer loss, and termination of every machine. The journal has no writer-replacement timeout. | L1–L4 |
| **G14.1** | A live writer restores without a fence. | L5, `lane_due` laws |
| **G14.2** | The repairer restores idle streams, including copies that are quarantined, retired or re-keyed on reachable keepers. | L6, T7 |
| **G14.3** | At most one fence per move, and only of a writer quiet toward a majority for `idle_after`. | T2–T5, L7 |
| **G14.4** | No spare that keeps the domain rule means `Degraded`, never a placement against G4. | T8 (the domain predicate is owned by the placement/G4 boundary) |

**Assumptions** (GL §1):
- **Safety-of-policy laws (T\*)** use only A-crash, A-store and A-writers, plus the
  repairer's local timer.
- **G14.3's time bound** additionally needs a timer-rate bound. It is stated inside
  A-sync as `ρ`: local monotonic timers advance at a rate in `[1/(1+ρ), 1+ρ]` of real time.
  G14.3 is a quality-of-service law, not safety, and **no G1–G9 theorem uses it.**
- **Liveness (L\*)** uses A-sync (GST, message bound `Δ`, processing bound `π`) and A-loss(f).
- **None** uses A-clock, A-keys or A-crypto. The repairer verifies the authority through
  `journal-history`, but its decisions do not depend on signatures beyond "the governing
  ensemble is the verified one".

**Consumer obligations** (RTDB side, stated here and owned there; RTDB is read-only for this
draft):
- **O-R1.** A candidate seals only after the lease lapses, or after a `WriterRelease`
  (RTDB §4.2 Takeover, step 1).
- **O-R2.** A seal that no `Lease` record follows is not a holder. RTDB already picks
  `max(state.epoch, last_allocated, competing_seal) + 1`, and waits only for a competitor's
  *lease*. The repairer writes none, so RTDB re-takes at once. This needs to be stated, not
  built.
- **O-R3.** A live writer commits at least every `P_lease`, with
  `P_lease + δ < idle_after / (1 + ρ)`. Here `δ` is the time an issued mutation takes to
  reach every live member. RTDB's idle `Lease` appends meet this with a 2–3 s cadence against
  60 s (RTDB §4.2 Failures, TJ §11.1). This is what makes "only parked or stalled streams are
  ever fenced" true.

---

## 2. The minimal kernel for this boundary

### 2.1 State

**Keeper:** no new state. **Delete** `touched` (`keeper/state.rs:573`) and `idle_ms`
(`wire.rs:270-271`, `codec.rs:280, 309, 583`, `keeper/memory.rs:159`, `keeper/mod.rs:1437`,
`keeper/state.rs:644-649`). Keeper per-stream state becomes clock-free, which matches the Lean
`Keeper`.

**Observation**, the existing `observe -> View` (GL §3) projected to a mark:

```rust
/// Every field the kernel changes on any non-idempotent mutation (law K-mark).
pub struct Mark {
    promised: Option<(Epoch, u128 /* proposal */)>,
    synced: Option<Epoch>,
    tail: Lsn, head: Lsn, floor: Lsn,
    chain_tail: LinkIndex, chain_head: LinkIndex,
}
```

**Repairer soft state:** `first: BTreeMap<StreamId, (Instant, Vec<(KeeperId, Status)>)>`, the
first sample of each candidate stream. Losing it on restart only delays action by
`idle_after`, so it is never persisted.

### 2.2 Primitives (exact signatures)

The kernel adds **no** primitive. This boundary uses `seal`, `observe` and `Reconfigure`
through `Writer`, plus `List` and `Discard` (maintenance, GL row 22).

Pure decision functions (new; Verus-verified; Lean-linked):

```rust
// src/stream/repair/decide.rs
pub enum Status { Answered(Mark), Missing /* NotFound, quarantined or departed while the chain names it */, Silent }

pub struct Member { keeper: KeeperId, enrolled: bool /* in roster */, key_current: bool, status_first: Status, status_now: Status }

pub struct Probe {
    governing: Vec<Member>,      // verified ensemble, n = 2f+1, in slot order
    others: Vec<Status>,         // answering learners and other holders (copies listed for this stream)
    elapsed_ms: u64,             // repairer monotonic time between the two samples
    silent_ms: Vec<u64>,         // per governing member: time unanswered (repairer's own timer)
    idle_after_ms: u64,
    lane_timeout_ms: u64,
}

pub enum Decision {
    Healthy,                     // no member lost
    Wait,                        // a member lost, but not yet quiet for idle_after
    Active,                      // some answering copy progressed: a writer is there
    Lost,                        // fewer than f+1 members usable: fail closed (G11)
    Seal { epoch: Epoch, slot: usize },  // epoch = 1 + max promised seen, slot = first lost member
}

pub fn lost(member: &Member, silent_ms: u64, lane_timeout_ms: u64) -> bool;
pub fn quiet(first: &Status, now: &Status) -> bool;      // both Answered and equal
pub fn decide(probe: &Probe) -> Decision;

/// The only legal reaction to the seal's reply. Never re-seals.
pub enum AfterSeal { Reconfigure, Stop }
pub fn after_seal(reply: SealOutcome) -> AfterSeal;      // Ok -> Reconfigure; Fenced | Unavailable | _ -> Stop
```

```rust
// src/stream/writer/due.rs (extracted from writer/reconfigure.rs:476-505, unchanged meaning)
pub enum Due { Lost(usize /* slot */), Rotate(usize), None }
pub fn lane_due(lanes: &[Lane /* behind, refused, silent_ms */], enrolled: &[bool], key_current: &[bool], lane_timeout_ms: u64) -> Due;
```

The spare is chosen by `placement::spare` (`src/stream/placement.rs`), which is already pure.
Its domain-rule law belongs to the placement/G4 boundary. This boundary consumes only
`spare = None ⇒ Degraded`.

### 2.3 Rules in one place

`decide(probe)`:
1. `L` = governing members with `lost(m)`: `Silent` for at least `lane_timeout`, `Missing`,
   `!enrolled`, or `!key_current`.
   - `L = ∅` gives `Healthy`.
   - `|governing \ L| ≤ f` gives `Lost`.
2. If any copy that answered both samples (a governing member, learner or other holder) is
   not `quiet`, the result is `Active`.
3. Let `Q` be the governing members quiet across both samples. If `|Q| ≤ f`, or
   `elapsed < idle_after`, the result is `Wait`.
4. Otherwise the result is `Seal { epoch: 1 + max(promised epochs in all marks), slot: min slot in L }`.

Shell after `Seal`:
- `seal(epoch)` once;
- if `after_seal` says `Reconfigure`: `reconfigure_lost(slot)`. A `Fenced` from it means
  `Stop`.
- The sampled window starts over in either case, and the repairer's own promise changes
  the marks.

### 2.4 Deleted, merged, moved

| Mechanism | Where | Verdict | Forcing guarantee / reason |
| --- | --- | --- | --- |
| `ATTEMPTS` re-seal loop and `promised()` helper | `repair.rs:44, 612-677` | **Delete** | Violates G14.3 (F1). Epoch choice moves into `decide`. |
| `touched`, `idle_ms` | keeper state, wire, codec | **Delete** | Replaced by two marks the repairer samples itself (F3). No guarantee needs a keeper clock. |
| `gone()` and the two `idleness()` passes | `repair.rs:430-446, 588-596` | **Merge** into `decide` | One pure predicate. |
| Writer `due()` | `writer/reconfigure.rs:476-505` | **Extract** to `writer/due.rs` | Makes it pure for Verus. |
| `restore_damaged`, `restore`, `Restorations`, `log_restorations`, and the `Damaged`/`Restore` requests | `repair.rs:448-547`, `daemon.rs:167-168, 229-248` | **Delete** (GL row 15) | Damage counts as member loss through `Missing`, and T7 restores it. |
| Per-keeper "lost" (unreachable only) | `daemon.rs:158-163` | **Replace** by per-(stream, member) `lost` | G14.2 (F2). |
| "Run one repairer" (TJ §5.6) | spec | **Delete the constraint** | Stop on `Fenced` plus marks reset by the repairer's own seal make two repairers fence at most once per `idle_after`. |
| `Reconfiguration::Lost` probe using `Check` with the writer's epoch | `reconfigure.rs:289-299` | **Keep** in the shell; `decide` already returns `Lost` | — |
| Repairer `Outcome::{Discarded, Degraded, Lost, Failed, Reconfigured, Active}`, gauges | `repair.rs:47-67, 108-176` | **Layer** | Reporting only. |
| Journal-level writer lease or writer-replacement timer | not built | **Never add** | G13 and RTDB §4.2: "Logkeeper has no writer-replacement timeout". |
| RTDB lease, `WriterRelease`, clock agreement, `competing_seal` | RTDB | **Stays in RTDB** | "Who should be writing" is a consumer concern. |
| A repairer-only capability (seal + links only) | not built | **Do not add** (OD-T5) | No guarantee forces it under A-writers. |

---

## 3. Core laws (ready to become Lean theorems)

Notation:
- `n = 2f+1` and `maj S ≡ 2·|S| > n`.
- A *window* `[t0, t1]` is the time between the repairer's two samples.
- `accepts k m t` means keeper `k` durably applied a non-idempotent mutation `m` at time `t`.

### 3.1 Kernel lemma (proved in the kernel model, used here)

**K-mark** (`mark_changes_on_mutation`): `Step k m k' ∧ ¬ Idempotent k m → mark k' ≠ mark k`.
Here `Idempotent` covers an identical append retry, a trim to the current floor, a re-promise
at the same `(epoch, proposal)`, and a publish of the current head. **This lemma is what
licenses deleting `idle_ms`.** If it fails for some request kind, that kind must enter `Mark`.

### 3.2 Policy-safety laws (no timing)

- **T1** `fence_independent_of_sealer`: G2 (`seal_fences_and_covers_acknowledged_appends`,
  `late_lower_epoch_cannot_extend_after_seal`) holds for every execution whose seals come
  from an arbitrary set of proposers. The kernel `Step` has no role parameter. *(A restatement
  check: today's `StreamJournal.Execution` already quantifies over identities. The law fixes
  this as a theorem, so no future model adds a role.)*
- **T2** `seal_only_when_quiet`: `decide p = Seal e s →`
  - `maj {m ∈ gov | quiet m}`, and
  - every copy that answered both samples is `quiet`, and
  - `p.elapsed ≥ idle_after`.
- **T3** `seal_epoch_fresh`: `decide p = Seal e s → ∀ mark in p, mark.promised.epoch < e`.
- **T4** `quiet_window_no_acceptance`: in any reachable timeline, suppose `mark k (t0) = mark k (t1)`
  for `k ∈ Q`, and no other mutation interleaves (K-mark). Then `¬∃ m t, t ∈ [t0,t1] ∧ accepts k m t`.
  - Corollary **T4c** `steady_writer_never_fenced`: assume a writer issues a mutation at least
    every `P`, every issued mutation is accepted by every live governing member within `δ`,
    `P + δ < idle_after/(1+ρ)`, and repairer-answering keepers are live. Then no repairer seal
    fences it.
- **T5** `one_fence_per_move`:
  - (a) `after_seal r ≠ Reconfigure → shell issues no further seal for this decision`.
  - (b) The repairer's own seal is accepted by some `k ∈ Q` (it needs a majority, which meets
    `Q`), so by K-mark `mark k` changes. The next `Seal` decision for that stream therefore
    needs a fresh window of at least `idle_after`.
  - Hence between two repairer seals of one stream, at least `idle_after` passes, and each
    is preceded by T2.
- **T6** `no_minority_action`: `decide p = Seal _ _ → maj {m ∈ gov | Answered both}`, and
  `|gov \ L| ≤ f → decide p = Lost`.
- **T7** `lost_is_complete`: `m ∈ L ↔ silent_ms ≥ lane_timeout ∨ Missing ∨ ¬enrolled ∨ ¬key_current`.
  `decide p = Healthy ↔ L = ∅`. (This closes F2.)
- **T8** `no_spare_degraded`: the shell maps `spare = None` to `Degraded` and invokes no
  `Reconfigure`. Validity of the spare is the G4 boundary's `spare_keeps_domain_rule`.
- **T9** `lane_due_never_seals`: `lane_due` returns only `Lost(slot)`, `Rotate(slot)` or
  `None`, and its executor (`reconfigure_lost` under the open epoch) issues no `seal`
  (TJ §5.4). Plus `lane_due = Lost s ↔ refused ∨ (behind ∧ silent ≥ lane_timeout) ∨ ¬enrolled`,
  matching `reconfigure.rs:482-495` exactly.

### 3.3 Liveness laws (A-sync: after GST, delay at most `Δ`, processing at most `π`, timers rate-bounded by `ρ`)

Each law is a *bounded-response* statement over timed executions, with no temporal-logic
operator:
`∀ x : TimedExec, PartialSync x GST Δ π ρ → ∀ t ≥ GST, Pre x t → ∃ t' ≤ t + B, Post x t'`.

- **L1** `holder_completes` (G13.1): the holder of the maximum promise on a responsive
  majority `M` of every ensemble the operation touches. With no seal at a higher epoch
  invoked in `[t, t+B]`, `append`, `trim` and `head(Linearizable)` complete with `B = 2(Δ+π)`
  per round, and at most 2 rounds for `head` (TJ §6.2).
- **L2** `seal_obstruction_free` (G13.2): suppose no seal at an epoch `≥ e` by another
  proposal is invoked in `[t, t+B]`. Then `seal(e)` completes with
  `B = (λ+1)·3·2(Δ+π)`, where `λ` is the number of `Reconfigure` links after the proposer's
  `chain_head`. Each `Stale` pass consumes one link (TJ §5.5).
- **L3** `acknowledged_head_completes` (G13.3): needs only a responsive majority. No writer
  is needed.
- **L4** `machine_terminates` (G13.5): for every proposer `Operation`, there is a measure
  `μ : State → ℕ` such that every `advance` either returns `Complete` or strictly decreases
  `μ`, or returns `Pending`/`Sleep` while an outstanding `Send` holds a deadline. (Verus
  `decreases`, linked.)
- **L5** `live_writer_restores` (G14.1): a lost member, a spare `d`, and a live holder. Then
  within `lane_timeout(1+ρ) + tick + C(d) + B_barrier` the `Reconfigure` commits, with no
  `seal` invoked (T9). `C(d)` is the copy time of the retained bytes.
- **L6** `repairer_restores_idle` (G14.2): the repairer runs, a majority of the governing
  ensemble is responsive, a spare exists, and no other proposer mutates in `[t, t+B]`. Then
  within `max(lane_timeout, idle_after)(1+ρ) + probe + L2.B + C(d) + B_barrier` the stream
  is restored.
- **L7** `repairer_does_not_obstruct` (G13 with RTDB): suppose a consumer candidate seals at
  `e' > e_r` after the repairer sealed `e_r` and appends within `idle_after/(1+ρ)` (O-R2,
  O-R3). Then the repairer issues no further seal before the candidate's lease lapses, by T5
  and T4. So the consumer's takeover is obstruction-free with respect to the repairer.

### 3.4 Lean model structure

**New:**

| File | Contents |
| --- | --- |
| `Logkeeper/Takeover/Decide.lean` | `Mark`, `Status`, `Member`, `Probe`, `Decision`, `lost`, `quiet`, `decide`, `afterSeal`, `laneDue`. Laws T2, T3, T5a, T6, T7, T8 and T9 (pure, by `decide`/`simp`/`omega`). Generic in `n`. |
| `Logkeeper/Takeover/Window.lean` | K-mark (against `StreamJournal.Step` or its GL successor `Kernel.step`), plus T4, T4c, T5b. These are timeline statements over `StreamTrace`'s `Timeline`. |
| `Logkeeper/Liveness/PartialSync.lean` | `TimedExec` (events with real timestamps), `PartialSync x GST Δ π ρ`, `Responsive M`. A round lemma: after GST, a request to a responsive keeper is answered within `2(Δ+π)`. |
| `Logkeeper/Liveness/Rounds.lean` | The per-operation round counts. Append is 1 round; seal is 3 rounds per pass with passes ≤ λ+1; head is ≤ 2 rounds; reconfigure is join + catch-up + barrier + link. Proved against the machine definitions: proposer measure `μ`. |
| `Logkeeper/Liveness/Progress.lean` | L1–L3, L5–L7, composed from Rounds, PartialSync and Decide. |

**Keep:**
- `StreamJournal.lean`, the G2 source theorems that T1 restates;
- `StreamProposer.lean` (ticket schedule; L4 extends it with `μ`);
- `StreamReconfiguration.lean` (two-majority link; L5 relies on its commit rule);
- `StreamTrace.lean` (the timeline that `Window.lean` uses), after its `StreamReplacement`
  import is dropped (GL row 24).

**Restate:**
- the `Fin 3` uses touched here, generalized to `n` per OD-2;
- `StreamProposer.DriverSchedule` over `Fin n`.

**Retire:**
- `StreamReplacement.lean` and `Kernel.lean` (GL rows 24–25). This boundary needs neither.
  `Kernel.lean`'s `generation` and `Placement` were an earlier "who may seal" model.

---

## 4. Rust shape

**Verified kernel (pure, sans-IO).** Each file uses the same `#[cfg_attr(verus_keep_ghost, verus_spec(...))]`
style as `writer/decision.rs`:
- `src/stream/repair/decide.rs`: `lost`, `quiet`, `decide`, `after_seal`. Scalars,
  `Option` tuples and fixed-length slices, so the `link/translate.py` subset accepts them.
  The majority count is a loop with a `decreases` clause.
- `src/stream/writer/due.rs`: `lane_due`.
- The existing `proposer::*::advance` gains a `decreases`-style ghost measure for L4 (one per
  machine, in the `stream_proposer` area).

**Thin async shell:**
- `src/stream/repair.rs` keeps only:
  - discovery: `List` per keeper, extended to report every copy that names a member,
    including quarantined copies on the listing keeper itself (flagged);
  - two `observe` samples per candidate, with the timestamps;
  - `verified_authority`;
  - building a `Probe`, calling `decide`, one `seal`, `after_seal`, one `reconfigure_lost`,
    and `Discard`.

  It contains no branching on epochs or idleness. Target: under 350 lines, against 689 today.
- `daemon.rs` keeps the probe loop. Its "lost keeper" notion is gone: it hands every listed
  stream's statuses to `decide`. Restoration code is deleted.

**Verus area `verification/verus/stream_repair/`** (`area.json`, `laws.rs`, `proof.rs`).

`laws.rs`:
- `one_quiet_member_cannot_seal` (n = 3)
- `a_progressing_learner_blocks_seal`
- `a_short_window_cannot_seal`
- `seal_epoch_exceeds_every_promise`
- `missing_member_counts_as_lost`
- `retired_member_counts_as_lost`
- `rekeyed_member_counts_as_lost`
- `minority_usable_is_lost`
- `fenced_reply_stops`
- `unavailable_reply_stops`
- `lane_due_ignores_quiet_lane_without_entries`

The last one documents the current behaviour, which is why the repairer exists.

**Verus-to-Lean links** (add to `link/specs.json` under `stream_repair`, and prove in
`link/Equivalences.lean`):

| Rust spec | Lean definition |
| --- | --- |
| `quiet` | `Logkeeper.Takeover.Quiet` |
| `lost` | `Logkeeper.Takeover.Lost` |
| `decide` | `Logkeeper.Takeover.decide` (`link_decide`) |
| `after_seal` | `Logkeeper.Takeover.afterSeal` |
| `lane_due` | `Logkeeper.Takeover.laneDue` |

---

## 5. Evidence besides proofs

**Simulation trace replay.**
- Add a repairer actor to the seeded keeper simulation (`src/stream/keeper/simulation/`).
- Each decision row is emitted as `(stream, probe, decision, seal reply, after_seal)`.
- `lean/run_stream_traces.py` replays every row through `Takeover.decide` and
  `Takeover.afterSeal` and requires equality.
- Two trace-level checks:
  - no two repairer seals of one stream are less than `idle_after` apart on the repairer's
    clock;
  - no repairer seal follows an acceptance at a `Q`-member inside its window.

**TLC.** A new `repair` scenario in `119-stream-journal`, with:
- actors: a writer, a repairer, and an RTDB-like candidate that obeys O-R1 and O-R2;
- a lost member and a quarantined member;
- fairness: `WF` on keeper steps and on repairer passes;
- laws:
  - safety: `AtMostOneRepairFencePerWindow`, `NoRepairOnMinority`, `NoFencedCommitted`
    (existing);
  - liveness: `<>Restored` under WF.

**Negative controls.** Each mutation must fail the named law.

| Control | Mutation | Must fail |
| --- | --- | --- |
| `repair-escalates` | Re-add the `Fenced → seal(current+1)` retry | TLC `AtMostOneRepairFencePerWindow`; Rust test `fenced_repairer_does_not_reseal` |
| `quorum-off-by-one` | `|Q| ≥ f` instead of `|Q| > f` (note `2·|Q| ≥ n` is *not* a valid control: equivalent for odd `n`) | Verus `one_quiet_member_cannot_seal`; Lean T2 link |
| `ignore-learners` | Drop `others` from step 2 | Verus `a_progressing_learner_blocks_seal`; TLC with long copy |
| `ignore-window` | Drop `elapsed ≥ idle_after` | Verus `a_short_window_cannot_seal` |
| `stale-epoch` | `epoch = max promised` | Verus `seal_epoch_exceeds_every_promise`; TLC `NoFencedCommitted` |
| `missing-is-answer` | Treat `Missing` as `Answered` | Verus `missing_member_counts_as_lost`; Rust test `quarantined_copy_on_reachable_keeper_is_replaced` |
| `unreachable-only` | `lost = Silent` only | Rust tests `retired_keeper_idle_stream_moved` and `rekeyed_…` |
| `mark-omits-tail` | Drop `tail` from `Mark` | Lean K-mark; trace replay |
| `minority-repair` | Drop the `Lost` branch | Verus `minority_usable_is_lost`; TLC `NoRepairOnMinority` |
| `lane-due-no-retire` | Drop `¬enrolled` from `lane_due` | Verus link `link_lane_due` |

Every Verus and link control goes into `controls.json` and `area.json` in the existing format.

---

## 6. Implementation steps (ordered; one owner per file set)

Each step must pass its gate before the next step that depends on it. The disk constraint
applies to this design pass, not to the implementers.

1. **Lean decision model.**
   - Owns: `verification/lean/Logkeeper/Takeover/Decide.lean`.
   - Gate: `lake build` with no `sorry`, standard axioms only; T2, T3, T5a, T6, T7, T8 and T9
     are proved.
2. **Kernel K-mark and window laws.**
   - Owns: `Logkeeper/Takeover/Window.lean`, plus a K-mark lemma in the kernel `Step` file
     (coordinate with the boundary that owns `StreamJournal`/`Kernel.step`).
   - Gate: K-mark, T4, T4c and T5b are proved.
   - If K-mark fails for a request kind, that kind's field is added to `Mark` before step 3.
3. **Pure Rust plus the Verus area.**
   - Owns: `src/stream/repair/decide.rs`, `src/stream/writer/due.rs`,
     `verification/verus/stream_repair/*`, and `src/stream/writer/reconfigure.rs` (the
     `due` call site only).
   - Gate: `verification/verus/run.py --area stream_repair` reaches `min_verified_functions`,
     every control fails as expected, and `stream_writer` is unchanged.
4. **Link.**
   - Owns: `verification/link/{specs.json, Equivalences.lean, controls.json, inventory.md}`.
   - Gate: `verification/link/run.py` passes with the 5 new equivalences, each control fails,
     and the axiom audit is clean.
5. **Repairer shell rewrite.**
   - Owns: `src/stream/repair.rs`, `src/stream/repair/daemon.rs`,
     `src/stream/repair/tests.rs`.
   - Deletes `ATTEMPTS`, `promised`, `gone`, `idleness` and all restore code.
   - Gate: these new tests pass, and the existing idle/active tests pass after being
     rewritten to two samples:
     - `fenced_repairer_does_not_reseal`
     - `two_repairers_fence_a_quiet_writer_once`
     - `quarantined_copy_on_reachable_keeper_is_replaced`
     - `retired_keeper_idle_stream_moved`
     - `rekeyed_keeper_idle_stream_moved`
     - `steady_writer_with_long_copy_never_fenced`
6. **List reports quarantined copies.**
   - Owns: the `List` handler in `src/stream/keeper/mod.rs` (`:957`) and its index.
   - Gate: a keeper test where a quarantined stream is listed and flagged, and every
     non-`List` request still gets `NotFound`.
7. **Delete the keeper clock.**
   - Owns: `src/stream/keeper/state.rs`, `keeper/memory.rs`, `keeper/mod.rs:1437`,
     `src/stream/wire.rs`, `src/stream/codec.rs`, and the wire tables.
   - Gate: `check_journal_wire.py` passes with the field removed, codec round-trip tests pass,
     and `git grep -n "idle_ms\|touched" -- src` is empty.
8. **Delete `Damaged` and `Restore`.**
   - Owns: the keeper handlers and wire tags. Shared with the storage boundary per GL row 15.
   - Gate: wire check, keeper simulation green, scrub still quarantines.
9. **Liveness Lean.**
   - Owns: `Logkeeper/Liveness/{PartialSync,Rounds,Progress}.lean`, and the `μ` additions in
     `StreamProposer.lean`.
   - Gate: L1–L7 proved with no `sorry`. L4's `μ` is linked to the Verus `decreases` measure
     on each `advance`; this adds rows to the `stream_proposer` area.
10. **TLC `repair` scenario.**
    - Owns: `verification/119-stream-journal/{StreamJournal.tla, run.py, EXPECTED.md}`.
    - Gate: the baseline passes, each fault fails its named law, and the liveness property
      holds under WF.
11. **Trace replay.**
    - Owns: `src/stream/keeper/simulation/*` (repairer actor) and `verification/lean/run_stream_traces.py`.
    - Gate: every decision row replays, plus the two trace checks and the `repair-escalates`
      and `mark-omits-tail` controls.
12. **Docs.**
    - Owns: TJ §5.6, §17 D5 and D10, §18, and FI (Properties gain G13/G14 rows, "Not covered"
      loses the repairer line, Verus area count corrected).
    - Gate: every FI row cites a passing artefact.
    - Send a note to the RTDB owner stating O-R1, O-R2 and O-R3. RTDB is not edited here.

Dependencies: 1→2→3→4; 5 needs 3; 6 and 7 come after 5; 8 is independent; 9 needs 1 and 2;
10 and 11 can run after 5.

---

## 7. Owner decisions

- **OD-T1. The idleness signal** (changes D5's definition and TJ §5.6 step 3; removes a wire
  field).
  - Options:
    - (a) keep the keeper-side `idle_ms`;
    - (b) the repairer samples `Mark`s twice, `idle_after` apart, and keepers hold no clock.
  - **Recommend (b).** The keeper becomes clock-free, matching every model. Quietness gets a
    Lean-proved premise (K-mark). A keeper restart no longer delays repair.
  - Cost: one extra probe round per candidate stream, and repairer soft state.
- **OD-T2. Repairer scope widens to per-(stream, member) loss** (strengthens G14.2;
  TJ §18 and F2).
  - Options:
    - (a) unreachable keepers only, as today;
    - (b) unreachable, `Missing` (quarantined or departed), retired or re-keyed.
  - **Recommend (b).** The endgame §4.10 already promises it.
- **OD-T3. Keep D10** (the repairer may fence a quiet live writer).
  - Options:
    - (a) keep it, with O-R3 stated as RTDB's obligation;
    - (b) a journal liveness lease, which **rejects** G13 ("no writer-replacement timeout")
      and moves writer choice into the journal;
    - (c) writers probe quiet lanes, so a quiet live writer self-repairs first. That adds
      `n` probes per open stream per `lane_timeout/4`, and only helps writers that open
      epochs without committing.
  - **Recommend (a).** No journal mechanism can tell a quiet live writer from a dead one
    without a lease. The writer's own commits are that signal, and RTDB already sends them
    (`Lease`).
- **OD-T4. Delete the "run one repairer" rule.** Safe by T5 once F1 is fixed.
  **Recommend yes.**
- **OD-T5. A narrower repairer capability** (seal plus links only, no records or trims).
  - Options:
    - (a) none (A-writers trusts the repairer);
    - (b) a new keeper ACL class.
  - **Recommend (a).** No guarantee forces it. Revisit if A-writers is ever weakened.
- **OD-T6. Liveness assurance level.**
  - Options:
    - (a) TLC fairness only (GL §3 proof layering);
    - (b) Lean bounded-response proofs L1–L7 under partial synchrony, with TLC as the
      composition cross-check.
  - **Recommend (b).** The owner's method wants Lean. The bounded-response form stays
    first-order (no LTL), so it fits the existing `Timeline` style.

Not owner decisions; these are bug fixes against already-stated guarantees:
- F1, the re-seal loop. It violates A7 and G14.3 as written.
- Stop on `Unavailable` from `seal` instead of re-sealing.
