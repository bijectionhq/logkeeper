# Boundary 2: takeover and liveness, "who may seal" (converged)

2026-12-02. This merges three independent drafts:
- `drafts/2-takeover-minimal.md` (**M**);
- `drafts/2-takeover-consumer.md` (**C**);
- `drafts/2-takeover-proof.md` (**P**).

> **Revision note (2026-12-02).** Superseded in part by README revision 2: the guard also exempts `promised = none`, and a fresh `Join` is not activity (CS-S6); the holder confirmation and every mutation are bound to the transport identity (X24); `Trim` requires a Writer tenure; `plan_round` threads `Activity` (X29). The §6 ownership column is superseded by README G.2/G.2b.

Snapshot: Logkeeper `origin/main` `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`).
Inputs: `verification/kernel/00-guarantees.md` (**GL**), `verification/target-journal.md` (**TJ**),
`verification/formal-inventory.md` (**FI**), RTDB `origin/main:dev/doc/rtdb-multi-writer-driven.md`
(**RD §n**) and `origin/main:rust/crates/db/src/multi.rs` (**RM:line**). Every repository claim
below was re-read for this document; section 0.4 lists the draft claims that turned out wrong.

---

## 0. Summary

### 0.1 The design in one paragraph

The journal never decides **who should write**. RTDB decides that with its lease records
(RD §4.2), and the journal has no writer-replacement timeout (G13). The journal decides only
**whether a promise may be granted**. There are two **tenures** of an epoch:
- a **Writer** tenure, which is unguarded and may commit anything G2 allows;
- a **Custody** tenure, which only the repairer may open. It is granted by a keeper only if
  that keeper has seen no activity on the stream for `QUIET` of its own monotonic time. It
  commits only `Seal` and `Reconfigure` links.

The quiet check moves from the repairer's probe (where it races) into the keeper's promise
(where it is atomic). Every commit and every seal reaches a majority, so quorum intersection
turns a keeper-local check into a stream-wide law. The guard can only refuse, so every
guarded step is an unguarded step, and G1–G9 stay free of clocks (law K0). The repairer
becomes one pure, verified function, `decide`, plus a thin I/O shell. One pure trigger
function, `due`, is shared by the live writer and the repairer.

### 0.2 Repository findings (all re-verified at `521ad12d`)

| # | Defect | Evidence | Guarantee it breaks |
| --- | --- | --- | --- |
| F1 | **Check-then-seal race.** The repairer tests idleness with `Check` (`idleness`, `gone`) and later seals with no re-check. A writer that commits in between is fenced. | `src/stream/repair.rs:324-345`, then `repair_stream` `:630-643` | G14.3 ("only a writer quiet for at least `idle_after`") |
| F2 | **The repairer duels.** On `Fenced { current }` from `seal` or from `reconfigure_lost` it seals again at `current + 1`; on `Unavailable` it seals above every promise seen again. Up to `ATTEMPTS = 3` fresh epochs per stream per pass, with no new idle test. A `Fenced` reply means another proposer just sealed, for example an RTDB takeover. | `repair.rs:43-44`, `:639-673` | A7 / G14.3 "at most one fence per move"; makes G13.2 useless in practice |
| F3 | **Seal before spare.** `repair_stream` seals, then `reconfigure_lost` discovers `Degraded` or `Lost`. A parked stream with no valid spare gains one `Seal` link per `idle_after` for as long as it lacks a spare. Links are never removed (G6). | `repair.rs:640-663`; `writer/reconfigure.rs:278-300` | G6 (bounded authority), G14.4 |
| F4 | **Trigger set is "unreachable" only.** The daemon declares a keeper lost only if unreachable for `lane_timeout`. A quarantined copy answers `NotFound`; a retired or re-keyed keeper stays reachable. None of them is ever moved for a parked stream. The live writer's `due` does move `NotFound` and retired members, and rotates re-keyed ones. | `repair/daemon.rs:144-163`; `keeper/mod.rs:911-913`, `:835-840`; `writer/reconfigure.rs:476-505`; TJ §18 last bullet | G14.2 premise ("lost, wiped, retired, re-keyed or quarantined") |
| F5 | **The repairer is a full `Writer`.** It can append, trim and delete under its epoch. `repair_stream` is public, does not test idleness, and is called by the simulation. | `repair.rs:630-631`, doc comment "It does not test idleness"; `keeper/simulation/reconfigure.rs:26,335` | G9 (and RTDB W1) only by trust |
| F6 | **The operator seals the journal stream unconditionally** at `promised + 1`. | `writer/reconfigure.rs:361-371` (`journal_link`); TJ §18 | none if the operator uses a Writer tenure (decided in 0.3 row 9) |
| F7 | **RTDB cannot tell a repair fence from a competitor.** Any `Fenced` calls `note_competing_seal`, which waits a full lease (3 s hosted, 5 s server) before retaking. `writer_attempt` is seeded from RTDB's own `state().epoch`, so the first takeover seal after a repair is itself `Fenced`. | RM:535, :676-712, :1750-1754; `server/src/multi/activation.rs` `HOSTED_WRITER_LEASE_MICROS = 3_000_000`; `server/src/multi.rs` `WRITER_LEASE_MICROS = 5_000_000`; RD line 1467 | R-G2 latency, not safety |
| F8 | **A staged-restore writer renews with no mutation.** It renews its lease with `confirm_writer_head` (a read-only `Check { epoch }`) and requires the head to stay `Lsn(1)`, so it cannot append a `Lease` record. A keeper's `touched` is reset only by admitted WAL entries, so such a writer looks idle and can be fenced. | RM:714-722; `writer/mod.rs:220-236`, `writer/head.rs:151`; `keeper/state.rs:1623-1631` | G14.3 corollary |

No liveness property is proved or model-checked today: FI "Not covered" lists "A Verus proof of
`Writer::reconfigure` and the repairer's control flow", and `StreamJournal.tla` contains no
`WF_` (count 0).

### 0.3 Disagreements between the drafts, and the decision

| # | Topic | M | C | P | **Decision** | Reasoning |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Where quietness is checked | Repairer samples a `Mark` twice, `idle_after` apart; delete the keeper clock (`touched`, `idle_ms`) | Keeper guard on the promise, counting writer-tenure activity only | Keeper guard on the promise, counting every applied mutation and grant | **Keeper guard (C, P).** | M's two-sample test still races: a writer that commits after the second sample and before the promise is fenced (F1 survives). Only a check atomic with the promise makes G14.3 a theorem (K1). M's objection, that a clock sits outside every model, is answered by K0: the guard only refuses, so G1–G9 are proved over the unguarded step and transfer unchanged, and the clock appears only in the `Takeover` namespace under A-mono. |
| 2 | What counts as activity | — (marks) | Writer-tenure requests only; maintenance does not touch, so the repairer can retry | Every applied mutation, including every granted promise | **P, plus holder confirmations (OD-T5).** Every admitted WAL entry and every granted promise, of either tenure, resets `touched`; an identical retry is exempt from the guard. | C's reason (the repairer must retry its own tenure) is met by the identical-retry exemption (K6). Counting custody activity gives K2: two repairers cannot fence each other faster than `QUIET`, which is what lets "run one repairer" go. C's handoff window (C3) still holds because a Writer seal also resets `touched`. |
| 3 | Tenure confined to links | No; A-writers trusts the repairer | Yes | Yes (Custody); `Claim` may write records | **Yes.** A Custody epoch commits only `Seal` and `Reconfigure` links. | It gives K4, which is what makes an immediate RTDB re-take safe (C2): a custody epoch changed no record. It also turns G9's "only writers mutate" from a trust statement into a keeper rule for the repairer. The cost is one bit. |
| 4 | Tenure visible to the consumer | No; RTDB re-takes at once | `Fenced { current, tenure }`, `View.tenure` | `Fenced { current, custodial }` | **Expose it** (OD-T4). | M's premise is false: RTDB waits a full lease after any `Fenced` (F7, RM:694-712). Without the bit RTDB must keep that wait. |
| 5 | Operator on the journal stream | An ordinary consumer | not addressed | New `Claim { quiet }` mode, plus `--force` | **Writer tenure; no third mode.** | No guarantee forces `Claim`. The operator writes records (`Enroll`/`Retire` become journal-stream records, GL row 19), so it is a writer. Fencing a custody move costs one move, and the operator's own writer then completes the move (G14.1). Two operators duelling is an operator concern, as it is in RTDB (`CONTENTION_BACKOFF`, `server/src/multi/activation.rs`). |
| 6 | Who may open a Custody tenure | Anyone in `writers` (OD-T5 a) | Only the repairer identity | Bind modes to identity roles; `D_min` in genesis | **Bind by identity class** (OD-T3): keeper config gains `repairers`, which may seal only Custody; `writers` may seal only Writer. | Makes K1/K3 hold even for a buggy or misconfigured repairer. Replaces the deleted `SealPolicy` (GL row 12) with a fixed, verified rule. The keeper ACL is already per-class config (`transport.rs:86-87`). |
| 7 | Where `QUIET` lives | Repairer config | Certified journal-stream parameter | Request field, floored by `D_min` in the journal genesis | **A field of each stream's genesis** (OD-T2). The request carries none. | Keepers hold no anchor and do not read journal parameters (`keeper/state.rs:770-771`), so a journal-stream parameter is not keeper-enforceable without new keeper state. Every keeper does hold each stream's genesis. One value per stream is then enforced by every member, read by the repairer from the verified authority, and chosen and checked by the consumer that builds the genesis (`Writer::genesis()`, TJ §11). |
| 8 | Repairer reply to `Unavailable` | Stop | Re-promise the same proposal | `RetrySame` | **`RetrySame`**, bounded per pass. | Safe by K6 (fences nothing new); better for G14.2 than stopping. |
| 9 | Spare check order | Seal, then shell maps `spare = None` to `Degraded` | Check spare **before** sealing | Seal, then `Degraded` | **C.** `Degraded` and `Lost` are decided with no seal. | Fixes F3; gives L8 (no link growth without a move). |
| 10 | Trigger function | Separate `lane_due` (writer) and `lost` (repairer) | One shared `due` | Separate `due` and loss classifier | **One shared `due`** in `placement.rs`. | G14's premise lists the same causes for both sealers; one function cannot drift (F4 is exactly such drift). |
| 11 | `idle_ms` on the wire | Delete | Rename `writer_idle_ms` | Keep as advisory | **Keep `idle_ms`, advisory, redefined as the guard's quiet time.** | The repairer's pre-filter avoids wasted partial grants; no law reads it. |
| 12 | "Run one repairer" (TJ §5.6) | Delete | — | Implied by K2 | **Delete.** | K2 separates custody grants by `QUIET`; L6 gains `+ r·QUIET` for `r` repairers. |
| 13 | Clock assumptions | Timer-rate `ρ` inside A-sync | A-sync(Δ, ρ) | A-mono (safety) and A-rate (liveness) | **P's split.** A-mono for K1/K2; A-sync gains `ρ`. | K1 and K2 need only monotone local time and a restart that resets to "now"; they need no rate. Stating them without `ρ` keeps G14.3's safety part free of synchrony. |
| 14 | Holder confirmation as activity | — | — | OD-T5: yes | **Yes** (OD-T5). | Forced by F8: the staged-restore writer cannot append without breaking its `head == Lsn(1)` check (RM:719-720). |
| 15 | Seal link body | — | Keep one tenure bit | Mode only in the promise | **Tenure bit in the `Seal` link** (OD-T9). | TJ §5.6 step 4 already says "The `Seal` link records the repairer's tenure". With the bit, K4 is checkable by any verifier from the chain (G10.3), and a keeper that learns an epoch by `Sync` knows its tenure. |
| 16 | Liveness proof form | Lean bounded-response, TLC cross-check | Same | Same | **Agreed.** | First-order `∀ t ≥ GST … ∃ t' ≤ t + B`, by measure induction; no LTL in Lean. TLC adds the first `WF_` scenario. |

### 0.4 Draft claims corrected

- P cites `two_majorities_share`; no such lemma exists. The quorum lemma is
  `JournalRefinement.majorities_overlap` (`lean/Logkeeper/JournalRefinement.lean:55`).
- M (F3) says "every mutation, including the repairer's own failed promise, resets it".
  Only applied WAL entries reset `touched` (`keeper/state.rs:1623-1631`); a refused promise
  writes nothing. A *granted* promise on a minority does reset it.
- M's O-R2 ("RTDB re-takes at once" after a repairer seal) is false today (F7).
- The writer's lane `refused` flag means a `NotFound` failure only
  (`proposer/append.rs:700-704`), not a fence. A minority custody grant therefore makes a
  writer's lane `behind`, not `refused`. Under K3 such a grant can only occur on a keeper the
  writer has not reached for `QUIET > lane_timeout`, which the writer's `due` already moves.

---

## 1. Guarantees delivered, and assumptions

### 1.1 Delivered

| G | Part this boundary owns | After this design |
| --- | --- | --- |
| **G2** | Who may hold an epoch; `Fenced` definite, now also for custody refusals; same-epoch restart fenced. Must be unchanged by tenures. | K0 refinement: every existing G2 theorem transfers. |
| **G9** | New clause: a Custody tenure commits only links; only `repairers` open one; `writers` cannot. | Keeper rule, Verus-verified, Lean K4. |
| **G13.1, .2, .5** | Holder progress; seal obstruction-free, **and Logkeeper's own daemons never obstruct a live writer**; proposer termination. No writer-replacement timeout. | Lean bounded-response theorems L1–L4; Verus `decreases`. |
| **G14.1–14.4** | Live writer restores with no fence; repairer restores idle streams including quarantined, retired and re-keyed members; at most one fence per move and only of a quiet writer; `Degraded` with no spare. | **G14.3 becomes a safety law enforced by keepers (K1, K2)**; 14.1, 14.2 liveness theorems (L5, L6); 14.4 decision law (R3). |
| G5 (two fields) | `View.tenure`; `idle_ms` advisory. | Coordinated with the G5 boundary. |

Consumed, not delivered: G1, G3, G4 (the domain rule inside `spare`, owned by the G4
boundary), G5 `head(Acknowledged)` after writer loss.

**Proposed restatement of GL G14.3** (OD-T1): "A Custody seal is granted by a keeper only if
that keeper applied nothing to the stream, granted no promise, and confirmed no holder, for
the stream's `QUIET` of its own monotonic time. Hence a Custody seal fences only a writer
that had nothing accepted for `QUIET` on some member of every quorum it used, and two
custody fences of one stream are separated by `QUIET`. A writer whose mutations or
confirmations reach every responsive member at real-time gaps `g` with
`(g + Δ)(1 + ρ) < QUIET` is never fenced by Logkeeper."

### 1.2 Assumptions (GL §1, plus two refinements)

| Assumption | Used by |
| --- | --- |
| A-crash, A-store, A-writers | every law |
| **A-mono** (new; weaker than A-clock): each keeper has a monotonic local clock; a restart resets `touched` to the clock's "now", never to a past value | K1, K2, K3 only |
| A-loss(f) | liveness: a responsive majority exists |
| **A-sync(Δ, ρ)** (refined): after an unknown `GST`, one-way delay plus processing between correct processes is at most `Δ`, and every local monotonic clock advances at a rate in `[1-ρ, 1+ρ]` of real time | L1–L8, C1–C3 |

A-mono is what `tokio::time::Instant` gives `touched` today (`keeper/state.rs:573, 829, 862-864`).
Neither refinement is A-clock: no clock value is compared across processes, and no clock
enters any statement about history. G12 remains the only user of A-clock.

**Parameters**, never in a G1–G9 theorem: `QUIET` (per stream, in its genesis; today the
repairer's `idle_after`, default 60 s), `lane_timeout` (client, default 5 s), probe period
`P`, `RPC_TIMEOUT`.

**Consumer obligations** (RTDB owns them; RTDB is read-only here):
- **O-R1.** A candidate seals only after the lease lapses or is released (RD §4.2).
- **O-R2.** A leaseholder mutates or confirms at gaps `g` with `(g + Δ)(1 + ρ) < QUIET`. Today
  `g ≈ lease/2` (RM:460): 1.5 s hosted, 2.5 s server, against 60 s.
- **O-R3.** A genesis RTDB builds sets `QUIET` so that O-R2 holds, and RTDB checks it at start.

---

## 2. The minimal kernel for this boundary

### 2.1 Ownership

| Question | Owner | Mechanism |
| --- | --- | --- |
| Who **should** write | RTDB | `Lease`, `WriterRelease`, `DeploymentRetirement` records; clock agreement via G12 `stamp`. |
| When to replace a writer | RTDB only | Lease lapse or release. The journal has no writer timeout. |
| Who **may** append, trim or end now | Journal | The newest Writer tenure (G2, G9). |
| When to replace a **member** | Journal | The live writer after `lane_timeout` (G14.1); otherwise the repairer (G14.2). |
| Whether a Custody seal may be granted now | **Each keeper**, atomically with the promise | The quiet guard (K1). |
| What a fenced RTDB node does | RTDB | `Fenced { tenure: Writer }`: competing-seal wait. `Fenced { tenure: Custody }`: re-take at once (OD-T4, OD-T11). |
| Roster changes on the journal stream | Operator, as a Writer tenure | No special mode. |

TJ §11.1's four "Writer takeover" bullets are RTDB policy (already RD §4.2). TJ keeps one
sentence: "The journal has no writer-replacement timeout; a consumer replaces writers with
Writer seals under its own policy."

### 2.2 State (per keeper, per stream)

```text
promised : Option (epoch, identity, proposal, tenure)   -- durable (WAL); tenure is new
touched  : Instant                                      -- exists (state.rs:573); volatile
quiet_ms : u64                                          -- from the stream's genesis; immutable
```

`touched` is set to `now` by:
- every admitted WAL entry except `Create`, `Join` to an existing copy and `Discard`
  (today, `state.rs:1623-1631`), which includes every **granted** promise of either tenure;
- a **holder confirmation**: a `Check { epoch }` whose `epoch` and transport identity equal
  the current promise (new, volatile, no WAL write; OD-T5);
- a restart (`state.rs:829`).

Every reset only makes the keeper refuse more Custody grants, the safe direction.

### 2.3 Primitives (exact signatures)

**Wire** (`src/stream/wire.rs`; hard cutover, no compatibility):

```rust
pub enum Tenure { Writer, Custody }

Request::Seal { stream: StreamId, epoch: Epoch, proposal: u128, tenure: Tenure,
                chain_head: LinkIndex, certified: Option<Certified> }

/// Definite: nothing changed on the keeper.
Refusal::Active { quiet_ms: u64 }

pub struct StreamView { /* existing fields */,
    pub promised: Option<(Epoch, Identity, u128, Tenure)>,
    /// Advisory: ms since `touched`. Read by the repairer's pre-filter; no law reads it.
    pub idle_ms: u64 }

/// Seal link body (OD-T9): `LinkKind::Seal { epoch, tenure }`.
```

**Stream genesis** (history crate, coordinated with boundary 1): `quiet_ms: u64`, with a
protocol minimum `QUIET_MIN_MS` (proposed 10 000) checked by `create` and by verifiers.

**Keeper ACL** (`src/stream/transport.rs` `Config`): `repairers: Vec<String>` beside
`clients` and `writers`. `IdentityClass = Client | Writer | Repairer`.

**Keeper rules, pure** (`src/stream/keeper/rules.rs`, Verus `stream_keeper`):

```rust
/// G2 admissibility, unchanged (rules.rs:28-33).
fn may_seal(has_promise: bool, current: u64, epoch: u64, same_identity: bool) -> bool;

/// Writers open Writer tenures; repairers open Custody tenures; clients open none.
fn role_allows(class: IdentityClass, tenure: Tenure) -> bool;

/// The custody guard. `identical` = same epoch, identity, proposal and tenure (rules.rs:402).
fn guard_admits(identical: bool, tenure: Tenure, quiet_ms: u64, idle_ms: u64) -> bool {
    identical || tenure == Tenure::Writer || idle_ms >= quiet_ms
}

/// What a tenure may commit at its own epoch. Adopted lower-epoch entries are unaffected.
fn tenure_admits(tenure: Tenure, entry: EntryKind) -> bool;   // Custody: Seal and Reconfigure links only

/// The Seal arm: Unauthorized ⇐ !role_allows; Stale ⇐ stale; Fenced ⇐ !may_seal;
/// Active ⇐ !guard_admits; Grant otherwise. Fixed order.
fn decide_seal(..) -> SealDecision;

/// Whether a request resets `touched`.
fn is_activity(request: &Request, holder_check: bool) -> bool;
```

**Proposer and writer** (`src/stream/proposer/recovery.rs`, `src/stream/writer/decision.rs`):
the seal machine carries `tenure`. `reports_active` mirrors `reports_fenced`
(`writer/decision.rs:162-167`): `Active` only when a majority refused with `Active` or
`Fenced`, at least one `Active`, and no grant pending. Both are definite.

**Contract** (`contract/src/lib.rs`): `seal(stream, epoch)` is unchanged and always a Writer
seal. Two outputs gain the tenure (OD-T4):

```rust
JournalError::Fenced { current: Epoch, tenure: Tenure }        // lib.rs:167 today: { current }
View { head, floor, epoch, proposal, tenure, retained_bytes }  // GL G5 View + tenure
```

**Custodian** (replaces "the repairer holds a `Writer`"), `src/stream/repair/custodian.rs`,
over writer internals, with no append, trim or end:

```rust
impl Custodian {
    async fn seal(&self, stream: StreamId, epoch: Epoch, retry: Option<u128>) -> SealOutcome;
    async fn reconfigure(&self, stream: StreamId, change: Move) -> Result<Moved>;
}
```

**Pure decisions** (the verified kernel of this boundary):

```rust
// src/stream/placement.rs — shared by the live writer and the repairer
pub enum MemberStatus { Healthy, Silent { for_ms: u64 }, NotFound /* wiped or quarantined */,
                        Retired, Rekeyed }
pub enum Due { Lost(usize), Rotate(usize) }
pub fn due(status: &[MemberStatus], lane_timeout_ms: u64) -> Option<Due>;
pub fn spare(..) -> Option<KeeperId>;   // existing (placement.rs); domain rule owned by boundary G4

// src/stream/repair/decide.rs — the repairer, no I/O
pub struct Probe { pub keeper: KeeperId, pub member: bool,
                   pub view: Option<ProbeView> /* None = no answer */ }
pub struct ProbeView { pub promised: Option<(Epoch, Tenure)>, pub idle_ms: u64,
                       pub status: MemberStatus }
pub struct Observation {
    pub governing: Vec<KeeperId>,   // verified tip ensemble, n = 2f+1
    pub status: Vec<MemberStatus>,  // one per governing member
    pub probes: Vec<Probe>,         // governing members plus learners and other listed holders
    pub spare: Option<KeeperId>,    // placement::spare, domain rule applied
    pub quiet_ms: u64,              // from the verified genesis
    pub attempt: Option<(Epoch, u128)>,
    pub last: Option<SealOutcome>,  // Ok | Fenced { tenure } | Active | Unavailable
}
pub enum Decision {
    Healthy, Discard(Vec<KeeperId>),
    Active, Unknown,                // a copy is active; or no quiet majority answered
    Degraded, Lost, Failed,         // reported, no seal
    Seal { epoch: Epoch }, RetrySame, Reconfigure(Due, KeeperId),
}
pub fn decide(obs: &Observation, lane_timeout_ms: u64, retries_left: u8) -> Decision;
```

**`decide`, in order** (also the order of laws R1–R8):
1. `due(status) = None` gives `Healthy`, or `Discard` of orphan learners and departed copies (TJ §5.7).
2. Fewer than `f + 1` governing members usable gives `Lost`. No seal.
3. `Lost(_)` with `spare = None` gives `Degraded`. No seal. (`Rotate` needs no spare.)
4. Any answering copy, member or learner, with `idle_ms < quiet_ms` gives `Active`. Fewer than
   `f + 1` governing members answering with `idle_ms ≥ quiet_ms` gives `Unknown`. A non-answer
   is never evidence.
5. `last = Ok` gives `Reconfigure(due, spare)`. `last ∈ {Fenced, Active}` gives `Active`.
   `last = Unavailable` gives `RetrySame` while `retries_left > 0`, else `Unknown`.
6. Otherwise `Seal { epoch: 1 + max observed promised epoch }`; overflow gives `Failed`.

The live writer calls the same `due` from `Writer::watch` and never seals; a `Due` carries no
epoch, so G14.1's "no fence and no new epoch" is structural.

### 2.4 Deleted, merged, moved

| Item | Where | Verdict | Reason |
| --- | --- | --- | --- |
| `ATTEMPTS` loop; reseal on `Fenced` and on `Unavailable`; `promised()` re-probe | `repair.rs:43-44`, `:613-674` | **Delete** | F2. Replaced by `decide` step 5. |
| Public `repair_stream` | `repair.rs:630`; `keeper/simulation/reconfigure.rs:335` | **Delete**; the simulation drives `decide` + shell | F5 |
| `gone`, `idleness`, `affected`'s per-keeper "lost" | `repair.rs:430-446, 593-604`; `daemon.rs:158-163` | **Fold** into `decide` and `due` | One verified function; F4. |
| `Writer::due` (inline, reads `Instant::now()` and two locks) | `writer/reconfigure.rs:476-505` | **Move** to `placement::due` over a status snapshot | One trigger set. |
| `Repairer.writer: Writer` | `repair.rs` | **Replace** with `Custodian` | G9. |
| `restore_damaged`, `restore`, `Restorations`, `Damaged`/`Restore` requests | `repair.rs:448-547`; `daemon.rs:167-168` | **Delete** (GL row 15) | `NotFound` from quarantine is a `due` cause. |
| Keeper and writer `SealPolicy` | `keeper/mod.rs:70-88, 118`; `writer/mod.rs:65-77, 213`; `testing/cluster.rs:508` | **Delete** (GL row 12) | Replaced by `role_allows`. |
| `idle_after_secs` in repairer config | `repair/daemon.rs:45-49, 65-67` | **Move** to the stream genesis (`quiet_ms`) | OD-T2. |
| Probe-then-seal as the safety argument; "Run one repairer"; "it re-seals at `current + 1`" | TJ §5.6 | **Restate** | K1, K2; RTDB's actual reaction is its lease rule. |
| D10 "may fence a quiet live writer … would need a liveness lease" | TJ §17 | **Restate** (OD-T1) | The guard is not a lease: nothing is granted that expires. |
| TJ §11.1 "Writer takeover" bullets | TJ §11.1 | **Move to RTDB** (already RD §4.2) | Consumer policy. |
| `Kernel.lean` `Authority.sealed`, `generation`; `StreamReplacement.lean` | `lean/Logkeeper/` | **Retire** (GL rows 24–25) | Not the shipped takeover. |
| Journal lease or writer-replacement timer | not built | **Never add** | G13. |

Nothing moves from RTDB into Logkeeper.

---

## 3. Core laws and the Lean model

### 3.1 Notation

`n = 2f + 1`; `Majority` is `JournalRefinement.Majority`, generic in `n`. `clk k t` is keeper
`k`'s local time at step `t`; `quiet k s t = clk k t − touched k s t`.
`Commit(s, e, x, A)`: entry `x` of epoch `e` acknowledged on majority `A`.
`Grant(s, e', τ, Q, t')`: a seal of tenure `τ` at `e'` completed on promise majority `Q`.

### 3.2 Safety (A-crash, A-store, A-writers; K1–K3 add A-mono)

- **K0 `guarded_step_refines`.** Erasing tenure, role and guard maps every guarded step to a
  `StreamJournal.Step` or to a stutter (`Active` refusal). Hence every `Reachable` theorem of
  `StreamJournal.lean` (G1, G2, G3, G6) holds unchanged, and no clock appears in G1–G9.
- **K1 `custody_fences_only_quiet`.** If `Grant(s, e', Custody, Q, t')` and
  `Commit(s, e, x, A)` with `e < e'`, then some `k ∈ A ∩ Q` accepted `x` at local time `a`
  with `clk k t'_k − a ≥ quiet_ms`. Proof: `majorities_overlap` gives `k`. If `k` accepted
  after its promise, `MayAppend k e` was false (`StreamJournal.lean:52`), contradiction; so
  `touched ≥ a` at the grant, and the guard gives the bound. A restart in between sets
  `touched := clk ≥ a` (A-mono).
- **K2 `custody_grants_separated`.** Two Custody grants at fresh epochs `e₁ < e₂` on `Q₁`, `Q₂`:
  some `k ∈ Q₁ ∩ Q₂` granted both, and `clk k t₂ − clk k t₁ ≥ quiet_ms`. Same proof, with
  the first grant in place of the accept.
- **K3 `holder_confirmation_counts`.** K1 holds with "accepted or confirmed" in place of
  "accepted": a holder `Check` needs `promised = e`, so it precedes the custody promise.
- **K4 `custody_confined`.** In `C(s)`, every entry after a `Seal { tenure: Custody }` link and
  before the next `Seal` link is a `Reconfigure` link. Corollary: every record, floor move and
  `End` was proposed under a Writer tenure; `seal` after a custody epoch returns the same
  record head as before it.
- **K5 `active_is_definite`.** `Active` leaves durable keeper state unchanged (analogue of
  `StreamRecovery.definitive_refusal_keeps_durable_state`, `StreamRecovery.lean:329`), and the
  proposer reports `Active` only under the majority rule of 2.3.
- **K6 `identical_retry_unguarded`.** `guard_admits true τ q i = true`.
- **K7 `promise_tenure_stable`.** A keeper's promise epoch never decreases; at an equal epoch,
  identity, proposal and tenure are equal.
- **K8 `role_binding`.** A granted Writer promise came from a `writers` identity; a Custody
  promise from a `repairers` identity.

### 3.3 Decision laws (pure)

- **R1 `move_has_cause`.** `Reconfigure(d, _)` implies `due status = some d`.
- **R2 `spare_valid`.** `Reconfigure(Lost s, sp, _)` implies `sp ∉ governing`, `sp` enrolled
  and not quarantined, `sp = spare(..)`, and the new ensemble keeps the G4 domain rule (the
  last via the G4 boundary's `spare_keeps_domain_rule`).
- **R3 `no_useless_seal`.** `spare = none` for a `Lost` cause, or fewer than `f + 1` usable
  members, gives `Degraded` or `Lost`, which carry no epoch.
- **R4 `quiet_evidence`.** `Seal` implies no answering copy has `idle_ms < quiet_ms`, and at
  least `f + 1` governing members answered with `idle_ms ≥ quiet_ms`.
- **R5 `seal_above_observed`.** `Seal { e }` implies `e > every observed promised epoch`.
- **R6 `no_duel`.** `last ∈ {Fenced, Active}` never yields `Seal`; `last = Unavailable`
  yields `RetrySame` or `Unknown`. So one decision sequence issues at most one fresh epoch.
- **R7 `loss_complete`.** `due` names a slot iff its status is `NotFound`, `Retired`,
  `Rekeyed` (as `Rotate`), or `Silent { for_ms ≥ lane_timeout }`. `Healthy ↔ due = none`.
- **R8 `shared_trigger`.** The writer's `watch` and the repairer call the same `due`; a lane
  that is not behind maps to `Healthy` whatever its silence (today's `behind && silent`).

### 3.4 Liveness and timing (A-sync(Δ, ρ), A-loss(f))

All are bounded-response statements over timed runs:
`∀ t ≥ GST, Pre t → ∃ t' ≤ t + B, Post t'`. `L` is the number of links a seal must adopt
after its `chain_head`; `T_seal = (L + 1)·3·2Δ` (TJ §5.5 "Each pass consumes a link").

- **L1 `machine_terminates` (G13.5).** Every proposer `advance` (`proposer/mod.rs`) either
  completes or strictly decreases `μ = (links left, slots without reply or expiry, phase)`,
  lexicographic. Holds before GST too, since expiries are local timers.
- **L2 `seal_obstruction_free` (G13.2).** With a responsive majority of every named ensemble,
  no other promise `≥ e` sent in `[t, t + T_seal]`, and (for Custody) the guard satisfied on
  that majority, `seal(e)` completes by `t + T_seal`.
- **L3 `holder_progress` (G13.1).** The newest Writer-tenure holder's `append`, `trim` and
  `head(Linearizable)` complete within `2·2Δ`, plus one barrier round trip during a move,
  while no higher promise is granted.
- **L4 `logkeeper_never_obstructs` (G13 with K1).** If the holder mutates or confirms on every
  responsive member at real gaps `g` with `(g + Δ)(1 + ρ) < quiet_ms`, no Custody grant
  completes while it holds its epoch. So L2 and L3 hold for RTDB with no assumption about the
  repairer. This is the theorem behind RD §4.2 "Logkeeper has no writer-replacement timeout".
- **L5 `live_writer_restores` (G14.1).** A member silent from `t₀`, a live holder, a responsive
  valid spare: the `Reconfigure` commits by
  `t₀ + lane_timeout/(1−ρ) + tick + C(H) + T_link`, with no seal (R8, `Due` has no epoch).
- **L6 `idle_stream_restored` (G14.2).** No Writer activity since `t₀ ≥ GST`, a member due from
  `t₁`, a responsive majority and spare, `r` repairers probing every `P`: restored by
  `max(t₀ + quiet_ms/(1−ρ), t₁ + lane_timeout/(1−ρ)) + P + T_seal + C(H) + T_link + (r−1)·quiet_ms/(1−ρ)`.
- **L7 `one_fence_per_move` (G14.3).** Between a member's loss and the `Reconfigure` that
  removes it, each Custody grant fences only a quiet writer (K1), grants are `quiet_ms` apart
  (K2), and with a live writer there are none (L4).
- **L8 `bounded_authority_growth`.** A `Degraded` or `Lost` stream gains no link from the
  repairer (R3); a completed move adds at most one Custody `Seal` and one `Reconfigure` per
  `quiet_ms` of contention.

### 3.5 Composition with RTDB (stated here, instantiated by RTDB)

- **C1 `leaseholder_never_fenced_by_logkeeper`.** L4 with `g = lease/2 + renewal latency`.
  Every fence an RTDB leaseholder sees then comes from another RTDB candidate.
- **C2 `custody_epoch_holds_no_rtdb_state`.** By K4, a Custody epoch committed no RTDB record,
  so `Fenced { tenure: Custody }` or `View.tenure = Custody` lets RTDB apply its lease rule with
  no competing-seal wait. Its Writer seal fences the custody move, and its own writer then
  completes the move (L5).
- **C3 `handoff_window`.** A Writer seal resets `touched` on its majority, so by K2's argument
  no Custody grant completes within `quiet_ms` (local) of it. A handoff claiming
  `fence.epoch + 1` (RM:590-625) within that window never meets a custody epoch.

### 3.6 Lean model structure

| File | Verdict | Contents |
| --- | --- | --- |
| `Logkeeper/Takeover/Tenure.lean` | new | `Tenure`, `IdentityClass`, `RoleAllows`, `GuardAdmits`, `TenureAdmits`, `PromiseAllowed`, `StepG`; K0, K4, K5, K6, K7, K8. Restates `StreamJournal.SealAllowed` (`:46`) as one conjunct. |
| `Logkeeper/Takeover/Clock.lean` | new | `LocalClock` (A-mono), restart rule, `quiet`, `IsActivity`. |
| `Logkeeper/Takeover/Guard.lean` | new | K1, K2, K3 over a `StreamTrace` timeline of `StepG` with per-keeper clocks, via `JournalRefinement.majorities_overlap`. |
| `Logkeeper/Takeover/Decide.lean` | new | `MemberStatus`, `due`, `Observation`, `decide`; R1–R8 by `decide`/`simp`/`omega`. Link target. |
| `Logkeeper/Liveness/PartialSync.lean` | new | `TimedRun`, `GST`, `Δ`, `ρ`, `Responsive`; round lemma (request to a responsive keeper answered within `2Δ`). |
| `Logkeeper/Liveness/Machine.lean` | new | Abstract `advance` with measure `μ`; L1. Extends `StreamProposer.Schedule` (`StreamProposer.lean:24`). |
| `Logkeeper/Liveness/Progress.lean` | new | L2, L3, L4. |
| `Logkeeper/Liveness/Restore.lean` | new | L5–L8. |
| `Logkeeper/Liveness/Consumer.lean` | new | C1–C3, parameterized by a consumer gap `g`. |
| `StreamIO.lean` | restate | `.promise e => k.live ∧ SealAllowed k e caller` (`:124`) gains the role and guard conjuncts. |
| `StreamJournal.lean`, `StreamReconfiguration.lean`, `StreamRecovery.lean`, `StreamProposer.lean`, `StreamTrace.lean` | keep | G2 sources (K0 target), two-majority link (L5), `local_promise_grows` (L2), schedule (L1), timeline (Guard). `StreamTrace` drops its `StreamReplacement` import. `Fin 3` generalization is owned by the kernel boundary (GL OD-2); this boundary's files are generic in `n` and instantiate at `Fin 3` until it lands. |
| `Kernel.lean`, `StreamReplacement.lean` | retire | GL rows 24–25. |

---

## 4. Rust shape, Verus and links

### 4.1 Verified kernel versus shell

| Function | File | Verus area |
| --- | --- | --- |
| `may_seal` (unchanged), `role_allows`, `guard_admits`, `tenure_admits`, `decide_seal`, `is_activity` | `src/stream/keeper/rules.rs` | `stream_keeper` |
| `reports_active` | `src/stream/writer/decision.rs` | `stream_writer` |
| `due`, `spare` | `src/stream/placement.rs` | `stream_repair` (new) |
| `decide` | `src/stream/repair/decide.rs` (new) | `stream_repair` |
| `advance` measure `μ` per machine | `src/stream/proposer/*.rs` | `stream_proposer` |
| `Custodian` | `src/stream/repair/custodian.rs` (new) | shell over `driver` |
| `Repairer::pass` | `src/stream/repair.rs` | shell: discover → probe → `verified_authority` → `decide` → act → report. No branch on epochs, idleness or spares. Target under 300 lines (689 today). |
| `daemon` | `src/stream/repair/daemon.rs` | shell: the candidate set is unreachable keepers ∪ retired ∪ re-keyed (from the verified roster) ∪ each reachable keeper's own quarantined copies (new `List` flag). |

The keeper state machine passes `idle_ms = state.idle_ms()` (`state.rs:862`) and the identity
class into `decide_seal`, and calls `is_activity` before resetting `touched`.

### 4.2 Verus laws

`stream_keeper/laws.rs`:
- `guard_never_refuses_an_identical_retry`
- `custody_grant_implies_quiet` (`Grant ∧ Custody ∧ ¬identical ⇒ idle_ms ≥ quiet_ms`)
- `writer_seal_is_today_rule` (`tenure = Writer`: `decide_seal` equals today's arm)
- `custody_admits_only_links`
- `repairer_cannot_open_writer_tenure`, `writer_cannot_open_custody_tenure`
- `promise_tenure_stable`
- `granted_promise_is_activity`, `holder_check_is_activity`, `client_check_is_not_activity`

Controls: drop the quiet conjunct; admit `Append` under Custody; guard identical retries;
allow a tenure change at an equal epoch; let a `Check` from a non-holder reset `touched`.

`stream_repair/laws.rs` (new area with `area.json`, `laws.rs`, `proof.rs`, controls):
R1–R8 as `ensures` on `decide` and `due`, plus `one_quiet_member_cannot_seal` (n = 3).
Controls: `seal-before-spare`; `seal-at-max` (no `+1`); `silent-is-quiet`; `ignore-learners`;
`reseal-on-fenced`; `fresh-epoch-on-unavailable`; `quorum-off-by-one` (`|Q| ≥ f`; note that
`2·|Q| ≥ n` is not a valid control for odd `n`); `notfound-not-lost`; `retired-not-lost`;
`domain-blind-spare`.

`stream_proposer`: `advance_decreases` per machine; control: a sync-chunk path that consumes
no link. `stream_writer`: `reports_active` mirrors `reports_fenced`; control: one `Active` with
a grant pending reports `Active`.

### 4.3 Verus-to-Lean links (`verification/link/specs.json`, `Equivalences.lean`)

| Rust spec | Lean definition |
| --- | --- |
| `keeper/rules.rs::decide_seal` | `Takeover.Tenure.PromiseAllowed` (`link_promise`; supersedes `link_may_seal`, `Equivalences.lean:60`, which stays for `may_seal`) |
| `guard_admits` | `Takeover.Tenure.GuardAdmits` |
| `tenure_admits` | `Takeover.Tenure.TenureAdmits` |
| `role_allows` | `Takeover.Tenure.RoleAllows` |
| `is_activity` | `Takeover.Clock.IsActivity` |
| `reports_active` | `Takeover.Tenure.ReportsActive` |
| `placement::due` | `Takeover.Decide.due` |
| `repair::decide::decide` | `Takeover.Decide.decide` |
| proposer measure | `Liveness.Machine.μ` |

`Tenure`, `MemberStatus`, `SealOutcome` and `Decision` are the first enum-valued stream specs;
they need projections in `link/mappings.py` and `Bridge.lean`. If the translator cannot emit
`decide` whole, split it into one scalar spec per arm (`decide_seals`, `decide_retries`,
`decide_reports`), each linked. That changes no law. Each link has one control per side.

---

## 5. Evidence besides proofs

**Seeded simulation** (`src/stream/keeper/simulation/repair.rs`, `reconfigure.rs`), each a test:
1. **Race** (F1): the writer commits once between the repairer's probe and its seal. Today
   fenced; after: `Active`, no fence.
2. **Duel** (F2): an RTDB-style Writer seal lands while the repairer seals. After: `Active`,
   no second seal.
3. **Two repairers** fence a parked stream at most once per `quiet_ms`.
4. **Gap sweep:** a writer committing at `g ∈ {Q/4, Q/2, 2Q}`: zero custody fences for the
   first two (L4), at most one per move for the third.
5. **No spare:** the chain length is unchanged across 10 passes (L8).
6. **Quarantined copy** on a reachable keeper, **retired** member, **re-keyed** member: moved
   on a parked stream (R7).
7. **Custody append/trim/end** are refused (K4).
8. **Staged restore:** a holder that only confirms (`Check { epoch }`) for `2Q` is not fenced (K3).
9. **Restart** between an accept and a custody promise: the keeper refuses (A-mono, K1).
10. **Custody then RTDB re-take:** the Writer seal succeeds at once and the writer completes the
    move (C2, L5).

**Trace replay** (`lean/run_stream_traces.py`, `check_stream_trace.lean`): record per keeper
effect `(stream, tenure, class, idle_ms at decision, touched before/after)` and replay against
`StepG`, checking K1, K2, K4, K6. Record repairer `(Observation, Decision)` pairs and require
equality with Lean `Takeover.Decide.decide`.

**TLC** (`verification/119-stream-journal`): scenario `custody` with bounded per-keeper clocks,
a writer (with and without fairness), an RTDB-like candidate obeying O-R1, two repairers, one
lost and one quarantined member. Invariants `CustodyFencesOnlyQuiet`, `CustodyConfined`,
`NoFencedCommitted` (existing), `ChainBound`; liveness `<>Restored` under `WF` on keeper steps
and repairer passes (the first `WF_` in the model).

**Negative controls** (each must fail its named law):

| Control | Mutation | Must fail |
| --- | --- | --- |
| `no-guard` | `guard_admits` returns true | K1 replay, Verus `custody_grant_implies_quiet`, sim 1, TLC `CustodyFencesOnlyQuiet` |
| `grant-not-activity` | a promise does not reset `touched` | K2 replay, sim 3 |
| `restart-keeps-touched` | restart restores a past `touched` | K1 replay with restart, sim 9 |
| `guard-identical` | guard applies to identical retries | K6, sim with lost replies wedges |
| `custody-append` | Custody admits a record | K4, Verus, sim 7, TLC `CustodyConfined` |
| `confirm-not-activity` | holder `Check` does not reset `touched` | K3, sim 8 |
| `repair-escalates` | re-add reseal on `Fenced` | R6, sim 2, TLC |
| `fresh-on-unavailable` | fresh epoch on `Unavailable` | R6 |
| `seal-before-spare` | spare check after seal | R3, sim 5, TLC `ChainBound` |
| `quorum-off-by-one` | `|Q| ≥ f` | R4, Verus `one_quiet_member_cannot_seal` |
| `silent-is-quiet` | non-answer counted as quiet | R4 |
| `notfound-not-lost` | `NotFound` maps to `Healthy` | R7, sim 6 |
| `due-early` | `Silent` below `lane_timeout` is due | R7 |
| `stale-forever` | proposer re-issues a stale slot | L1 `decreases` |
| `no-fairness` | drop `WF` | TLC `<>Restored` fails |
| `drop-rate` | drop `ρ` from L4's hypothesis | L4 does not close (documented counter-run `example`) |

---

## 6. Implementation steps (ordered; one owner per file set; gates)

Every gate includes: no workspace `cargo fmt` (format changed files only); `#print axioms`
standard only (`propext`, `Classical.choice`, `Quot.sound`); no `sorry`.

| # | Step | Files owned | Gate |
| --- | --- | --- | --- |
| T0 | Spec text | `verification/target-journal.md` §5.2, §5.4 last line, §5.6, §7 (`Seal`, `Check`, `List`, `Active`), §10.1, §11.1, §17 D5/D10, §18; `verification/kernel/00-guarantees.md` G9, G13, G14.3, §1 (A-mono, A-sync ρ) | Owner approves OD-T1…T12. No text says "may fence a quiet live writer" without the guard. |
| T1 | Lean safety | `lean/Logkeeper/Takeover/{Tenure,Clock,Guard}.lean`, `StreamIO.lean` (promise conjuncts), `Logkeeper.lean` (imports) | K0–K8 proved; K0 against `StreamJournal.Step`; counter-`example`s for `no-guard`, `grant-not-activity`, `restart-keeps-touched`. |
| T2 | Lean decisions | `lean/Logkeeper/Takeover/Decide.lean` | R1–R8 proved, generic in `n`. |
| T3 | Keeper rule, wire, ACL | `src/stream/wire.rs`, `src/stream/codec.rs`, `src/stream/keeper/{rules,state,mod}.rs`, keeper WAL promise encoding, `src/stream/transport.rs` (`repairers`), `verification/verus/stream_keeper/*`, `check_journal_wire.py` tables; delete keeper `SealPolicy` and `testing/cluster.rs:508` use | Verus `stream_keeper` green with new laws and controls failing; keeper tests incl. "grant resets touched", "holder check resets touched", "client check does not"; wire check passes. |
| T4 | Genesis field | history crate `StreamGenesis` (`quiet_ms`, `QUIET_MIN_MS`), `Writer::genesis()` | Coordinate with boundary 1. Genesis round-trip and verifier rejection below minimum. |
| T5 | Pure decisions | `src/stream/placement.rs` (`due`), `src/stream/repair/decide.rs`, `verification/verus/stream_repair/*` | Area green; `min_verified_functions` set; all R controls fail. |
| T6 | Writer and proposer | `src/stream/proposer/recovery.rs` (tenure, `μ`), `src/stream/writer/{mod,decision,reconfigure}.rs` (`reports_active`; `watch` calls `placement::due`; delete writer `SealPolicy`), `verification/verus/{stream_writer,stream_proposer}/*` | Areas green; writer tests: `Active` majority, mixed refusals → `Unavailable`, identical retry. |
| T7 | Links | `verification/link/{specs.json,Equivalences.lean,mappings.py,Bridge.lean,controls.json,inventory.md}` | `verification/link/run.py` green for the nine links of 4.3, each control failing. |
| T8 | Repairer shell | `src/stream/repair.rs`, `src/stream/repair/{daemon,custodian,tests}.rs`; `List` quarantined flag in `src/stream/keeper/mod.rs` | Deletes `ATTEMPTS`, `promised`, `gone`, `idleness`, `repair_stream`, all restore code, `Damaged`/`Restore` handlers and wire tags. Sim scenarios 1–10 over ≥ 256 seeds; `(Observation, Decision)` replay equals Lean. |
| T9 | Simulation | `src/stream/keeper/simulation/{repair,reconfigure}.rs` | Drives `decide` + shell, not `repair_stream`; scenarios 1–10 present. |
| T10 | Contract | `contract/src/lib.rs` (`Fenced { current, tenure }`, `View.tenure`), conformance | `journal_contract::conformance` passes; `View` coordinated with the G5 boundary. |
| T11 | Lean liveness | `lean/Logkeeper/Liveness/{PartialSync,Machine,Progress,Restore,Consumer}.lean` | L1–L8, C1–C3 proved; `μ` linked (T7). |
| T12 | TLC | `verification/119-stream-journal/{StreamJournal.tla,run.py,EXPECTED.md}` | `custody` passes; each TLC control fails its named property. |
| T13 | Trace replay | `verification/lean/{run_stream_traces.py,check_stream_trace.lean}` | All seeds replay; replay controls fail. |
| T14 | FI | `verification/formal-inventory.md` | Rows for G9-tenure, G13, G14 with artefacts; "Not covered" loses the repairer line; Verus area count corrected (GL §6). |
| T15 | RTDB handoff (RTDB repo, separate owner, not this wave) | RM `note_competing_seal`, `writer_attempt`, startup check; RD §2.2 A7 row, §4.2 Failures, §4.10 | OD-T11 accepted; an RTDB DST case: a custody move on a parked database, then activation, takes no competing-seal wait and one seal round trip. |

Dependencies: T0 first. T1 → T2. T3 ∥ T5 after T1/T2 respectively. T4 independent. T6 after T3.
T7 after T1, T2, T3, T5, T6. T8 after T3, T5, T6. T9 with T8. T10 after T3. T11 after T1, T2.
T12, T13 after T8. T14 last.

---

## 7. Owner decisions

Each changes an existing product guarantee, contract or spec text.

**OD-T1. Keeper-enforced quiet guard and a Custody tenure** (restates D10, A7's fence half,
TJ §5.4 last line, §5.6, and GL G14.3 per 1.1).
- (a) Status quo: probe then seal; G14.3 is false under F1 and F2.
- (b) Repairer-only fix (M: two samples, no reseal). Narrows F1, does not close it; K1 is not provable.
- (c) Keeper guard, no tenure confinement or exposure.
- (d) Keeper guard plus a Custody tenure confined to links and exposed to consumers.
**Recommend (d).** It is the only option under which G14.3 as written is a theorem, it closes
F1, F2, F5, and it gives RTDB C2. It is not a lease: nothing is granted that expires.

**OD-T2. Where `QUIET` lives.**
- (a) Repairer config (today). (b) Per-keeper config. (c) A field of each stream's genesis.
- (d) A certified journal-stream parameter.
**Recommend (c).** Every member enforces one value; the repairer reads it from the verified
authority; the consumer chooses and checks it (O-R3). (d) is not keeper-enforceable: keepers
hold no anchor (`keeper/state.rs:770-771`). Same placement logic as GL OD-9(b).

**OD-T3. Bind tenure to identity class** (replaces `SealPolicy`; G9).
- (a) Any `writers` identity may open either tenure. (b) Keeper config gains `repairers`, which
  may open only Custody; `writers` only Writer.
**Recommend (b).** K1 and L4 then hold even for a misconfigured repairer.

**OD-T4. Expose the tenure** (`JournalError::Fenced { current, tenure }`, `View.tenure`;
changes `contract/src/lib.rs:167` and the GL G5 `View`).
**Recommend yes.** Without it RTDB must keep a full-lease wait after every repair (F7).

**OD-T5. Holder confirmation counts as activity.** A `Check { epoch }` from the promised
identity at the promised epoch resets the volatile `touched`.
- (a) No; RTDB's staged restore must append. (b) Yes.
**Recommend (b).** (a) is not available: the staged-restore writer requires `head == Lsn(1)`
(RM:719-720). K1 restates as K3 with an unchanged proof.

**OD-T6. Assumptions.** Add A-mono (K1, K2) and the rate bound `ρ` to A-sync (G13, G14 only).
**Recommend yes.** Both are weaker than A-clock, and G14 already relies on them implicitly.

**OD-T7. Repairer scope per (stream, member)** (restates TJ §5.6 step 1 and D5): unreachable,
`NotFound` (wiped or quarantined), retired, re-keyed (rotate).
**Recommend yes.** GL G14 lists these causes; the endgame §4.10 promises it; F4 shows the gap.

**OD-T8. Delete "Run one repairer"** (TJ §5.6). **Recommend yes**, by K2 and R6.

**OD-T9. `Seal` link body is `{ epoch, tenure }`** (GL row 18). Identity and proposal leave
the link (keepers keep them in the promise); the tenure bit stays.
**Recommend yes.** K4 becomes verifiable from the chain by any third party.

**OD-T10. Liveness assurance level.**
- (a) TLC fairness only. (b) Lean bounded-response proofs L1–L8, C1–C3, with TLC as a cross-check.
**Recommend (b)**, per the owner's method.

**OD-T11. RTDB changes** (RTDB owner; not this wave):
1. Skip `note_competing_seal` when `Fenced.tenure = Custody`.
2. Seed `writer_attempt` from `View.epoch` rather than `state().epoch` (saves one `Fenced`
   round trip after any foreign seal).
3. Build genesis with `quiet_ms` satisfying O-R2, and check it at start.
4. Restate RD §2.2 row A7, §4.2 "Failures" bullet 3, §4.10 and the DST text at line 1467.
**Recommend all four.** None changes RTDB's lease rule.

**OD-T12. Parameter floor.** `QUIET_MIN_MS` (proposed 10 s) enforced by `create` and by
verifiers, and the daemon refuses `lane_timeout ≥ quiet_ms / 4`.
**Recommend yes.** It keeps L4's margin and G14.1's priority over custody (a live writer always
moves a member before the guard could open).

Not owner decisions (bug fixes against guarantees already stated): F1, F2, F3, F5, and
`Unavailable` handled by `RetrySame` instead of a fresh epoch.
