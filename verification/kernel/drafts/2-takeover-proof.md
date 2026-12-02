# Boundary 2: takeover and liveness, "who may seal" (proof-first draft)

Draft of 2026-12-02. Snapshot `521ad12d` (origin/main). Lens: proof-first. Every claim
about the repository cites a file read for this draft. Inputs:
`verification/kernel/00-guarantees.md` (cited as GL), `verification/target-journal.md` (TJ),
`verification/formal-inventory.md` (FI), `src/stream/repair.rs`, `src/stream/keeper/{rules,state,mod}.rs`,
`src/stream/writer/{mod,reconfigure,decision}.rs`, `src/stream/proposer/{mod,append}.rs`,
`src/stream/placement.rs`, `src/stream/wire.rs`, `contract/src/lib.rs`,
`verification/lean/Logkeeper/{StreamJournal,StreamProposer,StreamReconfiguration,StreamRecovery,Kernel}.lean`,
`verification/verus/{stream_keeper,stream_proposer}/*`, `verification/link/{README.md,Equivalences.lean,specs.json}`,
and RTDB `origin/main:dev/doc/rtdb-multi-writer-driven.md` (RD) plus
`origin/main:rust/crates/db/src/multi.rs` (RM).

---

## 0. The finding in one page

Today three kinds of caller seal a stream, and a fourth seals the journal stream:

| Sealer | Where | How it decides | What it can fence |
| --- | --- | --- | --- |
| RTDB writer candidate (takeover, activation fence, staged restore) | RD §4.2; RM:681-711 (`writer_attempt`, `seal_attempt`, `note_competing_seal`) | RTDB lease lapsed, `WriterRelease`, or `competing_seal` lapsed | anything below its epoch |
| Repairer | `src/stream/repair.rs:315-345` and `repair_stream` at `:630-674` | majority of the governing ensemble reports `idle_ms ≥ idle_after` and no answering keeper reports less (`gone`, `:598-604`) | anything below `max(promised)+1` |
| Operator `enroll` / `retire` | `writer/reconfigure.rs:362-370` (`journal_link`) | none: "seals it at the promised epoch plus one" | the journal stream's current holder, including a repairer mid-move |
| Live writer | `writer/reconfigure.rs:419-470` (`watch`, `due`) | does not seal: moves under its own epoch | nothing (TJ §5.4) |

Safety of all four rests on epochs (G2), which is proved (FI rows J2, C5, C6). Three
defects sit in the decision of *when* to seal, and none is visible to a proof today because
the decision is unmodeled (FI "Not covered": "A Verus proof of `Writer::reconfigure` and the
repairer's control flow"):

1. **Time-of-check to time-of-use.** The repairer probes idleness (`repair.rs:324`, `:338`)
   and then seals with no re-check (`repair_stream`, `:637-643`). A writer that commits
   between probe and promise is fenced. GL G14.3 says the repairer fences "only a writer
   that has been quiet for at least `idle_after`", and its corollary says "a writer that
   commits at least every `idle_after` is never fenced by repair". The shipped code does not
   deliver either statement; it delivers them only for writers that stay quiet across the
   probe-to-promise window.
2. **The repairer duels.** On `Fenced { current }` it "seals above it"
   (`repair.rs:645-649`), and on `Unavailable` it seals at a fresh epoch above every promise
   seen again (`:651-657`), up to `ATTEMPTS = 3` fresh epochs per stream per pass
   (`:43-44`). A `Fenced` reply to the repairer means another proposer just sealed, which is
   by definition an active proposer, for example an RTDB takeover (RD §4.2 step 4). The
   repairer then fences it. This contradicts A7 "at most one fence per move" (TJ §5.4 last
   line, RD §2.2 row A7) and makes G13.2 ("seal is obstruction-free") useless in
   practice, because the journal's own daemon is the obstruction. TJ §5.6 says "Two are
   safe but can fence each other's passes", which concedes the duel.
3. **The operator seals unconditionally** (`journal_link`, `reconfigure.rs:365-368`), so an
   `enroll` fences a repairer that is moving the journal stream.

D10 (TJ §17, line 1849) says "Preventing it would need a liveness lease, which the design
excludes." That is true of *preventing every fence of a quiet writer*. It is not true of
the narrower, stronger claim GL G14.3 makes. That claim needs no lease. It needs the
keeper, not the repairer, to check quietness, atomically with the promise. This draft
moves the check there.

**The kernel change is one guard on `promise`.** A custodial seal carries
`quiet ≥ d`. A keeper grants a *new* promise under that guard only if its own local
monotonic timer says no mutation has been applied to the stream for `d`. Because every
commit reaches a majority and every seal needs a majority, quorum intersection turns a
keeper-local check into a stream-wide law. The guard can only refuse, so every guarded
step is an unguarded step, and G1–G9 stay clock-free (law K0).

---

## 1. Guarantees this boundary delivers, and assumptions

| G | Part delivered here | Status after this design |
| --- | --- | --- |
| G2 | 2.3, 2.4: who may hold an epoch; a same-epoch restart is fenced; `Fenced` is definite, now also for custodial seals | Safety, already proved (J2); restated generically in `n` |
| G9 | Only authenticated writers seal; a repairer identity may only seal custodially (OD-T3) | Keeper rule, Verus-verified |
| G13 | 13.1 holder progress; 13.2 seal obstruction-freedom, *and the journal's own daemons never obstruct*; 13.5 proposer termination | New Lean liveness theorems under partial synchrony; Verus `decreases` |
| G14 | 14.1 live writer restores without fence; 14.2 idle stream restored (including quarantined copies); 14.3 at most one fence per move, only of a quiet writer; 14.4 `Degraded` | 14.3 becomes a **safety** law enforced by keepers; 14.1, 14.2 liveness theorems |

Assumptions (GL §1 names, plus two refinements this boundary needs):

| Assumption | Used by |
| --- | --- |
| A-crash, A-store, A-writers | every law |
| A-loss(f) | liveness: a responsive majority exists |
| A-sync, stated as partial synchrony: after an unknown `GST`, every message between correct processes is delivered and processed within `Δ` | G13, G14.1, G14.2 |
| **A-mono** (new, weaker than A-clock): each keeper has a monotonic local clock; a restart may reset it to "just now" but never into the past relative to the stream's last mutation | K1, K2 (safety of the custodial guard) |
| **A-rate(ρ)** (new, weaker than A-clock): after `GST`, each keeper's monotonic clock advances at a rate in `[1-ρ, 1+ρ]` of real time | only K3 (the real-time "active writer is never fenced" corollary) and liveness bounds |

A-mono is what `tokio::time::Instant` already provides to `StreamState.touched`
(`keeper/state.rs:573`, `:829`, `:862-864`, `:1630`). A-rate is the property every
lane timeout in the code already assumes. Neither is A-clock: no keeper compares its
clock with any other process, and no clock value enters any statement about history. G12
remains the only user of A-clock.

---

## 2. The minimal kernel for this boundary

### 2.1 Ownership: who decides "who should be writing"

The journal never decides who should write. It decides only whether a promise is
*admissible*, and it records the outcome durably. The decision belongs to:

| Stream class | Owner of "who writes" | Seal mode | Ground |
| --- | --- | --- | --- |
| RTDB application, control, root, activation streams | **RTDB** lease policy: `Lease`, `WriterRelease`, `DeploymentRetirement`, `competing_seal` | `Takeover` | RD §4.2 "Only RTDB's lease policy below replaces a writer"; TJ §11.1 |
| Any stream with no live writer, to restore redundancy | **Logkeeper repairer**, custody only: it never writes records | `Custody { quiet }` | GL G14.2; TJ §5.6 |
| Journal stream, roster records (GL §4 row 19: `Enroll`/`Retire` become journal-stream records) | **Logkeeper operator tool** | `Claim { quiet }` (OD-T2) | `writer/reconfigure.rs:337-370` |
| Live writer's own moves | the holder, under its epoch | no seal | TJ §5.1, §5.4 |

Moved out of the journal spec: the four "Writer takeover" bullets of TJ §11.1 are RTDB
policy and already live in RD §4.2. TJ keeps one sentence: "the journal has no
writer-replacement timeout; a consumer that replaces writers does so with `Takeover`
seals under its own policy." The `competing_seal` rule, the lease drift and the clock
sample stay RTDB's (the clock sample becomes G12 `stamp`, OD-1).

### 2.2 State (per keeper, per stream)

Exactly one field is added to what the keeper already has, and one is re-scoped:

```
promised : Option (epoch, identity, proposal, mode)   -- mode is new: Takeover | Custody | Claim
touched  : Instant                                    -- exists (state.rs:573); volatile; reset to now on boot
```

`touched` is **not** durable and needs no WAL change: a restart sets it to `now`
(`state.rs:829`), which can only make the keeper refuse more custodial promises. That is
the safe direction for K1, and it is what A-mono permits.

`touched` is reset by every applied mutation (today: every applied WAL entry except
`Create`, `Join` to an existing copy and `Discard`, `state.rs:1624-1631`), *including a
granted promise*. Law K2 depends on the promise itself resetting it.

### 2.3 Primitives (exact signatures)

Keeper request (replaces `Request::Seal`, `wire.rs:113-119`):

```rust
Seal {
    stream: StreamId,
    epoch: Epoch,
    proposal: u128,
    chain_head: LinkIndex,
    certified: Option<Certified>,
    mode: SealMode,
}

pub enum SealMode {
    /// A consumer's writer. Admissible whenever the epoch is (G2). No guard.
    Takeover,
    /// The repairer. Admissible only if this keeper applied no mutation to the stream
    /// for `quiet_ms` of its own monotonic time. The epoch may commit links only.
    Custody { quiet_ms: u64 },
    /// The operator on the journal stream. Same guard as Custody; may commit records.
    Claim { quiet_ms: u64 },
}
```

New refusal (definite, nothing changes on the keeper):

```rust
Refusal::Active { quiet_ms: u64 }   // this keeper's quiet time is below the guard
```

Keeper decision, pure (extends `rules::may_seal`, `keeper/rules.rs:28-33`):

```rust
/// G2 admissibility, unchanged.
fn may_seal(has_promise: bool, current: u64, epoch: u64, same_identity: bool) -> bool;

/// The custodial guard. `identical` is the existing exact-retry test (rules.rs:402-404).
/// An identical retry is never refused by the guard: it fences nothing new.
fn guard_admits(identical: bool, guard_ms: Option<u64>, quiet_ms: u64) -> bool {
    identical || guard_ms.map_or(true, |d| quiet_ms >= d)
}

/// A custodial epoch commits links only: no record, no trim, no End.
fn custody_admits(mode: SealMode, entries_are_links: bool, is_trim_or_end: bool) -> bool;
```

Client side (Logkeeper `Writer`, not the `journal-contract` trait, whose
`seal(stream, epoch)` at `contract/src/lib.rs:206` stays and means `Takeover`):

```rust
impl Writer {
    pub async fn seal_custodial(&self, stream: StreamId, epoch: Epoch, quiet: Duration) -> Result<Lsn>;
    pub async fn seal_claim(&self, stream: StreamId, epoch: Epoch, quiet: Duration) -> Result<Lsn>;
}
```

Contract error (OD-T4): `JournalError::Fenced { current: Epoch, custodial: bool }`
(today `contract/src/lib.rs:167` has only `current`). `custodial` tells RTDB that the
fencing epoch writes no records and holds the stream only for a move.

Pure repairer decision (new `src/stream/custody/decide.rs`; everything the repairer does
today in `repair_copies`, `gone`, `promised` and `repair_stream` becomes one function):

```rust
pub struct MemberObs {
    pub keeper: KeeperId,
    pub state: Reach,              // Answered { quiet_ms, promised: Option<(u64, bool /*mine*/)> } | NotFound | Silent
}
pub struct Observation {
    pub governing: Vec<KeeperId>,  // verified chain tip ensemble, n = 2f+1
    pub members: Vec<MemberObs>,   // one per governing member, plus extra holders listed
    pub roster_spare: Option<KeeperId>,   // placement::spare result, domain rule applied
    pub attempt: Option<Attempt>,  // the repairer's in-flight seal, if any: (epoch, proposal)
    pub last: Option<SealOutcome>, // Ok(head) | Fenced { current, custodial } | Active | Unavailable
}
pub enum Action {
    Skip(Skip),                    // Active | Healthy | Discarded
    Seal { epoch: u64, quiet_ms: u64 },
    RetrySame,                     // resend the identical (epoch, proposal) promise
    Reconfigure { slot: usize, spare: KeeperId },
    Report(Final),                 // Degraded | Lost | Failed(EpochSpace)
}
pub fn decide(obs: &Observation, idle_after_ms: u64) -> Action;
```

Live-writer decision, pure (extracted from `Writer::due`, `reconfigure.rs:474-500`, which
today reads `Instant::now()` and two locks inline):

```rust
pub struct LaneFact { pub keeper: KeeperId, pub behind: bool, pub not_found: bool,
                      pub silent_ms: Option<u64>, pub retired: bool, pub key_rotated: bool }
pub fn due(lanes: &[LaneFact], lane_timeout_ms: u64) -> Option<Due>;
```

### 2.4 Deleted, merged, moved out

| Item | Where | Verdict | Why |
| --- | --- | --- | --- |
| Fresh-epoch retry loop `ATTEMPTS = 3`, "seal above" on `Fenced` and on `Unavailable` | `repair.rs:43-44`, `:637-673` | **Delete** | Defect 2. Replaced by `RetrySame` on `Unavailable`, and `Skip(Active)` on `Fenced`/`Active`. One fresh epoch per attempt. |
| Separate `promised()` probe | `repair.rs:613-626` | **Fold** into `Observation` | The same `Check` already returns `promised` and `idle_ms`. |
| `gone()` | `repair.rs:598-604` | **Fold** into `decide`, Verus-verified | It becomes a pre-filter only; the guard is the law. |
| Probe-then-seal as the safety argument for D10/A7 | TJ §5.6 last paragraph | **Restate** | The keeper guard is the argument; the probe only avoids wasted promises. |
| Keeper `SealPolicy` and writer `SealPolicy` | `keeper/mod.rs:70-118`, `writer/mod.rs:65-67`, `:213` | **Delete** (GL §4 row 12) | Replaced by `SealMode` plus the identity-role rule of OD-T3. |
| `restore_damaged`, `Request::Damaged`, `Request::Restore` | `repair.rs:451-548` | **Delete** (GL §4 row 15) | Quarantine + G14.2. |
| Unconditional seal in `journal_link` | `reconfigure.rs:362-370` | **Replace** with `Claim` | Defect 3. |
| `StreamView.idle_ms` as a safety input | `wire.rs:271`, TJ §5.6 step 3 | **Keep as advisory** | Reported for operators and for the repairer's pre-filter; no law reads it. |
| TJ §11.1 "Writer takeover" bullets | TJ lines 1363-1367 | **Move to RTDB** (already RD §4.2) | Consumer policy. |
| D10 text | TJ §17 | **Restate** (OD-T1) | "The repairer fences only a writer that is quiet on a majority, checked by the keepers." |
| `Kernel.lean` `Authority.sealed`, `generation` | `Kernel.lean:11-27`, `:135-139` | **Delete** (GL §4 row 25) | A pre-writer-driven takeover model; nothing in this boundary refines it. |

Nothing in RTDB moves into Logkeeper. Logkeeper gains no lease, no timeout that replaces
a writer, and no notion of a consumer's node.

---

## 3. Core laws, ready to become Lean theorems

Notation. `n = 2f+1`. A *run* is a sequence of global states `σ : Nat → Sys`, each step
one keeper transition or one message event. Keeper `k` at step `t` has local time
`clk k t` (A-mono: non-decreasing in `t` between restarts; a restart sets
`touched k s := clk k t`). `quiet k s t := clk k t - touched k s t`.
`Commit(s, e, x, A, t)`: entry `x` of epoch `e` was acknowledged at step `t` on majority
`A`. `Grant(s, e', mode, Q, t)`: a seal at `e'` with `mode` completed with promise
majority `Q`.

### 3.1 Safety (no timing beyond A-mono)

**K0 (guard refines).** Every guarded keeper step is an unguarded keeper step:
`StepG w k k' → Step w k k'`. Hence every theorem over `Reachable` in
`StreamJournal.lean` (G1, G2, G3, G6) holds unchanged for guarded keepers, and no clock
appears in any G1–G9 statement.

**K1 (custodial fences only quiet writers).** If `Grant(s, e', Custody d ∨ Claim d, Q, t')`
fences epoch `e < e'`, then for every `Commit(s, e, x, A, t)` there is a keeper
`k ∈ A ∩ Q` that accepted `x` at local time `a` with `clk k t'_k - a ≥ d`, where `t'_k`
is the step at which `k` granted the promise. In words: the fenced writer had nothing
accepted within `d` on some member of every quorum it used.

**K2 (custodial seals are separated).** If two guarded seals with fresh epochs
`e₁ < e₂` are granted on majorities `Q₁`, `Q₂`, then some `k ∈ Q₁ ∩ Q₂` granted both, and
`clk k t₂ - clk k t₁ ≥ d₂`. In particular two repairers cannot alternate fences faster
than `d` of keeper time, and a repairer cannot fence its own move.

**K3 (an active writer is never custodially fenced; uses A-rate and Δ).** After `GST`, if
the holder of epoch `e` has an acknowledged commit at least every `g` real time units and
`(g + Δ)(1 + ρ) < d`, then no `Custody d` or `Claim d` seal is granted while it holds `e`.
This is GL G14.3's corollary, made exact.

**K4 (custodial epochs write no records).** Under a `Custody` promise no record, trim or
`End` commits. Formally: in `C(s)`, every entry between the `Seal` link of a custodial
epoch and the next `Seal` link is a link. Hence a consumer's applied state is unchanged by
a custodial tenure, and `seal(e_next)` after it returns the same record head.

**K5 (Fenced stays definite).** `Refusal::Active` is definite: the refused promise changes
no durable field. The proposer reports `Active` only when a majority answered `Active` or
`Fenced`, with no grant pending (mirrors `reports_fenced`, `writer/decision.rs:162-167`).

**K6 (identical retry is never guarded).** `guard_admits true g q = true`. A repairer that
lost replies may resend the identical promise and is never refused by its own earlier
grant.

### 3.2 Repairer decision laws (pure function `decide`)

**R1 (evidence).** `decide` returns `Seal` only if at least `f+1` governing members
answered with `quiet_ms ≥ idle_after` and no member that answered reports less. A `Silent`
member is never evidence (TJ §5.6 step 3).

**R2 (epoch).** `Seal.epoch = max(observed promises) + 1`; on overflow `Report(Failed)`.

**R3 (no duel).** If `last ∈ {Fenced, Active}` then `decide` returns `Skip(Active)` and
never `Seal`. If `last = Unavailable` it returns `RetrySame`. So one attempt issues at most
one fresh epoch.

**R4 (one move per seal).** After `last = Ok`, `decide` returns `Reconfigure` for exactly
the one lost slot, or `Report(Degraded)` if `roster_spare = None`. It never returns a
second `Seal` while the attempt's epoch is still promised by a majority.

**R5 (loss classification).** A member is *lost for this stream* iff it answered
`NotFound` (wiped, quarantined, TJ §15.2 line 1722), is retired, or is declared lost. With
`≥ f+1` members lost the result is `Report(Lost)`. This closes GL §6 "Quarantine" drift:
a quarantined copy on a reachable keeper counts as lost.

**R6 (no-op when healthy).** If the verified tip excludes every lost member,
`decide` returns `Skip(Discarded)` (today `repair.rs:329`).

**R7 (guard parameter).** `Seal.quiet_ms = idle_after_ms` (the probe and the guard use the
same `d`; a smaller guard would let the keeper grant what the probe forbids).

Live-writer decision laws (`due`):

**W1.** `due` names a lane only if it is `not_found`, `retired`, `key_rotated`, or
`behind ∧ silent_ms ≥ lane_timeout_ms` (today `reconfigure.rs:484-492`).
**W2.** `due` never returns a change that needs a seal (no `Due` variant carries an epoch):
G14.1's "with no fence and no new epoch" is then structural.

### 3.3 Liveness under partial synchrony

Model: after `GST`, every message among correct processes arrives within `Δ`, every
correct keeper processes within `Δ`, and A-rate(ρ) holds. Liveness is stated as bounded
response from a time `t₀ ≥ GST`, not as LTL, so Lean proves it with ordinary induction
over a ranking measure.

**L1 (proposer termination, G13.5).** Every proposer `Operation::advance`
(`proposer/mod.rs:70-75`) reaches `Complete` after at most `B(op, n, L)` non-stuttering
events, where `L` is the number of links the seal must adopt. Measure:
`μ = (links left to adopt, slots without reply or expiry, phase)`, lexicographic. Grounded
in TJ §5.5 "Each pass consumes a link, so the loop is bounded" and in
`StreamProposer.schedule_receive` (stale replies stutter).

**L2 (seal obstruction-freedom, G13.2).** If from `t₀` no other proposer sends a promise
at an epoch `≥ e` for `T_seal = (2 + L)·2Δ`, and a majority of every named ensemble is
correct, a `Takeover` seal at `e` completes `Ok` by `t₀ + T_seal`.

**L3 (holder progress, G13.1).** The holder's `append`, `trim`, `head(Linearizable)`
complete within `2Δ` (+ one barrier round trip during a move, TJ §5.3 step 4) while no
higher promise is granted.

**L4 (journal daemons never obstruct).** From K3 and R3: if the consumer's writer commits
or confirms (OD-T5) at least every `g` with `(g + Δ)(1+ρ) < idle_after`, no Logkeeper
process ever fences it. So L2 and L3 hold for RTDB with no assumption about the repairer
or the operator. This is the theorem RD §4.2 relies on when it says "Logkeeper has no
writer-replacement timeout".

**L5 (live writer restores, G14.1).** If a governing member stops answering at `t₀` and a
domain-rule spare exists and answers, the holder's ensemble excludes it by
`t₀ + lane_timeout(1+ρ) + tick + copy(H) + 2Δ`, with no new epoch (W2 + TJ §5.4).

**L6 (idle stream restored, G14.2).** If from `t₀` no `Takeover` seal and no commit occurs,
one repairer runs a pass every `P`, a majority is correct and a spare exists, the
ensemble excludes the lost member by
`t₀ + idle_after(1+ρ)/(1-ρ) + P + T_seal + copy(H) + 2Δ`.
With `r` repairers the bound gains `+ r·idle_after(1+ρ)` (K2: each failed partial grant
delays the next by one guard).

**L7 (at most one fence per move, G14.3).** Between a member's loss and the commit of the
`Reconfigure` link that removes it, the number of epochs granted under `Custody` on that
stream is at most `1 + ⌊(elapsed keeper time)/idle_after⌋`, and each fences only a quiet
writer (K1). With a live writer, it is zero (K3).

---

## 4. Lean model structure

Namespaces follow GL §3: `Kernel` ← `Attest` ← `Time`. This boundary adds `Custody`
(safety of the guard, needs A-mono) and `Liveness` (needs A-sync, A-rate), both importing
`Kernel` only.

| File | Verdict | Content |
| --- | --- | --- |
| `StreamJournal.lean` | **Restate** | `KeeperId := Fin 3` (`:10`) becomes `Fin n` with `Majority` generic (GL OD-2). `SealAllowed` (`:46-47`) stays. Add `SealMode`, `GuardAdmits`, `StepG`. Prove K0 `guarded_step_refines` and K6. |
| `StreamReconfiguration.lean` | **Keep** | `committed_entries_agree_across_reconfiguration`, `two_copies_after_change`, `admission_transfers_prefix` are the safety base for a custodial move. Generalize `majority_of_three` (`:373`). |
| `StreamRecovery.lean` | **Keep** | `local_promise_grows`, `recover_after_seal` feed L2. |
| `StreamProposer.lean` | **Keep and extend** | `Schedule`, `schedule_receive`, `cancelled_reply_stutters` are the per-slot driver; add the measure `μ` and L1. Generalize `Fin 3` slots (`:76-80`). |
| `StreamAsync.lean`, `StreamIO.lean`, `StreamRpc.lean` | **Keep** | `StreamIO.lean:124` `.promise e => k.live ∧ SealAllowed k e caller` gains the guard conjunct. |
| `Kernel.lean` | **Retire** (GL §4 row 25) | `Authority.sealed`/`generation` is not the shipped takeover. |
| `StreamReplacement.lean` | **Retire** (FI "Not covered") | Models the deleted `Replace`. |
| **new** `Custody/Clock.lean` | new | `LocalClock` (A-mono), restart rule, `quiet`. |
| **new** `Custody/Guard.lean` | new | K1, K2, K4, K5 over a `Timeline` of `StepG` with per-keeper clocks. Proof: quorum intersection (`two_majorities_share`) plus `touched` reset on grant and accept. |
| **new** `Custody/Repairer.lean` | new | `Observation`, `Action`, `decide` as a Lean function; R1–R7 as theorems over `decide`. This is the link target for the Rust `decide`. |
| **new** `Custody/Due.lean` | new | `due` and W1–W2. |
| **new** `Liveness/PartialSync.lean` | new | `Run`, `GST`, `Δ`, A-rate as hypotheses on runs; `Responsive Q t₀`. |
| **new** `Liveness/Progress.lean` | new | L1–L3 by measure induction. |
| **new** `Liveness/Restore.lean` | new | K3, L4–L7. |

Proof shape for K1 (the central safety theorem), so that its difficulty is clear:
1. `Commit(e, x, A)` means every `k ∈ A` applied `accept(x)` at some `a_k`, and that sets
   `touched k := a_k`.
2. `Grant(e', Custody d, Q)` means every `k ∈ Q` checked `quiet ≥ d` and then applied the
   promise.
3. Take `k ∈ A ∩ Q` (`two_majorities_share`). If `k` accepted `x` after its promise, then
   `k.promised = e' > e` at that time and `MayAppend k e` is false (`StreamJournal.lean:52`),
   which is a contradiction. So `a_k` precedes the promise, `touched k ≥ a_k`, and
   `clk k t' - a_k ≥ clk k t' - touched k ≥ d`.
4. A restart between `a_k` and `t'` sets `touched := clk k restart ≥ a_k`, so step 3 holds.

K2 is the same argument with the first grant in place of the accept. K3 composes K1 with
A-rate and Δ. None of K0–K2, K4–K6 uses real time.

Proof shape for L6: a measure over `(phase, links to adopt, spares left)` where
phase ∈ {waiting for guard, sealing, joining, barrier, linking}. Each phase is bounded
after `GST` by a constant times `Δ`, except "waiting for guard", bounded by
`idle_after(1+ρ)/(1-ρ)` from A-rate, and "joining", bounded by `copy(H)`, a parameter.

TLC cross-check: add scenario `custody` to `verification/119-stream-journal` with a
bounded per-keeper clock and a repairer process. Safety invariants K1, K2, K4. With weak
fairness on delivery after `GST`, the liveness property L6. FI then lists the first
liveness check.

---

## 5. Rust shape: verified kernel, thin shell, Verus, link

### 5.1 What becomes the verified kernel

| Function | File | Today | Verus area |
| --- | --- | --- | --- |
| `may_seal` | `keeper/rules.rs:28-33` | verified, linked (`link_may_seal`, `Equivalences.lean:60-64`) | `stream_keeper` (keep) |
| `guard_admits`, `custody_admits` | `keeper/rules.rs` (new) | none | `stream_keeper` |
| `rules::decide` `Seal` arm | `keeper/rules.rs:392-420` | partly verified (predicates only) | `stream_keeper`: verify the arm's result as a function of `(promised, mode, quiet_ms, identical, stale)` |
| `reports_active` | `writer/decision.rs` (new, beside `reports_fenced` `:162-167`) | none | `stream_writer` |
| `custody::decide` | `src/stream/custody/decide.rs` (new) | logic in `repair.rs:315-345`, `:598-604`, `:630-674` | **new area `stream_custody`** |
| `custody::due` | `src/stream/custody/due.rs` (new) | `Writer::due`, `reconfigure.rs:474-500` | `stream_custody` |
| `placement::spare` | `placement.rs:60-110` | none | `stream_custody` (domain rule, OD-3) |
| `Operation::advance` termination | `proposer/*.rs` | none | `stream_proposer`: a `decreases` measure per machine |

### 5.2 The thin shell

`repair.rs` keeps only I/O: list (`affected`, `list_page`), observe (`Check` on each
member, `verified_authority`), call `decide`, perform the `Action`, loop. Target: no `if`
in the shell that chooses between seal, retry, skip or report. A test asserts the shell's
action sequence equals `decide` applied to the recorded observations (trace replay, §6).
`Writer::watch` (`reconfigure.rs:425-470`) keeps the tick and the lock, and calls `due`
on a `Vec<LaneFact>` snapshot.

Keeper: `state::decide` passes `quiet_ms = state.idle_ms()` (`state.rs:862`) into the
pure rule. `apply` already resets `touched` on a promise (`state.rs:1624-1631`); a unit test
pins it, because K2 depends on it.

### 5.3 Verus laws (new or changed)

`stream_keeper/laws.rs`:
- `guard_never_refuses_an_identical_retry(g, q)`: `guard_admits(true, g, q)`.
- `guard_admits_only_quiet(identical, d, q)`: `!identical && guard_admits(false, Some(d), q) ==> q >= d`.
- `takeover_is_unguarded(q)`: `guard_admits(false, None, q)`.
- `custodial_epoch_commits_links_only(...)`: `custody_admits(Custody{..}, false, _) == false` and
  `custody_admits(Custody{..}, _, true) == false`.
- `seal_arm_is_may_seal_and_guard`: the `Seal` arm grants iff
  `may_seal(..) && guard_admits(..) && !stale && seal_allowed_by_role(..)`.

`stream_custody/laws.rs` (new): R1–R7 and W1–W2 as `ensures` on `decide` and `due`, plus
`spare_keeps_domain_rule` (OD-3). `decide` is written over `Vec`/`Seq` so it is generic in
`n`; quantifiers range over `members`.

`stream_proposer/laws.rs`: `reports_active` mirrors `reports_fenced`; one `decreases` per
`advance`.

### 5.4 Verus-to-Lean link

`verification/link/specs.json` gains:

| Rust spec | Lean definition | Equivalence theorem |
| --- | --- | --- |
| `guard_admits` | `Custody.Guard.GuardAdmits` | `link_guard_admits` |
| `custody_admits` | `Custody.Guard.CustodyAdmits` | `link_custody_admits` |
| `reports_active` | `Custody.Guard.ReportsActive` | `link_reports_active` |
| `custody::decide` | `Custody.Repairer.decide` | `link_decide` (function equality on the projected `Observation`) |
| `custody::due` | `Custody.Due.due` | `link_due` |
| `may_seal` | `StreamJournal.SealAllowed` | `link_may_seal` (exists, `Equivalences.lean:60`; re-proved for `Fin n`) |

`decide` and `due` take structs and enums. The link README says field and variant
projections go in `mappings.py` and `Bridge.lean` and that "the stream specs use none
beyond `Ordering`". These are the first structured specs: add projections for `Reach`,
`Action`, `SealOutcome`. If the translator cannot emit `decide` (the README says
"Unsupported syntax inside a selected spec fails generation"), split it into one scalar
spec per arm (`decide_seals`, `decide_retries`, `decide_reports`), each linked. That
choice belongs to step 4 below and does not change any law.

Mutation controls (`link/controls.json` and `verus/*/runtime-controls.py`) per law: see
§6.2.

---

## 6. Evidence besides proofs

### 6.1 Simulation and trace replay

- Extend the seeded simulator (`keeper/simulation/*`, FI "Trace replay") with a repairer
  process and an RTDB-like writer that commits at a chosen period `g`, under message loss,
  partitions and keeper restarts.
- Record, per keeper effect, `(stream, mode, quiet_ms at decision, touched before/after)`.
  `lean/run_stream_traces.py` replays them against `StepG` and checks K1, K2, K4 on each
  trace.
- Record the repairer's `(Observation, Action)` pairs; replay them through Lean
  `Custody.Repairer.decide` and require equality (this is the shell test of §5.2 on the
  Lean side).
- Scenario sweep: `g ∈ {idle_after/4, idle_after/2, 2·idle_after}`. Expect zero custodial
  fences for the first two (K3) and at most one per move for the third (L7).
- Race scenario that reproduces defect 1 on today's code: the writer commits once between
  the repairer's `Check` and its `Seal`. Today: fenced. After: `Active`, no fence. This is a
  regression test.
- Duel scenario that reproduces defect 2: an RTDB-style `Takeover` seal lands while the
  repairer is sealing. Today: the repairer re-seals above it. After: `Skip(Active)`.

### 6.2 Negative controls (each must fail the named law)

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | Keeper ignores the guard (`guard_admits` returns `true`) | K1 (Lean replay), Verus `guard_admits_only_quiet`, sim race scenario |
| N2 | Promise does not reset `touched` | K2 (replay), sim two-repairer scenario |
| N3 | Restart restores `touched` to a past value instead of `now` | K1 (replay with restart between accept and promise) |
| N4 | Guard applies to identical retries | K6 / Verus `guard_never_refuses_an_identical_retry`; sim lost-reply scenario wedges |
| N5 | Custodial epoch accepts a record | K4, Verus `custodial_epoch_commits_links_only` |
| N6 | `decide` re-seals on `Fenced` (today's `repair.rs:645-649`) | R3, sim duel scenario |
| N7 | `decide` seals a fresh epoch on `Unavailable` | R3 |
| N8 | Majority test `idle > n/2` weakened to `idle ≥ n/2` (`repair.rs:603`) | R1 |
| N9 | `Silent` member counted as idle | R1 |
| N10 | `NotFound` not counted as lost | R5, sim quarantine scenario |
| N11 | `Seal.quiet_ms` smaller than `idle_after` | R7 |
| N12 | `due` replaces a lane at `silent < lane_timeout` | W1 |
| N13 | `reports_active` with one refusal and a pending grant | K5 |
| N14 | Proposer `advance` that re-issues a stale slot forever | L1 `decreases` |
| N15 | Lean: drop A-rate hypothesis in K3 | K3 proof must not close (documented as an `example` that a counter-run exists) |

---

## 7. Implementation steps (ordered; file ownership; gate)

Each step owns the files listed and nothing else. Every gate includes "no workspace
`cargo fmt`; format changed files only".

| Step | Owner files | Work | Acceptance gate |
| --- | --- | --- | --- |
| T1 Lean guard | `verification/lean/Logkeeper/StreamJournal.lean`, `StreamIO.lean`, new `Custody/Clock.lean`, `Custody/Guard.lean` | `SealMode`, `GuardAdmits`, `StepG`; K0, K1, K2, K4, K5, K6 | `lake build` clean; `#print axioms` standard only; N1–N5 stated as counter-`example`s |
| T2 Lean decisions | new `Custody/Repairer.lean`, `Custody/Due.lean` | `decide`, `due`; R1–R7, W1–W2 | as T1 |
| T3 Keeper rule | `src/stream/wire.rs`, `src/stream/codec.rs`, `src/stream/keeper/rules.rs`, `src/stream/keeper/state.rs`, `verification/verus/stream_keeper/*` | `SealMode` on the wire (hard cutover, no compatibility: never deployed), `Refusal::Active`, `guard_admits`, `custody_admits`, mode stored in `promised`; delete keeper `SealPolicy` | Verus `stream_keeper` green; controls N1, N4, N5 fail at their laws; keeper tests incl. `keeper/tests/chain.rs:1859-1864` idle tests and a new "promise resets touched" test |
| T4 Link | `verification/link/{specs.json,Equivalences.lean,mappings.py,Bridge.lean,controls.json,inventory.md}` | the six equivalences of §5.4 | `python3 verification/link/run.py` green; each new control fails |
| T5 Writer seal modes | `src/stream/writer/mod.rs`, `src/stream/writer/decision.rs`, `src/stream/proposer/recovery.rs`, `verification/verus/stream_writer/*`, `stream_proposer/*`, `contract/src/lib.rs` (only if OD-T4 = yes) | `seal_custodial`, `seal_claim`, `reports_active`; `journal_link` uses `Claim`; delete writer `SealPolicy` | Verus areas green; writer tests for `Active` majority, mixed refusals → `Unavailable`, identical retry |
| T6 Repairer kernel | new `src/stream/custody/{mod,decide,due}.rs`, new `verification/verus/stream_custody/*` | `decide`, `due`, `spare` verified | Verus `stream_custody` green; N6–N12 fail at their laws |
| T7 Repairer shell | `src/stream/repair.rs`, `src/stream/repair/daemon.rs`, `src/stream/writer/reconfigure.rs` (`watch`/`due` call site only) | shell calls `decide`; delete `ATTEMPTS` loop, `promised()`, `restore_damaged`/`Restore`/`Damaged`; `List` reports quarantined copies | repair tests; sim race, duel and quarantine scenarios pass; recorded `(Observation, Action)` replay equals Lean `decide` |
| T8 Liveness | new `Liveness/{PartialSync,Progress,Restore}.lean`; `verus/stream_proposer` `decreases` | L1–L7, K3 | `lake build` clean; N14, N15 |
| T9 TLC | `verification/119-stream-journal/{StreamJournal.tla,run.py,EXPECTED.md}` | `custody` scenario: K1, K2, K4 invariants, L6 under fairness | TLC passes; a control dropping the guard violates K1 |
| T10 Docs | `verification/target-journal.md` §5.4, §5.6, §11.1, §17 D10; `verification/formal-inventory.md` | restate per §2.4; FI gains `stream_custody`, the liveness rows, and the corrected Verus area count (GL §6) | doc review |
| T11 RTDB (RTDB repo, separate owner) | RM `note_competing_seal`, `renew` | only if OD-T4/OD-T5 accepted | RTDB DST: a custodial fence re-taken immediately; a staged-restore writer is not fenced |

Order: T1 → T2 → T3 → T4 → T5 → T6 → T7, with T8 and T9 in parallel after T2, and T10 last.

---

## 8. Owner decisions

**OD-T1. Restate D10 and A7 as a keeper-enforced guard (changes TJ §5.6, §17 D10, the
`Seal` wire request, and G14.3's proof obligation).**
- (a) Keep: the repairer probes, then seals unconditionally. G14.3 stays a heuristic and is
  false under the probe-to-promise race and the duel (§0).
- (b) Repairer-only fix: re-probe just before sealing, and never re-seal on `Fenced`. This
  narrows the window but does not close it; K1 is unprovable.
- (c) Keeper-enforced `Custody { quiet }` guard (this draft). G14.3 becomes a safety
  theorem; G1–G9 untouched (K0); no lease, no writer timeout.
**Recommend (c).** It is the only option under which GL G14.3 as written is a theorem.
It is not the "liveness lease" D10 rejects: no one is granted anything that expires; a
keeper only refuses to fence while it has seen recent activity.

**OD-T2. Who may write the journal stream.**
- (a) Operator seals unconditionally (today).
- (b) Operator uses `Claim { quiet }`, with an explicit `--force` that uses `Takeover`.
- (c) Only `Claim`, no force.
**Recommend (b).** Roster changes are rare and can wait one guard; `--force` remains for a
stuck journal stream.

**OD-T3. Bind seal modes to identity roles (G9).**
- (a) Any authenticated identity may use any mode (A-writers trusts the repairer to choose
  `Custody`).
- (b) The keeper requires `Custody`/`Claim` with `quiet_ms ≥ D_min` for identities whose
  certificate carries the repairer or operator role, and `Takeover` only for writer
  identities. `D_min` lives in the journal genesis.
**Recommend (b).** It replaces the deleted `SealPolicy` with a fixed, verified rule, and it
makes K3/L4 hold even for a misconfigured repairer (a wrong `idle_after` in its config file).

**OD-T4. Tell the consumer that a fence was custodial (changes `JournalError::Fenced`,
`contract/src/lib.rs:167`, and RTDB's `note_competing_seal`).**
- (a) No: RTDB treats the repairer as a competitor and waits one lease
  (`note_competing_seal` sets `until = lease_end()`, RM:705-711), so a repair fence costs
  one lease of unavailability.
- (b) Yes: `Fenced { current, custodial }`. With K4, a custodial tenure changed no record,
  so RTDB may re-take at once. Its `Takeover` seal fences the repairer mid-move, and the
  live writer then performs the move itself (G14.1), so the move still completes.
**Recommend (b).** It turns RD §4.2 "Failures" bullet 3 from "withdraw and wait for the
lease rule" into an immediate re-take, and K4 is what makes that safe.

**OD-T5. Does a holder's `head(Linearizable)` confirmation count as activity?**
RTDB's staged-restore writer renews its lease by `confirm_writer_head` with no append
(RM:714-721), so today a staged restore idle for `idle_after` while a keeper is lost can be
fenced by the repairer. RTDB's normal renewal appends `Lease` every half lease
(RM:460, :727), so ordinary writers are safe.
- (a) No: only applied mutations reset `touched`; RTDB makes staged restore append a
  renewal.
- (b) Yes: a `Check` under the caller's own current promise resets the volatile `touched`
  (no WAL write).
**Recommend (b).** "Quiet" is a liveness signal, not durable state; a confirmed holder is
by definition live. K1 is restated with "accepted or confirmed", and the proof is
unchanged because a confirmation also needs `promised = e`.

**OD-T6. Parameter relation, as a deployment invariant.** K3 needs
`(g + Δ)(1+ρ) < idle_after`, with `g` RTDB's longest gap between commits of a live writer
(about `lease_micros/2`, RM:460). RD §4.2 gives a three-second grant and RD §4.10 the
60 s `idle_after`. **Recommend** that Logkeeper's daemon config refuse
`idle_after < 4 × lane_timeout`, and that RTDB's binding check record
`lease/2 + Δ < idle_after/(1+ρ)` at startup. This is the only cross-repository constant
this boundary has.
