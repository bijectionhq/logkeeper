# Boundary 2: takeover and liveness, who may seal (consumer-first draft)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d` (read-only checkout at
`/Users/sachaichbiah/code/lk-kernel-design`). RTDB: `origin/main` read with `git show`.
Inputs: `verification/kernel/00-guarantees.md` (**GL**), `verification/target-journal.md`
(**TJ**), `verification/writer-driven-endgame.md` (**WE**), `verification/formal-inventory.md`
(**FI**), `dev/doc/rtdb-multi-writer-driven.md` on RTDB `origin/main` (**RTDB §n**).
Lens: consumer-first. Every rule below starts from what RTDB Multi does when it seals or is
fenced. I traced that through `rust/crates/db/src/multi.rs` on RTDB `origin/main`.

---

## 0. What RTDB does, and what follows from it

### 0.1 RTDB's actual sealing behaviour

| Fact | Where |
| --- | --- |
| A writer is replaced only by RTDB's lease rule. Logkeeper has no writer-replacement timeout. | RTDB §4.2 "Logkeeper has no writer-replacement timeout"; §2.2 A7; TJ §11.1 |
| Takeover: the candidate observes that the lease lapsed or was released, reads through `head()`, picks `epoch = max(state.epoch, last_allocated, competing_seal) + 1`, seals, applies through `end`, then appends `Lease { until }`. | RTDB §4.2 "Takeover"; `promote` and `writer_attempt` in `db/src/multi.rs:523-690` |
| `writer_attempt` is seeded from `self.state().epoch`, the epoch of RTDB's **own records**, not from the journal's newest promise. | `db/src/multi.rs:535`, `:676-690` |
| Any `Fenced { current }` calls `note_competing_seal(current)`, which sets `competing_seal = Lease { epoch: current, until: lease_end() }`. The node then does not retake until that synthetic lease lapses (`observed_deadline`). | `db/src/multi.rs:694-712`, `:681-684` |
| A leaseholder renews by **appending** `Lease { until }` once `upper + lease/2 ≥ until`, so it appends at least every `lease/2`, busy or idle. | `db/src/multi.rs:460-462`, `renew` at `:715-730` |
| Lease lengths: hosted 3 s (`server/src/multi/activation.rs:60`), server 5 s (`server/src/multi.rs:64`). The repairer's `idle_after` defaults to 60 s (TJ §5.6 step 3; `repair/daemon.rs:48-66`). | as cited |
| The handoff fence claims `fence.epoch + 1`, the immediate successor of a certified fence, and abandons the handoff if `verified_writer_epoch` differs. | `db/src/multi.rs:590-625` |
| RTDB says it expects a repairer fence to be rare and benign: "the writer's next append gets `Fenced`, it withdraws, and the lease rule decides the next writer. It is usually the same node at a higher epoch." | RTDB §4.2 "Failures", §4.10 "Moves" |

### 0.2 Consequences

1. **RTDB never relies on the repairer being able to fence a live writer.**
   - A leaseholder appends every 1.5 s (hosted) or 2.5 s (server).
   - Every keeper mutation resets the keeper's `touched` clock (`keeper/state.rs:1623-1631`).
   - So a leaseholder's stream never looks idle for 60 s.
   - D10 ("the repairer may fence a quiet live writer", TJ §17) therefore only ever bites a
     writer whose lease has already lapsed, or a parked stream with no writer.
   - The capability D10 keeps buys RTDB nothing. Today it is unrestricted (section 0.3), and
     that only costs RTDB.
2. **RTDB cannot tell a maintenance seal from a competing writer.**
   - A repairer seal at `e_r` surfaces in RTDB as `Fenced { current: e_r }`. This happens at
     the next append, or at the first takeover seal after a move: `state.epoch + 1 ≤ e_r`
     because RTDB seeds the epoch from its own records.
   - RTDB then waits a full synthetic lease, 3 to 5 s, before retaking, as if a competitor
     held the stream.
   - Every repair of a parked database therefore adds one spurious `Fenced` round trip and
     one lease of takeover latency the next time the database activates.
   - This is under-specified on both sides. TJ §5.6 says the fenced writer "re-seals at
     `current + 1`", but RTDB's code waits a lease first.
3. **"Who should write" belongs entirely to RTDB, and "who may write" to the journal.**
   Section 2.1 puts the line exactly there, with one narrow journal-owned exception: the
   maintenance tenure. The journal must offer RTDB nothing between these two. In particular
   it offers no lease, no liveness timeout, and no writer choice (G13).

### 0.3 Defects found in the current repairer (`src/stream/repair.rs`)

| # | Defect | Evidence | Guarantee hit |
| --- | --- | --- | --- |
| R1 | **Check-then-seal race.** Idleness is a `Check` read (`idleness`, `gone`). The seal is issued later, by `repair_stream`. A writer can commit between the two, and is then fenced although it was active. | `repair.rs` `repair_copies` → `repair_stream` | G14.3 ("only a writer quiet for at least `idle_after`") |
| R2 | **Retry loop fences again.** `repair_stream` retries up to `ATTEMPTS = 3` times at `current + 1` after `Fenced`, from `seal` or from `reconfigure_lost`, and never re-tests idleness. A writer that re-sealed after the first fence is fenced a second time in the same move. | `repair.rs` `repair_stream`, `const ATTEMPTS` | G14.3 "at most one fence per move" |
| R3 | **Seals before knowing a spare exists.** `repair_stream` seals, then `reconfigure_lost` discovers `Degraded` or `Lost` (`writer/reconfigure.rs:278-330`). The repairer's own promise resets `touched`, so the stream looks idle again after `idle_after`, and the pass repeats. A parked stream with no spare therefore gains one `Seal` link and one epoch every `idle_after`, indefinitely. Links are never removed (G6), so the chain grows without bound: about 1,440 links a day at 60 s. | `repair.rs`, `writer/reconfigure.rs`, TJ §5.6 steps 3-5 | G6 (bounded authority), G14.4 |
| R4 | **The trigger set is only "unreachable for `lane_timeout`".** The daemon repairs only keepers it cannot reach (`repair/daemon.rs:145-163`). The live writer's `due` also moves members that answer `NotFound`, retired members and re-keyed members (`writer/reconfigure.rs:478-503`, TJ §5.2), and per TJ §18 the repairer misses quarantined copies. A parked stream on a retired or re-keyed keeper is never moved. | as cited | G14 premise ("lost, wiped, retired, re-keyed or quarantined") |
| R5 | **The repairer is a full `Writer`.** It can append records, trim and delete under its epoch. Only A-writers ("follows the protocol") stops a repairer bug from writing consumer data. | `Repairer { writer: Writer }`; TJ §5.6 step 4 "using the same `Writer`" | G9 (only writers mutate), RTDB W1 |
| R6 | **`repair_stream` is public and seals with no idle test** ("It does not test idleness"). It is used by the simulation. | `repair.rs` doc comment on `repair_stream`; `keeper/simulation/reconfigure.rs:26` | G14.3 |

No liveness property is proved anywhere. FI "Not covered" lists "A Verus proof of
`Writer::reconfigure` and the repairer's control flow", and the TLA model has no fairness
(`grep WF_ verification/119-stream-journal/StreamJournal.tla` finds nothing).

---

## 1. Guarantees this boundary delivers, and its assumptions

### 1.1 Delivered

| G | Part delivered here | Consumer need |
| --- | --- | --- |
| **G2** | Sealing: who may seal, the promise rule, `Fenced` definite, restart at the same epoch fenced. The tenure refinement (section 2) must leave G2.1–G2.5 unchanged. | R-G2, W1, A7, takeover steps 3-5 |
| **G9** | A new clause: only **writer** tenures append records, trim or end. A maintenance tenure moves members only. | RTDB W1 ("Only an epoch sealed by this process's `Writer` appends or trims") |
| **G13.2** | `seal` is obstruction-free. | RTDB §4.2 `competing_seal` handles duels |
| **G13.5** | Proposer machines terminate (seal and reconfigure). | R-G7 "never wedge" |
| **G14.1–14.4** | Live-writer restoration, idle-stream restoration, at most one fence per move, `Degraded` with no spare. | R-G1 for parked databases (TJ §11.1, RTDB §4.10), A7 |
| G5 (one field) | `View` reports the tenure of the newest promise. | Section 0.2 item 2 |

This boundary consumes, without delivering, G1 (one history), G3 (conditional append), G4
(the domain rule and full-history-before-effect, used by spare choice), and G5 (the
`Acknowledged` head after writer loss).

### 1.2 Assumptions (GL §1, plus one refinement)

- **Safety laws (S-\*)** use A-crash, A-store and A-writers only.
  - The quiet law (S4) is stated in **keeper-local** monotonic time, so it needs no clock
    assumption.
- **Liveness and timing laws (L-\*)** add **A-sync**. I propose to make A-sync explicit about
  rate as well as delay:
  - **A-sync(Δ, ρ):** after an unknown time GST, message delay plus processing is at most
    Δ, and every keeper's monotonic clock advances at a rate within `[1-ρ, 1+ρ]` of real
    time.
  - Rate drift is weaker than A-clock: it involves no offset and no agreement. G14 already
    relies on it implicitly through `idle_ms`. See OD-T5.
- **Parameters, never in a safety theorem** (GL §4 item 23): `QUIET` (today `idle_after`),
  `lane_timeout`, probe period `P`, `RPC_TIMEOUT`.

---

## 2. The minimal kernel

### 2.1 Ownership: who should write, and who may seal

| Question | Owner | Mechanism |
| --- | --- | --- |
| Who **may** append, trim or end now | Journal | The newest **writer** tenure (G2, G9). Keepers enforce it. |
| Who **should** be the writer | RTDB | `Lease`, `WriterRelease` and `DeploymentRetirement` records in the stream; clock agreement through G12 `stamp`. |
| When to replace a writer | RTDB only | Lease lapse or release. The journal has no writer timeout (G13). |
| When to replace a **member** | Journal | The live writer after `lane_timeout` (G14.1), otherwise maintenance after `QUIET` (G14.2). |
| Whether maintenance may seal right now | **Keeper**, not the repairer's judgment | The quiet rule, enforced in the promise (S4). |
| What a fenced RTDB node does | RTDB | `Fenced { tenure: Writer }`: competing-seal wait. `Fenced { tenure: Maintenance }`: no wait; the node follows its lease rule (OD-T6). |

So the journal has exactly **two sealers**, distinguished by tenure:

- **Writer seal.** Any authenticated writer identity may make one. It is unconditional, and
  the journal never refuses it for activity. Refusing a writer seal because the stream is
  active would be a writer-replacement policy, and it would stop RTDB from fencing a zombie
  whose lease lapsed but which still appends. That is what fencing is for.
- **Maintenance seal.** Only the repairer identity may make one. It is **conditional on keeper
  quiet**, and the tenure it opens may only move members.

"RTDB lease records in-stream" are not a third sealer. They are writer seals whose
**decision** RTDB makes. The journal sees only `seal(e)`.

### 2.2 State (per keeper, per stream; the slice this boundary owns)

```text
Tenure   = Writer | Maintenance
Promise  = { epoch: Epoch, proposal: u128, tenure: Tenure }    -- durable (WAL), as today plus 1 bit
active_at: Instant                                             -- volatile; replaces `touched`
QUIET    : Duration                                            -- journal parameter (OD-T2)
```

- `active_at` is the keeper-local time of the last WAL-admitted request made **under a writer
  tenure** (the writer's `Seal`, `Sync`, `Append`, `Trim`, publication and links).
  - Maintenance requests, `Create`, `Join` and `Discard` do not update it.
  - A restart sets it to `now`, which counts as activity. That is conservative, as today
    (`keeper/state.rs:571-573`).
- Change from today: `touched` is updated by every request except `Create`, `Join` and
  `Discard`, including the repairer's own seal (`keeper/state.rs:1623-1631`).
  - Excluding maintenance is what lets the repairer retry its own tenure.
  - It also stops its own seal from counting as writer activity.

### 2.3 Primitives (exact signatures)

**Keeper wire (sans-IO rules in `keeper/rules.rs`):**

```rust
// wire.rs: one new field on the existing request
Request::Seal { stream, epoch, proposal, tenure: Tenure, chain_head, certified }

// New refusal. Nothing is fenced and nothing changed.
Refusal::Active { writer_idle_ms: u64 }

// StreamView (Check reply): `idle_ms` becomes `writer_idle_ms`, `promised` carries tenure
StreamView { .., promised: Option<(Epoch, Identity, u128, Tenure)>, writer_idle_ms: u64 }

// keeper/rules.rs (pure, Verus):
fn may_promise(current: Option<Promise>, epoch: u64, proposal: u128, same_identity: bool,
               tenure: Tenure, writer_idle_ms: u64, quiet_ms: u64) -> PromiseDecision
    // Grant   iff (current = None ∨ current.epoch < epoch
    //              ∨ (current.epoch = epoch ∧ same_identity ∧ current.proposal = proposal
    //                 ∧ current.tenure = tenure))
    //          ∧ (tenure = Writer ∨ writer_idle_ms ≥ quiet_ms ∨ same-proposal re-promise)
    // Active  iff the epoch part holds, tenure = Maintenance, and the quiet part fails
    // Fenced  otherwise (as today)
fn writer_activity(promise_tenure: Option<Tenure>, request: &Request) -> bool
fn admits_under(tenure: Tenure, entry: EntryKind) -> bool
    // Maintenance admits only Seal and Reconfigure links at its own epoch;
    // adopted entries of lower epochs in a Sync are unaffected.
```

**Client contract (`contract/`):** `seal(stream, epoch) -> Lsn` is unchanged and always a
writer seal. Two outputs gain the tenure (OD-T1):

```rust
JournalError::Fenced { current: Epoch, tenure: Tenure }
View { head, floor, epoch, proposal, tenure }   // GL G5 View plus one field
```

**Maintenance handle (replaces "repairer holds a `Writer`"):**

```rust
// src/stream/writer/maintain.rs, over Writer internals, with no append/trim/end API
impl Maintainer {
    async fn execute(&self, stream: StreamId, plan: Move) -> Result<Moved>; // seal(Maintenance), then reconfigure(slot, spare)
}
```

**Pure decision functions (the verified kernel of this boundary):**

```rust
// src/stream/placement.rs — shared by the live writer and the repairer (merges writer `due`
// and repairer `affected`/`gone`)
enum MemberStatus { Healthy, Silent { for_ms: u64 }, Refused, NotFound, Quarantined, Departed }
fn due(ensemble: &[Member], status: &[MemberStatus], roster: &Roster, lane_timeout_ms: u64)
    -> Option<(usize /*slot*/, Cause)>
fn spare(roster: &Roster, stream: StreamId, ensemble: &[KeeperId], slot: usize,
         excluded: &[KeeperId]) -> Option<KeeperId>          // existing; G4 domain rule from boundary G4

// src/stream/repair/decision.rs — the repairer, with no I/O
struct Probe { keeper: KeeperId, member: bool, view: Option<ProbeView> }   // None = no answer
struct ProbeView { promised: Option<(Epoch, Tenure)>, writer_idle_ms: u64, status: MemberStatus }
struct Observation { stream: StreamId, governing: Vec<Member> /*verified chain*/,
                     roster: Roster /*verified*/, probes: Vec<Probe> }
enum Decision {
    Leave(Why),                                   // Healthy | Active | Unknown (no quiet majority)
    Degraded, Lost,                               // reported, no seal
    Move { slot: usize, spare: KeeperId, seal_at: Epoch },
    Discard { keepers: Vec<KeeperId> },           // orphan learners and departed copies (TJ §5.7)
}
fn decide(obs: &Observation, quiet_ms: u64, lane_timeout_ms: u64) -> Decision
```

`decide` order (also the order of laws R1–R7):
1. Run `due` over the probe statuses. If nothing is due, the result is `Leave(Healthy)` or
   `Discard`.
2. If fewer than a majority of `governing` minus the due member answered, the result is
   `Lost`.
3. If `spare(...)` is `None`, the result is `Degraded`. **No seal is issued** (fixes R3).
4. If any answering copy, whether member or learner, reports `writer_idle_ms < quiet_ms`,
   the result is `Leave(Active)`.
5. If a majority of `governing` answered quiet, the result is
   `Move { slot, spare, seal_at: max(observed promised epochs) + 1 }`. Otherwise it is
   `Leave(Unknown)`.

Step 4 is only a pre-filter. **Safety of "never fence an active writer" moves into the
keeper** (S4), which closes R1. Step 4 still matters for one case the keeper cannot see: a
learner being synced by a live writer that is moving a member itself. Its `active_at` is
fresh, so the repairer stands back during the live writer's copy.

### 2.4 What is deleted, merged, moved out

| Item | Verdict | Why |
| --- | --- | --- |
| `repair::repair_stream` (public, no idle test), `ATTEMPTS` retry loop, `promised()` re-probe | **Delete** | One pass makes one decision per stream. A refusal (`Active` or `Fenced`) ends the stream's pass, and the next probe re-decides (fixes R2, R6). |
| `Repairer.writer: Writer` | **Replace** with `Maintainer` | G9: the repairer cannot append (fixes R5). |
| `Repairer::idleness`, `gone`, `affected` | **Fold** into `decide` and `due` | One pure function, verified. |
| Writer `due` (`writer/reconfigure.rs:478-503`) | **Merge** into `placement::due` | One trigger set for both sealers (fixes R4). |
| `Request::Damaged`/`Restore`, `restore_damaged`, `Repairer::restore` | **Delete** (GL §4 #15) | Quarantine plus G14. `decide` must then see `Quarantined` (status from scrub). |
| `StreamView.idle_ms` | **Rename** to `writer_idle_ms`, with new semantics (writer tenures only) | Section 2.2 |
| D10 "may fence a quiet live writer" | **Restate** (OD-T3) | Keeper-enforced quiet plus confinement |
| `repair/daemon.rs` `lane_timeout_secs`, `idle_after_secs` | `idle_after_secs` **moves** to the journal parameter `QUIET` (OD-T2). `lane_timeout` stays a client parameter. | The consumer composition law (C1) must be checkable by RTDB. |
| RTDB: `note_competing_seal` on any `Fenced`; `writer_attempt` seeded from `state().epoch` | **RTDB change** (OD-T6): skip the competing wait for `Tenure::Maintenance`, and seed from `View.epoch` | Section 0.2 item 2. The RTDB repo owns this. |
| `Kernel.lean` `Authority.sealed/retired`, `StreamReplacement.lean` | **Retire** (already GL §4 #25, #26) | Not about the shipped seal. |
| Nothing moves *into* the journal from RTDB | — | The lease stays an RTDB record. |

---

## 3. Core laws (ready to become Lean theorems) and the Lean model

### 3.1 Lean model

New files under `verification/lean/Logkeeper/`:

| File | Contents | Builds on |
| --- | --- | --- |
| `Kernel/Tenure.lean` | `Tenure`, `Promise`, `PromiseAllowed`, `WriterActivity`, `Admits`, keeper step extended with `activeAt : Nat` (abstract local time). Laws S1–S6. | Restates `StreamJournal.SealAllowed` (`StreamJournal.lean:46`) and `MayAppend`/`MayTrim`. Generic `n` via `JournalRefinement.Majority` and `majorities_overlap` (`JournalRefinement.lean:11,55`). |
| `Kernel/Placement.lean` | `due`, `spare` specs; laws R1, R2 | Domain rule predicate from boundary G4 |
| `Live/Timed.lean` | Timed traces: `(time, keeper, event)` lists, `GST`, `Δ`, `ρ`, `AdmissibleAfterGST`, local clock `clockₖ : Time → Nat` with rate bound | `StreamRpc.Exchange` (`StreamRpc.lean:20`) gives the per-request decided point |
| `Live/Machine.lean` | Abstract proposer round machine (`advance : M → Event → M × Effects`) with measure `remaining : M → Nat` (seal: `3 + 2·L`, where `L` is the number of links named after `chain_head`; TJ §5.5 "Each pass consumes a link, so the loop is bounded"). Law L6. | `StreamProposer.Schedule` (`StreamProposer.lean:24`) |
| `Live/Repair.lean` | `decide`, laws R1–R7 | `Kernel/Placement` |
| `Live/Progress.lean` | L1–L5, L7 | `Live/Timed`, `Live/Machine`, `Kernel/Tenure` |
| `Live/LeaseComposition.lean` | C1–C3, parameterized over a consumer that appends at gaps ≤ `r` | `Live/Progress` |

Keep: `StreamReconfiguration.lean` (C1, C2, `two_copies_after_change` and
`admission_transfers_prefix` feed G14 "full history before effect"), `StreamRpc.lean`,
`StreamIO.lean`, `StreamProposer.lean` (ticket schedule; extended, not replaced),
`JournalRefinement.Majority` (generalized to `n`, per GL §4 #25).
Restate: `StreamJournal.SealAllowed`, which becomes `Tenure.PromiseAllowed`. The existing
`link_may_seal` equivalence moves to it (section 4.3).
Retire: `Kernel.lean` and `StreamReplacement.lean` (GL §4).

### 3.2 Safety laws (no timing; A-crash, A-store, A-writers)

Notation:
- `k.promise` is keeper `k`'s promise.
- `k.activeAt` is `k`'s local time of its last writer activity.
- `clockₖ` is `k`'s local clock.
- `C(s)` is the committed sequence.
- `tenure(e)` is the tenure of the `Seal` link that opens epoch `e` in the chain.

- **S1 `promise_monotone`.** Every keeper step satisfies `k'.promise.epoch ≥ k.promise.epoch`.
  If the epochs are equal, then the proposal and the tenure are equal too.
  ⇒ A tenure never changes inside an epoch.
- **S2 `fencing_unchanged`.** GL G2.1–G2.5 hold for the step with tenures. This is a
  refinement: erasing `tenure` maps each tenured step to a step of today's
  `StreamJournal.Step`, or to a stutter when the keeper refuses with `Active`.
  ⇒ All existing G1/G2 theorems transfer.
- **S3 `maintenance_confined`.** For every entry `x ∈ C(s)`: if `tenure(epoch x) = Maintenance`,
  then `x` is a `Seal` or `Reconfigure` link.
  Corollary: every committed record, trim floor and `End` was proposed under a writer
  tenure (the new G9 clause).
- **S4 `maintenance_needs_quiet`.** Suppose keeper `k` grants a maintenance promise at local
  time `t`. Then `t − k.activeAt ≥ QUIET`, unless the grant re-promises the same proposal
  at the same epoch.
  - **S4′ (majority form)** follows from `majorities_overlap`. Suppose a maintenance seal
    at `e` has a promise majority `Mp` of the governing ensemble. Then every writer-tenure
    entry committed below `e` (commit majority `Mc`) was accepted at some `k ∈ Mp ∩ Mc`
    at local time ≤ `t_promise(k) − QUIET`.
  - In words: no writer mutation committed in the last `QUIET` before the maintenance
    seal, measured on one keeper's own clock.
- **S5 `active_refusal_definite`.** `Active` leaves the keeper's durable state unchanged.
  This is the analogue of `StreamRecovery.definitive_refusal_keeps_durable_state`
  (`StreamRecovery.lean:329`).
- **S6 `maintenance_does_not_touch`.** A maintenance-tenure step leaves `activeAt`
  unchanged. Writer-tenure WAL steps set it to `now`, and a restart sets it to `now`.

### 3.3 Decision laws (pure; `Live/Repair.lean`, mirrored in Verus)

- **R1 `move_has_cause`.** `decide o = Move slot _ _` implies `due o = some (slot, _)`.
- **R2 `spare_valid`.** `Move _ sp _` implies all of the following:
  - `sp ∉ governing`;
  - `sp` is enrolled and not quarantined;
  - the new ensemble satisfies the G4 domain rule;
  - `sp = spare(...)`, which is deterministic, so retries choose the same spare.
- **R3 `no_useless_seal`.** If `spare = none`, or fewer than a majority answered, then
  `decide ∈ {Degraded, Lost}`. These carry no `seal_at`.
- **R4 `quiet_evidence`.** `Move` implies both:
  - no answering probe, member or learner, has `writer_idle_ms < QUIET`;
  - a majority of `governing` answered.
  A non-answer is never evidence (today's `gone`).
- **R5 `seal_above_observed`.** `Move _ _ e` implies `e > max observed promise epoch`.
- **R6 `determinism`.** `decide` is a function. After a completed move, any observation of
  the new chain gives `decide = Leave Healthy`, or `Discard` of the departed copy.
- **R7 `same_trigger`.** The repairer and the live writer call the same `due`, so a member
  the writer would move is a member the repairer would move.

### 3.4 Liveness and timing laws (A-sync(Δ, ρ); `Live/Progress.lean`)

All of these are bounded-response statements of the form `∀ t ≥ GST, … → ∃ t' ≤ t + B, …`
over admissible timed traces. Lean does not need temporal logic for them: each reduces to
the machine measure (L6) times the per-round bound `Δ`.

- **L1 `seal_obstruction_free` (G13.2).** Assume:
  - a seal of tenure `τ` at `e` starts at `t ≥ GST`;
  - a majority of every ensemble the seal names is responsive;
  - no other proposal is granted a promise `≥ e` during `[t, t + B_seal]`;
  - if `τ = Maintenance`, the quiet condition holds at that majority.

  Then it completes by `t + B_seal`, where `B_seal = (3 + 2L)·Δ`.
- **L2 `holder_progress` (G13.1).** The holder of the newest writer tenure, with a
  responsive majority, completes `append`, `trim` and `head(Linearizable)` within a constant
  number of rounds. Maintenance seals cannot interrupt it while it stays active (L4).
- **L3 `restore_live` (G14.1).** Assume a live writer, member `x` silent from `t₁`, and a
  responsive valid spare. Then the move commits by
  `t₁ + lane_timeout + B_copy(bytes) + B_link`, with no new epoch: the writer's epoch is
  unchanged across it (already a safety fact, TJ §5.4).
- **L4 `active_writer_never_fenced` (G14.3 corollary).** Assume a writer tenure's mutations
  reach every responsive member at real-time gaps ≤ `r`, and `r·(1+ρ) + Δ < QUIET`. Then no
  maintenance promise majority forms during that tenure.
  - Proof: S4′, plus the rate bound turning the local `QUIET` into real time ≥ `QUIET/(1+ρ)`.
- **L5 `restore_idle` (G14.2).** Assume:
  - no writer activity since `t₀ ≥ GST`;
  - member `x` is due from `t₁`;
  - a valid spare and a majority are responsive;
  - the repairer probes every `P`.

  Then the move commits by `max(t₀ + QUIET·(1+ρ), t₁ + lane_timeout) + P + B_seal + B_copy + B_link`.
- **L6 `machine_terminates` (G13.5).** Every `advance` on a reply or an expiry strictly
  decreases `remaining`, or reaches `Complete`. With `RPC_TIMEOUT` expiries, the machine
  completes within `remaining(m₀)` rounds. This holds even before GST, because expiries
  are local timers.
- **L7 `one_fence_per_move` (G14.3).**
  - (a) Within one maintenance tenure, the repairer issues no second maintenance seal for
    the same move. Its retries re-promise the same proposal at the same epoch, which S4
    allows.
  - (b) After a maintenance seal fences a writer tenure `w₁`, any later maintenance seal
    needs every newer writer tenure `w₂` to be quiet for `QUIET` at a promise majority (S4).
  - (c) So if `w₂` is live and `lane_timeout + B_copy + B_link < QUIET`, then `w₂` completes
    the move itself (L3) and no second fence happens. Without the condition, a second
    fence can only hit a writer that stayed quiet for `QUIET` while its own move stalled.
    That writer is "quiet" in G14.3's sense, so the guarantee still holds as written.
- **L8 `bounded_authority_growth`.**
  - Assume no writer contention. Then each move adds at most one maintenance `Seal` link
    and one `Reconfigure` link.
  - A `Degraded` or `Lost` stream gains **zero** links from maintenance. This follows from
    R3 and is the fix for R3 in section 0.3.

### 3.5 Composition with RTDB (stated in Logkeeper, instantiated by RTDB)

- **C1 `leaseholder_never_fenced_by_maintenance`.** This is L4 with `r = lease/2`.
  - Hosted (3 s lease): `1.5 s·(1+ρ) + Δ < 60 s`. Server (5 s): `2.5 s·(1+ρ) + Δ < 60 s`.
  - So every fence an RTDB leaseholder ever sees comes from another RTDB candidate. R-G2's
    analysis then needs no journal-originated fence at all.
  - RTDB should check `lease/2 < QUIET` at start, reading `QUIET` from the verified journal
    stream (OD-T2).
- **C2 `maintenance_tenure_holds_no_rtdb_state`.** By S3, nothing committed in a maintenance
  epoch is an RTDB record. So when RTDB sees `Fenced { tenure: Maintenance }`, or a
  `View.tenure = Maintenance`, it may treat the stream as having no writer and apply its
  lease rule with no competing-seal wait. This is safe because the lease rule, not the
  epoch, decides RTDB's writer, and no RTDB lease exists at that epoch.
- **C3 `handoff_window`.** A writer seal sets `activeAt`. By S4, no maintenance seal can
  succeed within `QUIET` (local) of a writer seal at a majority. So a certified handoff
  claim made within `QUIET` of the fence never finds a maintenance epoch between the
  fence and `fence.epoch + 1` (`db/src/multi.rs:590-625`).

---

## 4. Rust shape, Verus, and links

### 4.1 Verified kernel versus shell

| Function | File | Kind |
| --- | --- | --- |
| `may_promise`, `writer_activity`, `admits_under` | `src/stream/keeper/rules.rs` (beside `may_seal`, `may_append`) | Pure, Verus `stream_keeper` |
| `due`, `spare` | `src/stream/placement.rs` | Pure, Verus `stream_repair` (`spare` shared with boundary G4) |
| `decide` | `src/stream/repair/decision.rs` (new) | Pure, Verus `stream_repair` |
| Seal machine with tenure, `remaining` measure | `src/stream/proposer/recovery.rs`, `proposer/reconfigure.rs` | Sans-IO `advance`, Verus `stream_proposer` (measure law) |
| `Maintainer::execute` | `src/stream/writer/maintain.rs` (new) | Shell over `driver` |
| `Repairer::pass` | `src/stream/repair.rs` | Shell: `List` → `Check` probes → build `Observation` → `decide` → `Maintainer::execute` or `Discard` → report. No loop and no retries; it is stateless across passes, as today. |

The shell keeps only I/O, concurrency bounds and reporting. Every branch that decides
whether to seal, at what epoch, or which member and spare to use is inside `decide`.
Target: `repair.rs` shrinks from 689 lines to about 250, with no `ATTEMPTS`,
`repair_stream`, `restore*` or `promised`.

### 4.2 Verus laws

**`stream_keeper` (extend `verification/verus/stream_keeper/laws.rs`):**

| Law | Statement |
| --- | --- |
| `promise_is_monotone` | S1 on `may_promise` outputs |
| `maintenance_needs_quiet` | `Grant ∧ tenure = Maintenance ∧ ¬re-promise ⇒ writer_idle_ms ≥ quiet_ms` |
| `writer_seal_ignores_activity` | `tenure = Writer` gives the same decision as today's `may_seal` (a refinement of the shipped rule) |
| `maintenance_admits_only_moves` | `admits_under(Maintenance, k) ⇒ k ∈ {SealLink, ReconfigureLink}` |
| `maintenance_does_not_touch` | `writer_activity(Some(Maintenance), _) = false` |

Controls in `area.json`:
- drop the quiet conjunct;
- admit `Append` under `Maintenance`;
- count maintenance as activity;
- allow a tenure change at an equal epoch.

**`stream_repair` (new area `verification/verus/stream_repair/{laws.rs,proof.rs,area.json}`):**
R1–R7 as `ensures` on `decide` and `due`.

Controls:
- `seal-before-spare`: move the `spare` check after the seal decision;
- `seal-at-max`: `seal_at = max` with no `+1`;
- `silent-is-idle`: count a non-answer as quiet;
- `ignore-learner`: skip learner probes;
- `domain-blind-spare`;
- `no-quarantine`: `due` ignores `Quarantined`.

**`stream_proposer` (extend):** `advance_decreases`, the statement that `remaining(advance(m, ev)) < remaining(m) ∨ complete`.
Its control is a sync-chunk path that does not consume a link.

### 4.3 Verus-to-Lean equivalences (`verification/link/specs.json`, `Equivalences.lean`)

| Link | Rust spec | Lean definition |
| --- | --- | --- |
| `link_may_promise` | `keeper/rules.rs::may_promise` | `Kernel.Tenure.PromiseAllowed` (replaces `link_may_seal` against `StreamJournal.SealAllowed`) |
| `link_admits_under` | `admits_under` | `Kernel.Tenure.Admits` |
| `link_writer_activity` | `writer_activity` | `Kernel.Tenure.WriterActivity` |
| `link_due` | `placement::due` | `Kernel.Placement.due` |
| `link_decide` | `repair/decision.rs::decide` | `Live.Repair.decide` |
| `link_remaining` | the proposer measure | `Live.Machine.remaining` |

Representation: `Observation.probes` maps to a `List` (the README says "`Seq` is a list").
`Tenure`, `MemberStatus` and `Decision` are enums that need projections in
`verification/link/mappings.py` and `Bridge.lean`. Today the stream specs use none beyond
`Ordering`, so this is new translator work (see step S6). Each link needs a control in
`controls.json` on both sides.

---

## 5. Evidence besides proofs

**Seeded simulation** (`src/stream/keeper/simulation/repair.rs`, which already races the
repairer against a writer that "keeps appending and taking the stream back whenever it is
fenced"). Add these assertions:
1. A writer appending at gaps `r < QUIET` is **never** `Fenced` by maintenance over N seeds
   (C1/L4).
2. A parked stream gets at most one maintenance `Seal` and one `Reconfigure` per move (L8).
3. With no valid spare, the chain length is unchanged across 10 passes (R3/L8).
4. A writer that re-seals after a maintenance fence is not fenced again in the same move
   (L7).
5. A quarantined copy on a reachable keeper, and a retired member, are moved on a parked
   stream (R4/R7).
6. A maintenance tenure's `Append` or `Trim` gets `Refused` (S3).

**Trace replay** (`verification/lean/run_stream_traces.py`, `check_stream_trace.lean`):
- Extend the replayed keeper effects with `tenure`, the `Active` refusal, and simulation
  timestamps for `activeAt`.
- The Lean checker then checks S1, S3, S4 and S6 on every replayed step (FI R1 already
  replays every keeper effect).

**TLC** (`verification/119-stream-journal`): add scenario `maintenance`.
- It has discrete time ticks, a repairer process with weak fairness, a writer process with
  and without fairness, and one lost member.
- Properties:
  - `MaintenanceConfined` and `NoActiveFence` (invariants);
  - `<>Restored` under `WF(repairer) ∧ WF(keepers)` when the writer is quiet;
  - `[]~DoubleFence`.
- Negative controls must fail:
  - `no-quiet`: the keeper grants maintenance regardless of activity, so `NoActiveFence`
    is violated;
  - `seal-before-spare`: link growth makes the `ChainBound` invariant fail;
  - `maintenance-append`: violates `MaintenanceConfined`;
  - `retry-reseal`: today's `ATTEMPTS` loop, violates `[]~DoubleFence`;
  - `no-fairness`: `<>Restored` fails, which shows that the liveness depends on the
    fairness premise.

**Mutation controls on shipped code** (the Verus `area.json` controls in section 4.2, plus
runtime controls in `stream_keeper/runtime-controls.py` for the WAL encoding of `tenure`).

**RTDB-side** (handed to the RTDB owner): a DST case in `flight-sql/src/dst.rs`. A maintenance
move on a parked database, then activation, must take no competing-seal wait and need one
seal round trip (C2).

---

## 6. Implementation steps (ordered, file ownership, acceptance gate)

Each step has one owner. Files are listed exhaustively, so parallel agents do not collide.

| # | Step | Files owned | Acceptance gate |
| --- | --- | --- | --- |
| S0 | Spec text | `verification/target-journal.md` §5.2, §5.6, §7, §10.1, §10.3, §17 D10, §18; `verification/kernel/00-guarantees.md` G9, G13, G14 and A-sync wording | Owner approves OD-T1 to OD-T5. No remaining text says "may fence a quiet live writer" without the keeper rule. |
| S1 | Lean safety | `verification/lean/Logkeeper/Kernel/Tenure.lean`, `Kernel/Placement.lean`, `Logkeeper.lean` (imports) | `lake build` is green; S1–S6 and R1, R2 have no `sorry`; the axiom audit allows only `propext`, `Classical.choice` and `Quot.sound`; the refinement S2 to `StreamJournal.Step` is proved. |
| S2 | Keeper rule and wire (hard cutover, no compatibility) | `src/stream/keeper/rules.rs`, `keeper/state.rs` (`touched` → `active_at`), `src/stream/wire.rs`, `src/stream/codec.rs`, keeper WAL promise encoding (`src/stream/keeper/wal*.rs`) | `verification/verus/run.py` `stream_keeper` passes with the new laws, and every new control fails as expected; keeper unit tests pass; `check_journal_wire.py` is updated and passes. |
| S3 | Pure decision | `src/stream/placement.rs` (`due` moves here from `writer/reconfigure.rs`), `src/stream/repair/decision.rs` (new) | The new Verus area `stream_repair` passes R1–R7 with six controls, and `min_verified_functions` is set. |
| S4 | Shell | `src/stream/repair.rs` (rewrite of `pass`; delete `repair_stream`, `ATTEMPTS`, `restore*`, `promised`), `src/stream/repair/daemon.rs` (reads `QUIET` from the verified journal stream), `src/stream/writer/maintain.rs` (new), `src/stream/writer/reconfigure.rs` (calls `placement::due`), `src/stream/writer/mod.rs` (export) | Simulation assertions 1–6 of section 5 pass over at least 256 seeds; `repair/tests.rs` and `writer/tests/reconfigure.rs` are updated and green. |
| S5 | Contract | `contract/src/lib.rs` (`Fenced { current, tenure }`, `View.tenure`), `contract` conformance | `journal_contract::conformance` passes. Coordinate `View` with the G5 boundary owner. |
| S6 | Links | `verification/link/specs.json`, `mappings.py`, `Bridge.lean`, `Equivalences.lean`, `controls.json`, `inventory.md` | `verification/link/run.py` is green for all six links, each with one control per side. |
| S7 | Lean liveness | `verification/lean/Logkeeper/Live/{Timed,Machine,Repair,Progress,LeaseComposition}.lean` | L1–L8 and C1–C3 build with no `sorry`; the `remaining` measure is linked (S6). |
| S8 | TLC | `verification/119-stream-journal/StreamJournal.tla`, `EXPECTED.md`, `run.py` | The `maintenance` scenario passes, and its five controls fail with the expected property. |
| S9 | Trace replay | `verification/lean/run_stream_traces.py`, `check_stream_trace.lean` | All seeds replay, and the new mutation controls (S3, S4, S6) fail. |
| S10 | FI | `verification/formal-inventory.md` | New rows for G9-tenure, G13 and G14, with evidence. Fix the "five areas" count (GL §6). |
| S11 | RTDB handoff (RTDB repo, not this wave) | RTDB `db/src/multi.rs` `note_competing_seal`, `writer_attempt`; startup check `lease/2 < QUIET` | RTDB owner accepts OD-T6, and the DST case in section 5 passes. |

Dependencies: S0 comes first. S1 runs in parallel with S2 and S3. S4 needs S2 and S3. S5
needs S2. S6 needs S1, S2 and S3. S7 needs S1. S8 and S9 run after S4. S10 comes last.

---

## 7. Owner decisions

**OD-T1. Tenure: Writer or Maintenance (changes the `Seal` request, the keeper promise, `Fenced` and `View`).**

Options:
- (a) Status quo: D10, the repairer holds a full `Writer`, and RTDB waits a lease after any
  repair fence.
- (b) Keeper-enforced quiet only, with no tenure exposed.
- (c) Tenure plus quiet plus confinement, exposed in `Fenced` and `View`.

**Recommend (c).** It closes R1, R2 and R5, gives RTDB C2 (no spurious lease wait), and
costs one bit in the promise, the `Seal` link (see OD-T7) and two replies. Option (b) fixes
safety but leaves RTDB unable to tell the two sealers apart.

**OD-T2. Where `QUIET` lives (today `idle_after_secs` in repairer config).**

Options:
- (a) Repairer config.
- (b) Keeper config.
- (c) A certified parameter in the journal stream, enforced by keepers and readable by RTDB
  through the anchor.

**Recommend (c).** S4 needs keepers to know it, and C1 needs RTDB to check it. One certified
value cannot disagree between keepers.

**OD-T3. Restate D10 and A7's fence half.**

New text:
- "Maintenance may seal only when a majority of the governing ensemble has seen no writer
  activity for `QUIET`. Keepers enforce this.
- A maintenance tenure may only move members.
- A writer active at gaps `r` with `r·(1+ρ) + Δ < QUIET` is never fenced."

**Recommend.** This strengthens G14.3 from a repairer intention to a keeper-enforced law,
and removes WE's claim that preventing the fence "would need a liveness lease". No lease is
involved: the rule is a keeper-local precondition.

**OD-T4. One trigger set for both sealers.**

The repairer moves members that are lost, answer `NotFound`, are retired, re-keyed or
quarantined, exactly as the live writer's `due` does.

**Recommend.** G14's premise already lists all five. Today parked streams are restored only
for unreachability (R4).

**OD-T5. A-sync gains a clock-rate bound ρ (G13 and G14 only).**

**Recommend.** L4, L5 and C1 cannot be stated without it, and it is weaker than A-clock.
The alternative is to state G14 in keeper-local time only, which RTDB cannot use for C1.

**OD-T6. RTDB changes (RTDB owner).**

1. Skip `note_competing_seal` when `Fenced.tenure = Maintenance`.
2. Seed `writer_attempt` from `View.epoch` instead of `state().epoch`. This saves one
   `Fenced` round trip after any foreign seal.
3. Check `lease/2 < QUIET` at start.

**Recommend all three.** None changes RTDB's lease rule. Each only removes a wait that the
rule did not require.

**OD-T7. Seal link body (GL §4 #18, "Identity and proposal in the `Seal` link body: optional delete").**

**Recommend:**
- keep **one tenure bit** in the `Seal` link, because third-party verifiers and S3 need to
  know which epochs are maintenance epochs;
- identity and proposal may still go, per GL.

**OD-T8. `one_fence_per_move` condition.**

Option (a), accepted with L7(c) as stated:
- L7 is unconditional for "fence only quiet writers".
- "No second fence of a live writer" holds when `lane_timeout + B_copy + B_link < QUIET`.
  `B_copy` grows with retained bytes, so this can fail for very large streams.
- Mitigation: R4's learner probe keeps the repairer away while a live writer's copy is in
  progress.

Option (b): make `QUIET` scale with retained bytes.

**Recommend (a).** The learner probe covers the practical case, and the residual case only
fences a writer that has been quiet at every promise-majority member for `QUIET`.
