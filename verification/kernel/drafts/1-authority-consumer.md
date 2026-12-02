# Step 1 draft: stream authority (seal, recover, reconfigure), consumer-first lens

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d` (read-only at
`/Users/sachaichbiah/code/lk-kernel-design`). RTDB `origin/main`. Citations:
- **RTDB §n** means `dev/doc/rtdb-multi-writer-driven.md` on RTDB `origin/main`.
- **TJ §n** means `verification/target-journal.md`.
- **FI** means `verification/formal-inventory.md`.
- **Gn** refers to the converged list in `verification/kernel/00-guarantees.md`.
- **ODn** are the converged owner decisions. Decisions this draft adds are **OD-A1 … OD-A7**.

Method: I start from every RTDB call site that touches authority. From those I derive what
RTDB actually needs from seal, fencing, recovery and membership. I then cut the kernel down
to the primitives those needs force. I checked each claim about the code in the files
cited. I built nothing.

---

## 0. What RTDB actually does with authority

### 0.1 Call sites (RTDB `origin/main`, outside `crates/journal-logkeeper`)

| # | Site | What RTDB does | What it relies on |
| --- | --- | --- | --- |
| R1 | `db/src/multi.rs:681-712` (`writer_attempt`, `seal_attempt`) | Takeover: `seal(max(seen, competing)+1)`. On `Fenced { current }` it records `competing_seal = current` and stays a follower. | `current` is a real promised epoch that is at least the one that fenced it (otherwise RTDB re-seals too low, or waits for a lease that does not exist). |
| R2 | `db/src/multi.rs:600-626` (handoff fence) | Seals `fence.epoch + 1` and **requires `head == cut.through`** of a certified cut, else `Corrupted`. | Seal returns exactly the committed head. It invents no entries, and it adopts no phantom tail when the prior writer issued nothing past the cut. |
| R3 | `db/src/multi.rs:664` (staged restore) | `seal(verified_epoch + 1)` must return `Lsn(1)`. | Same exactness as R2. |
| R4 | `db/src/multi/pipeline.rs:1728-1745` (`recover_writer`) | After an `Unavailable` append, it **re-seals its own current epoch**. It then requires `head >= acknowledged`, else `journal_head_regressed`. | A same-proposal re-seal is idempotent: it does not fence itself and it covers every `Ok` it got. |
| R5 | `db/src/journal.rs:296-333` (`commission`) | Racing commissioners each call `seal(1)`. "The loser is fenced and finds the winner's record". `Ok(h>0)` means someone already won. | Equal-epoch exclusivity across *different processes*: one proposal per epoch. A seal that fails may still have fenced others. |
| R6 | RTDB §4.6 `ActivationAuthority::change` | `seal(e)`, then require `sealed_head == h`, then `append(e, h+1)`. | The seal fences, its head is exact, and the append is conditional (A1'/A2'). |
| R7 | `db/src/multi/read_fence.rs:20-50` → `confirm_writer_head(epoch)` | The writer confirms it still holds `epoch` on a fresh quorum. "A higher seal fences the old writer even when both epochs have the same committed LSN" (RTDB §4.5). | Writer confirmation detects a higher *promise*, not only new entries (G5, using this boundary's promise state). |
| R8 | `server/src/multi/activation/recovery.rs:1275` → `close_at(stream, head, floor)` | Lossless source cut: "certifies the final readable cut and rejects every later append" (RTDB §4.2). | A terminal link at an exact cut, under a fence. |
| R9 | `db/src/multi.rs:1700-1708` → `release_finished_writer` | Drops the client-side proposer after `WriterRelease`. | Nothing protocol-level: a client-local hint. |
| R10 | RTDB §4.10 | "RTDB observes no moves, except a possible `Fenced` when the repairer seals a quiet stream". | Reconfiguration is invisible to the epoch holder: same positions (A1), no `Fenced`, no extra `Unavailable`. |

RTDB **never** calls `Writer::reconfigure`, `reconfigure_lost`, `rebalance`, `enroll`,
`retire`, or `verified_authority`. I checked with `git grep` over RTDB `origin/main` `rust/`:
the only hits for `retire(` are in the KMS crate. Membership is a journal-internal concern.
It exists only to deliver G4 and G14.

### 0.2 What RTDB needs that is under-specified today

The whole contract text for seal is one line: "Fences every append under a lower epoch and
returns the head" (`contract/src/lib.rs:205`). RTDB relies on five more properties.

- **U1. Same-proposal re-seal** (R4). Nothing states it. The code supports it through the
  `active.epoch == epoch` branch in `writer/mod.rs:300-309`.
- **U2. Meaning of `Fenced { current }`** (R1, R7). RTDB turns `current` into a competing
  lease. The code computes it in four places (`writer/mod.rs:382`, `627-683` `authority`,
  `954-967` `current_fence`, `proposer/recovery.rs:102` `refused`), and no law relates them.
- **U3. Seal exactness, or "no invention"** (R2, R3, R6). G2.1 gives a lower bound (`h`
  covers every ack) but no upper bound. RTDB's handoff check fails closed on any surplus.
  The upper bound is the Lean `StreamWriter.Origins` fact (`lean/Logkeeper/StreamWriter.lean:18-104`),
  which no guarantee states.
- **U4. Three seal outcomes** (R5). An `Unavailable` seal may have fenced lower epochs, and
  it may even have committed its own `Seal` link. A `Fenced` seal sent no accept, so it
  committed nothing. Neither fact is stated.
- **U5. Transparency of reconfiguration** (R10). G14.1 says "no fence and no new epoch".
  RTDB needs the stronger form: "no outcome of the holder's appends changes because of a
  move". The code claims this in the doc comment of `Writer::reconfigure`
  (`writer/reconfigure.rs:183-190`), and nothing proves it (FI "Not covered").
- **U6. Abandon by a non-holder under `End`** (RTDB §4.4 "Abandon"). Under OD-4 an end
  needs an epoch. The broker must learn the current epoch before it seals. G5's
  `View.epoch` provides it, so the end-by-a-non-holder sequence must be documented.

### 0.3 What the journal provides here that RTDB never relies on

| Mechanism | Where | Why RTDB does not need it |
| --- | --- | --- |
| `SealPolicy` | `writer/mod.rs:65`, keeper `mod.rs:70` | "No policy ships" (TJ §10.1). RTDB has no use. |
| `Close` floor freeze; `CloseSelection` inside the seal election | `writer/mod.rs:86-102`, `391-441`; `proposer/recovery.rs:256-310` | RTDB W5 already owns floor preservation. Exact-cut selection is expressible as `seal` → compare → `end` (section 2.4). |
| Epoch-free `delete` (seals `promised+1`) | `writer/mod.rs:913-943` | It fences a live writer with an epoch RTDB never chose (C U6). Abandon works under an epoch. |
| `Writer::rebalance` (healthy load moves) | `writer/reconfigure.rs:198-272`, `placement.rs:108` | It has no non-test caller (`git grep '\.rebalance('` hits only `writer/tests/reconfigure.rs`). No guarantee needs it. |
| `identity` in the `Seal` link body | TJ §4.3 kind 1 | RTDB reads only the epoch, through `verified_writer_epoch`. |
| Admission *signature* in `Reconfigure` | `writer/reconfigure.rs:762-890` (`barrier`, `probe`) | Durability needs the joiner's ack of the assigned tail, not a signature (converged item 16). |
| `Enroll`/`Retire` as link kinds, `journal_link` | `writer/reconfigure.rs:334-398` | They become journal-stream records (converged item 19). |
| Bookmark and replay inside recovery ranking and Sync | `proposer/recovery.rs:186-214`, `571-576`, `855-878` | OD-6 deletes them. |
| Timed entries inside SyncLane and fetch | `proposer/recovery.rs:571-575`, `609-618`; `writer/recovery.rs:247-262` | OD-1 deletes them. |

---

## 1. Guarantees this boundary delivers, and its assumptions

| G | Part delivered here | Consumer need |
| --- | --- | --- |
| **G1** | All of it, across seals, recoveries and reconfigurations. Links are entries and take no LSN. | R2, R3, R6; RTDB I2/I3; `journal-regressed` (R4) |
| **G2** | All five parts, plus two new parts this draft states: **G2.6** same-proposal re-seal (U1) and **G2.7** the meaning of `Fenced.current` (U2). | R1, R4, R5, R6, R7 |
| **G3** | Only its authority clauses: commit only under the caller's sealed `(epoch, proposal)`; `Fenced` is a definite refusal. The batch outcome and the retry rules stay with the append boundary. | R6, A3 |
| **G4** | The admission rule ("a joiner holds the full prefix before its link takes effect") and keeper enforcement of the domain rule at `Reconfigure` acceptance (OD-3). | R-G1, `require_protected_journal` |
| **G8** | `End` as a link entry under a sealed epoch. After it, no record and no epoch extends the stream. | R8, U6 |
| **G9** | The seal and accept checks: the transport supplies the identity, and a proposer follows only verified links. | RTDB §4.4 attester |
| **G13** | Parts 2 and 5: seal is obstruction-free, and the seal and reconfigure machines terminate. | R5, R-G7 |
| **G14** | Part 1, safety half only: a holder's own move never fences it and never changes an append outcome (U5). The timing half belongs to the repair boundary. | R10 |
| *new* **G2.8** | Seal exactness (U3): every entry the seal adopts was issued by some lower-epoch proposal. Corollary: when nothing was issued past a committed cut `S`, the seal returns `|S|`. | R2, R3 |

**Interface to G10.** This boundary exports one predicate, `Committed s C`, and one lemma
that the attestation layer uses: a keeper signs only facts inside `Committed`. G10 then
needs nothing else from here.

**Assumptions** (from section 1 of `00-guarantees.md`):
- Safety laws use **A-crash, A-store, A-writers** only, with no keys and no clocks.
- G4's corollary adds **A-loss(f)** and **A-domain**.
- G13 parts 2 and 5 add **A-sync**.
- A-writers matters in exactly one place: a keeper trusts a proposer's commit cut, because
  the proposer computed it from quorum acks. Section 3 states this as the hypothesis
  `HonestCommit`.

---

## 2. The minimal kernel

### 2.1 State

The **entry sequence** is the single object of the kernel:

```
Entry      = Record(Bytes) | Link(Link)
Link       = { epoch: Epoch, kind: LinkKind }          // index, at and previous are derived from position
LinkKind   = Seal { proposal: u128 }                     // identity dropped (OD-A6)
           | Reconfigure { slot: u16, member: Member }   // no admission signature (converged #16)
           | End { size: Lsn }                           // replaces Close and Delete (OD-4)
Proposal   = (epoch: Epoch, nonce: u128)                 // nonce = today's `Io.proposal`, bound to the transport identity
Ensemble   = Vec<Member>, n = 2f+1, fixed per stream in its genesis (OD-2)
gov(h, i)  = ensemble named by the genesis and by the Reconfigure links in h[..i]
```

Two facts make the kernel smaller than the code:
- **Cuts are entry counts.** Today a cut is the pair `(head, chain_head)`, checked by
  `publication_cut` (`keeper/chain.rs:45-56`). The pair names an entry boundary exactly
  when that predicate holds. The kernel uses one number `c`, and the wire keeps the pair.
  The link lemma `cut_pair_iff_entry_count` connects them.
- **Rank is `(synced, |entries|)`.** Within one epoch every keeper holds a prefix of one
  order (TJ §3.1), so lexicographic `(tail, chain_tail)` equals entry-count order.
  `StreamReconfiguration.length_eq_tail_add_chainTail` and `rank_is_prefix_order`
  (`lean/Logkeeper/StreamReconfiguration.lean:56,85`) already prove the ingredients. Rust
  keeps the triple. The link lemma `outranks_iff_entry_rank` proves the two agree under the
  same-epoch prefix invariant.

**Keeper per-stream authority state** (the projection the laws use):

```
KeeperAuth {
  promise:   Option<Proposal>,   // durable before any reply
  synced:    Option<Epoch>,      // epoch whose seed this keeper adopted
  accepted:  Vec<Entry>,         // accepted entry sequence
  committed: usize,              // committed cut, committed <= accepted.len()
  member:    Member | Learner | Departed,
}
```

Floor, leaves, certificates, quota and `idle_ms` are not part of it. They belong to G6, G10,
OD-9 and G14.

### 2.2 Keeper primitives

There are three authority requests. Each is a total, pure decision followed by a durable
effect.

```rust
// src/stream/kernel/keeper.rs  (pure; Verus-verified; no I/O, no tokio)
pub fn decide(view: &AuthView, req: &AuthRequest) -> AuthDecision;

pub enum AuthRequest<'a> {
    /// Promise p. `known` is the proposer's committed chain head.
    Promise { p: Proposal, known: LinkIndex },
    /// Under promise p, make `accepted` = proposal-sequence `v` (sent as a delta from
    /// `base`, an entry index at or below this keeper's committed cut), and raise
    /// `committed` to `commit`. Today's Sync (synced < p.epoch) and Append
    /// (synced == p.epoch) are its two cases. An empty delta is today's publication.
    Accept { p: Proposal, base: EntryIndex, delta: &'a [EntryView], commit: EntryIndex,
             complete: bool, identical_overlap: bool },
    /// Promise and accepted/committed counts: today's `Check`.
    Observe,
}
pub enum AuthDecision { Promised, Accepted { tail: EntryIndex }, Persist,
                        Fenced { promised: Proposal }, Stale, Ended { size: Lsn },
                        Conflict { committed: EntryIndex }, NotSynced }
```

**Rules** (these are the laws K1–K5 in section 3):
- **Promise.** Accept `p` iff `promise = None`, or `promise.epoch < p.epoch`, or
  `promise = p`. Otherwise reply `Fenced { promise }`. If the committed prefix ends in
  `End`, reply `Ended`.
- **Accept.** All of these must hold:
  - `promise = Some(p)`, comparing both epoch *and* nonce (OD-A3);
  - the delta never rewrites `accepted[..committed]`;
  - if `synced = p.epoch`, the delta only extends `accepted` (the overlap must be
    identical);
  - no entry follows a committed or accepted `End`;
  - each new `Reconfigure` changes exactly one slot, yields `n` distinct members, and keeps
    the domain rule (no domain holds more than `f` members; OD-3);
  - a chunked delta stages its entries, and only `complete` makes them visible (Lean models
    this as one atomic accept).

  Then `accepted := base-prefix ++ delta`, `synced := p.epoch`, and
  `committed := max(committed, commit)` with `commit <= accepted.len()`.
- **Learner.** A learner accepts promises and accepts like a member. The proposer does not
  count it until the link that names it.

This merges today's Seal, Sync, Append and Check arms of `keeper/rules.rs:380-560`. The
bookmark, replay, `MarkReplay` and `Delete` arms are deleted.

### 2.3 Proposer primitives (writer side, sans-IO)

There are three machines. All implement the existing `Operation` trait
(`proposer/mod.rs:74-79`), generalized from `[_; 3]` and `Slot::{First, Second, Third}` to
an `n`-member ensemble with `Effects::Broadcast(Vec<Send>)`.

```rust
// src/stream/proposer/seal.rs  — ONE machine for election + learning links + named-ensemble
// promises + adopt-sync + publication. Replaces Election, Recovery, SyncLane
// (proposer/recovery.rs) and the async loop in writer/recovery.rs:21-71, 77-219.
pub struct SealOp { stream: StreamId, known: KnownChain, p: Proposal, phase: SealPhase }
impl Operation for SealOp { type Output = SealOutcome; /* advance(event, elapsed) -> Effects */ }
pub enum SealOutcome {
    Sealed { seed: Seed, head: Lsn, ensemble: Ensemble },   // Seal link committed
    Fenced { current: Epoch },                               // definite; no Accept was sent
    Stale { links: Vec<CertifiedLink> },                     // liveness only (see K-stale)
    Ended { size: Lsn },
    Unavailable,                                              // may have fenced; may have committed
}
// Pure cores, Verus-verified:
fn rank(v: &View) -> (Option<Epoch>, u64 /*entries*/);
fn choose(views: &[(KeeperId, View)]) -> Option<usize>;          // argmax rank
fn named(known: &Ensemble, links: &[LinkView]) -> Vec<Ensemble>;  // gov after `known`
fn quorate(named: &[Ensemble], promised: &[KeeperId]) -> bool;    // majority of EACH
fn seed(chosen: &View, p: Proposal) -> SeedPlan;                  // chosen ++ Seal(p), or reuse if synced == p.epoch
fn seal_refusal(failures: &[Refusal], p: Proposal) -> SealOutcome;// G2.7

// src/stream/proposer/holder.rs — today's proposer/append.rs `State`, renamed and generalized.
pub struct Holder { p: Proposal, seed: usize, issued: Vec<EntryMeta>, acks: AckTable }
fn committed(&self) -> EntryIndex;          // per-entry gov majority; a Reconfigure needs BOTH
fn may_link(&self, learner: KeeperId) -> bool;  // barrier: learner acked the assigned tail
fn report(&self, at: Lsn) -> Option<Outcome>;   // Fenced rule (generalized reports_fenced)

// src/stream/proposer/reconfigure.rs — ReconfigureOp: join -> catch-up -> barrier -> link -> settle,
// sans-IO over Holder events. Replaces the async control flow in writer/reconfigure.rs:541-890.
// Today's file of that name (CatchUp chunking) stays as its copy sub-step.
```

**Contract verbs this boundary serves:**
- `seal(s, e) -> Lsn`, with the stated ternary outcome (OD-A1);
- `end(s, e, at) -> Lsn`, which replaces `delete` and `close_at` (OD-4, OD-A2). It is a
  conditional link append: it commits `End { size: at - 1 }` only if `head + 1 = at`
  under the caller's sealed epoch, otherwise `Conflict { head }`;
- `confirm_writer_head`, which becomes `head(Linearizable)` with writer confirmation (G5,
  OD-5). This boundary supplies the `promise` it reads.

`reconfigure(slot, spare)` is **not** a contract verb. It is a holder-internal operation,
called by the holder's lane watch and by the repairer after it seals.

### 2.4 Deleted, merged or moved out (this boundary)

| # | Today | Verdict | Replacement or destination |
| --- | --- | --- | --- |
| a | `SealPolicy` (`writer/mod.rs:65`, `213-216`, `819-822`; keeper `mod.rs:70`) | **Delete** | Transport authorization (G9). |
| b | `Close` link; `CloseSelection`, `close`, `close_at`, `close_selected` (`writer/mod.rs:86-102`, `391-441`); `Recovery::adopt(close)` and the closed-floor re-selection (`proposer/recovery.rs:256-310`); `is_closed` (`proposer/recovery.rs:312`) | **Fold** into `End` | RTDB R8 becomes `h = seal(e)`, check `h == cut.through` and the floor from `View`, then `end(s, e, h+1)`. RTDB now picks the epoch, which matches W4 ("an epoch fence that depends on grant drain follows its verified completion"). Today `close_selected` seals `promised+1` internally (`writer/mod.rs:420-426`). OD-A2. |
| c | `Delete` link and the epoch-free `delete_stream` (`writer/mod.rs:913-943`); `refusal`'s "one `Deleted` is definite" (`proposer/mod.rs:241-245`) | **Fold** into `End` + trim | Abandon (U6): read `View.epoch`, `seal(epoch+1)`, `end`, `trim`. One `Ended` reply from a keeper whose *committed* prefix ends in `End` is definite. |
| d | Bookmark and replay in `Recovery::choose`, `SyncLane`, `floor_request`, `Retained` (`proposer/recovery.rs:186-214`, `539-547`, `855-878`) | **Delete** (OD-6) | — |
| e | Timed entries in `SyncLane::sync`, `fetched`, `single_record`, `fetch_run` | **Delete** (OD-1) | Uniform records. |
| f | `writer/recovery.rs::choose`, `adopted` and `uncommitted` (the async election loop, link learning and named-ensemble re-promise) | **Merge** into `SealOp` | The loop's I/O becomes `Send` effects, so the whole seal is one machine (closes the FI "Not covered" gap for seal). |
| g | `Election`, `Recovery`, `SyncLane` as three machines | **Merge** into `SealOp` | — |
| h | `Writer::rebalance`, `HealthyMove`, the `planned` path in `change`, `placement::rebalance` | **Delete** (OD-A4) | Genesis rendezvous spreads load. If skew ever matters, an ops policy calls the same `reconfigure`. |
| i | Admission signature: `Statement::Admission`, `probe`, `admissions` map (`writer/reconfigure.rs:758-890`), `may_admit` (`keeper/chain.rs:93`) | **Delete the signature, keep the ack** | `Holder::may_link`: the learner's lane ack covers the assigned tail. Lean already proves `two_copies_after_change` from holds, not signatures (`StreamReconfiguration.lean:383`). |
| j | `Enroll`/`Retire` links, `Writer::enroll/retire`, `journal_link` | **Move** to journal-stream records | Converged item 19. |
| k | `identity` in the `Seal` link body | **Delete** (OD-A6) | Keep `proposal: u128`. |
| l | Keeper mutation guard by `(epoch, identity)` only (`keeper/rules.rs:364-369`; wire `Append`/`Sync`/`Trim` carry no proposal, `wire.rs:122-150`) | **Strengthen** (OD-A3) | Every mutating request carries `proposal`, and the keeper compares the full `Proposal`. |
| m | `release_finished_writer` (`writer/mod.rs:240-270`) | **Layer** (shell) | Client-local, not a law. |
| n | Fence-learning code spread over the shell (`authority`, `current_fence`, `Io::promised`, `writer/mod.rs:627-683`, `954-995`) | **Merge** into one pure `fence_from_observations(views, p) -> Option<Fenced>` | One G2.7 law instead of four ad-hoc rules. |
| o | `Stale { links }` refusal, `stale()` (`keeper/chain.rs:103-107`), `Stream::learn` (`writer/mod.rs:723-747`) | **Keep, outside the safety kernel** | Section 3 shows T1–T3 hold without it (K-stale). It is a liveness shortcut for following a moved stream (G13). |
| p | `[KeeperId; 3]`, `Slot`, `QUORUM = 2`, `seal_quorum(a, b, c)`, `committed_across(6 bools)` (`writer/decision.rs`, `proposer/mod.rs:23-33`) | **Generalize** (OD-2) | `quorum(n) = n/2 + 1` over `Ensemble`. |
| q | `Lean Kernel.lean`, `StreamReplacement.lean` | **Delete** | Converged items 24 and 25. |

**What remains of this boundary's code:** the three keeper rules, the three proposer
machines, and one shell. Roughly:
- `proposer/recovery.rs` (949 lines), `writer/recovery.rs` (279) and the decision half of
  `writer/reconfigure.rs` (1032) collapse into `seal.rs` and `reconfigure.rs` (sans-IO),
  plus a shell under 200 lines;
- `writer/opening.rs` (575) leaves with OD-7.

---

## 3. Core laws (Lean-ready) and the Lean model

### 3.1 Model

The model is generic in `n` and has links as entries. All names live under
`Logkeeper.Kernel`.

```lean
-- Kernel/Entry.lean
structure Proposal where epoch : Nat; nonce : Nat  deriving DecidableEq
inductive LinkKind (M : Type) | seal (p : Proposal) | reconfigure (slot : Nat) (m : M) | «end» (size : Nat)
structure Link (M : Type) where epoch : Nat; kind : LinkKind M
inductive Entry (R M : Type) | record (r : R) | link (l : Link M)
def gov (genesis : List M) (h : List (Entry R M)) (i : Nat) : List M      -- ensemble governing entry i
def Majority (E : List K) (S : K → Prop) : Prop := 2 * (E.filter S).length > E.length
def lsnOf (h) (i) : Nat := ((h.take i).filterMap Entry.record?).length     -- links take no LSN

-- Kernel/Keeper.lean
structure Keeper (R M) where
  promise : Option Proposal; synced : Option Nat
  accepted : List (Entry R M); committed : Nat; role : Role
inductive Req (R M) | promise (p : Proposal) (known : Nat)
  | accept (p : Proposal) (v : List (Entry R M)) (commit : Nat) | observe
def Keeper.step : Keeper R M → Req R M → Keeper R M × Reply   -- TOTAL; the guards of §2.2

-- Kernel/System.lean
structure Sys (R M) where
  keepers : K → Keeper R M
  issued  : Proposal → List (Entry R M)    -- each proposer's issued sequence (ghost)
  elected : Proposal → Option (Election R M)  -- promises held, views seen, chosen
  net     : Multiset (Msg R M)             -- loss, duplication, reorder (A-crash)
inductive Next : Sys → Sys → Prop
  | deliver (k req) | elect (p ...) | issue (p e) | link (p l) | commitCut (p c)
  | crash (k) | restart (k)                  -- durable state survives (A-store)
def Reachable := Relation.ReflTransGen Next init
def Chosen (s : Sys) (C : List Entry) : Prop :=
  ∀ i < C.length, ∃ e, (MajorityAt s (gov g C i) e (C.take (i+1))) ∧
     (isReconfigure C[i] → MajorityAt s (gov g C (i+1)) e (C.take (i+1)))
def Committed (s : Sys) (C) : Prop := ∃ k, C = (s.keepers k).accepted.take (s.keepers k).committed
```

`HonestCommit` is the single A-writers hypothesis. A `commitCut p c` action is enabled only
when `Chosen s (issued p).take c`, which is what the holder's `committed()` computes.
Section 4 links the two.

### 3.2 Keeper laws (one step, decidable)

| ID | Statement | Today |
| --- | --- | --- |
| K1 | `promise_monotone`: `(step k r).1.promise` ≥ `k.promise` in epoch order. At equal epoch it is equal. | `may_seal` + `seal_matches` (scalar) |
| K2 | `accept_under_promise`: `accepted`, `synced` or `committed` changes ⇒ `r = accept p …` with `k.promise = some p` (epoch **and** nonce). | `promised()` checks identity only: OD-A3 |
| K3 | `committed_stable`: `(step k r).1.accepted.take k.committed = k.accepted.take k.committed`, and `committed` is monotone. | `preserves_head`, `may_replace_link` |
| K4 | `extend_within_epoch`: `k.synced = some p.epoch` ⇒ `k.accepted <+: (step k r).1.accepted`. | Sync and Append arms |
| K5 | `synced_le_promised`: `synced ≤ promise.epoch`. | Implicit |
| K6 | `nothing_after_end`: if `k.accepted` contains `end` at `i`, then no accept adds an entry at index `> i`, and every `promise` yields `Ended` once `end` is committed. | `link_follows(!deleted)` for `Delete` only |
| K7 | `reconfigure_well_formed`: an accepted `reconfigure` changes one slot, keeps members distinct, and keeps the domain rule. | `valid_reconfigure` (no domain rule) |

### 3.3 System laws (the boundary's theorems)

Let `s` be reachable. Each statement below is the exact form to prove.

**T1 One history (G1).**
```lean
theorem chosen_prefix_comparable (h : Reachable s) (h₁ : Chosen s C₁) (h₂ : Chosen s C₂) :
    C₁ <+: C₂ ∨ C₂ <+: C₁
theorem committed_is_chosen (h : Reachable s) : Committed s C → Chosen s C
theorem chosen_stable : Reachable s → Next s s' → Chosen s C → Chosen s' C
theorem links_take_no_lsn : lsnOf C (i+1) = lsnOf C i ↔ (C[i]).isLink      -- A1
```
Proof plan:
1. Strong induction on the epoch of the later choice. The base is
   `PrefixAgreement.later_ballot_inherits_chosen_prefix`.
2. The step uses the fact that `gov C i` depends only on `C.take i`, and that the
   inductive hypothesis puts `C.take i` inside the seal's seed. So `gov C i` is one of the
   ensembles the seal promised, which the seal-side guard `quorate` (all named ensembles)
   requires. Quorum intersection then gives a keeper whose vote holds `C.take (i+1)`, and
   rank dominance carries it into the seed.
3. The link step is today's `committed_entries_agree_across_reconfiguration`, with its
   hypotheses `linkOutgoing`/`linkIncoming` now *derived* from the holder's commit guard
   instead of assumed.

**T2 Seal covers acknowledgements (G2.1).**
```lean
theorem seal_covers (h : Reachable s) (el : s.elected p = some E) (hc : Chosen s C)
    (lower : ∀ x ∈ C, authorEpoch x < p.epoch) : C <+: E.seed
```
Here `authorEpoch` is derived from the preceding `seal` link (G10.2, item 17).

**T3 Fencing (G2.2, G2.3).**
```lean
theorem fenced_out (h : Reachable s) (el : s.elected p = some E) (hc : Chosen s C)
    (i : Nat) (hi : E.seed.length ≤ i) (hiC : i < C.length) :
    authorOf C i = some q → (q.epoch > p.epoch ∨ q = p)
theorem author_is_sealer (h : Reachable s) (hc : Chosen s C) (i < C.length) :
    ∃ p, authorOf C i = some p ∧ (s.elected p).isSome ∧ C.take (i+1) <+: s.issued p
```

**T4 Fenced is definite (G2.5), for appends and for seals.**
```lean
-- append: the generalized reports_fenced guard
theorem append_fenced_definite (h : Reachable s) (rep : HolderReportsFenced s p x) :
    ∀ s', ReflTransGen Next s s' → ∀ C, Chosen s' C → ¬ (authorOf C x = some p)
-- seal: Fenced is reported only from the promise phase
theorem seal_fenced_sent_no_accept (h : Reachable s) (rep : SealReportsFenced s p) :
    ∀ m ∈ s.net, ¬ m.isAcceptFrom p
```

**T5 `Fenced.current` is real and sufficient (G2.7, U2).**
```lean
theorem fenced_current_witnessed (rep : ReportsFenced s p cur) :
    ∃ k q, (s.keepers k).promise = some q ∧ q.epoch = cur ∧ (cur > p.epoch ∨ (cur = p.epoch ∧ q ≠ p))
theorem next_epoch_fresh (rep : ReportsFenced s p cur) : ∀ q, q.epoch = cur + 1 →
    no keeper had promised q when `rep` was computed     -- RTDB's competing_seal+1 is untouched
```

**T6 Same-proposal re-seal (G2.6, U1).**
```lean
theorem reseal_idempotent (h : Reachable s) (el : s.elected p = some E)
    (ack : HolderAcked s p last) (re : ResealReturns s p h') :
    last ≤ h' ∧ ¬ ReportsFenced s p    -- unless a higher promise exists (then T5)
```
In the model a re-seal by `p` is a `commitCut p` round with no new election. That is what
the `active.epoch == epoch` branch does (`writer/mod.rs:300-309`).

**T7 Seal exactness, or no invention (G2.8, U3).**
```lean
theorem seed_issued (h : Reachable s) (el : s.elected p = some E) :
    ∃ q, q.epoch < p.epoch ∧ E.chosen <+: s.issued q      -- or chosen = [] at genesis
corollary handoff_exact (el) (cut : Chosen s S) (quiet : ∀ q, q.epoch < p.epoch → s.issued q <+: S) :
    E.chosen = S          -- so the returned head is lsnOf S S.length: R2/R3 cannot see a surplus
```
`StreamWriter.Origins` (`lean/Logkeeper/StreamWriter.lean:18-104`) is the existing basis.

**T8 Reconfiguration: admission and transparency (G4, G14.1 safety, U5).**
```lean
theorem admission_full_prefix (h : Reachable s) (hc : Chosen s C) (hi : C[i] = .link ⟨e, .reconfigure j m⟩) :
    Majority (gov g C (i+1)) (fun k => C.take (i+1) <+: (s.keepers k).accepted)
theorem move_keeps_promise (h : Reachable s) (lk : Next.link p (.reconfigure ..) s s') :
    ∀ k, (s'.keepers k).promise = (s.keepers k).promise        -- no fence, no new epoch
theorem move_transparent (h : Reachable s) :
    HolderOutcome s p x = HolderOutcome (eraseReconfigure s) p x   -- same Ok/Fenced/Unavailable per position
theorem domain_rule_invariant (h : Reachable s) (hc : Chosen s C) :
    ∀ i ≤ C.length, ∀ z, ((gov g C i).filter (zone · = z)).length ≤ f
```
`move_transparent` is the precise form of U5. The `eraseReconfigure` relabelling deletes
link entries and maps positions by `lsnOf`. Its proof uses `links_take_no_lsn` and the
per-position commit rule. It holds for a live holder whose two survivors form a majority of
both ensembles. If a member that is *not* the one being replaced fails during the barrier,
the outcome can become `Unavailable`. The theorem's precondition must name that case, and
RTDB must be told (section 7).

**T9 Termination (G8).**
```lean
theorem end_terminal (h : Reachable s) (hc : Chosen s C) (hi : C[i] = .link ⟨_, .end z⟩) :
    (∀ C', Chosen s C' → C'.length ≤ i+1) ∧ z = lsnOf C i ∧ ∀ q, ¬ SealCompletes s q
```

**K-stale (a positive control, not a guarantee).** T1–T9 hold in a model whose keeper
never sends `Stale`: replace that reply with `Promised`. The reason is that a committed
`Reconfigure` sits on a majority of the old ensemble. Any old-ensemble promise majority then
meets it, rank carries it into the seed, and `quorate` then demands the new ensemble.
This shows `stale()` (`keeper/chain.rs:103`) to be liveness-only.

**Liveness (G13.2, G13.5).** These are stated in Lean as enabledness, with a variant:
```lean
theorem seal_obstruction_free : (∀ q, q.epoch > p.epoch → no promise q) → MajorityResponsive →
    ∃ s', ReflTransGen Next s s' ∧ SealCompletes s' p
def sealMeasure (op) : Nat × Nat := (unnamedLinks op, pendingSends op)  -- strictly decreases per advance
```
Each named-ensemble pass consumes a link (TJ §5.5). That is the variant.

### 3.4 Lean files: keep, restate, retire

| File | Verdict | Why |
| --- | --- | --- |
| `DurableAcceptor.lean` | **Keep** | Durable keeper votes, which back A-store. |
| `PrefixAgreement.lean` | **Keep, generalize** | It is already generic in `members`. Its `Rules` become a *derived* lemma of `Kernel/System`. |
| `JournalRefinement.lean` | **Keep `Majority`, drop the `Kernel.Step` use** (lines 133-194) | Converged item 25. |
| `StreamReconfiguration.lean` | **Restate.** Entry, rank and Handoff move into `Kernel/Entry` and `Kernel/Reconfigure`, with hypotheses discharged. `certificate_*` moves to `Attest`. Genesis, `CollisionResistant` and `deleted_id_is_never_recreated` go to the G7 boundary. | Today it is an abstract ledger with assumed `Rules`. |
| `StreamJournal.lean`, `StreamIO.lean` | **Restate** as `Kernel/Keeper` + `Kernel/System`, generic `n`, entries instead of records. Port the proofs (`execution_refines_prefix_agreement`, `every_action_refines`, `seal_covers_acknowledged`). | Today they are fixed to `ensemble = [0,1,2]` (`StreamJournal.lean:11`) and records only. |
| `StreamWriter.lean` | **Restate** `Origins` as T7's basis. | — |
| `StreamRecovery.lean` | **Retire** `Run`/`Describes` (epoch runs; item 17). **Restate** the `recover_*` lemmas as `SealOp` copy lemmas. | — |
| `StreamProposer.lean` | **Keep** as `Kernel/Driver`. Generalize `Fin 3` to `Fin n`. | Ticket and driver schedule. |
| `Kernel.lean`, `StreamReplacement.lean` | **Delete.** Drop the `StreamTrace.lean:1` import and the `Replace` rows. | Converged items 24 and 25. |
| New | `Kernel/Entry`, `Keeper`, `System`, `Agreement` (T1–T3), `Fence` (T4–T6), `Exact` (T7), `Reconfigure` (T8), `End` (T9), `Live` (variants) | — |

---

## 4. Rust shape, Verus laws, and links

### 4.1 Verified kernel versus shell

| Layer | Files | Contents | Verified by |
| --- | --- | --- | --- |
| Keeper kernel | `src/stream/kernel/keeper.rs` (new, extracted from `keeper/rules.rs:226-620`) | `decide(&AuthView, &AuthRequest) -> AuthDecision`, total | Verus: a full functional spec `decide_spec` (today `decide` is under `#[cfg(not(verus_keep_ghost))]`, `keeper/rules.rs:225-226`, so **only its scalar helpers are verified**) |
| Keeper effect | `keeper/state.rs::apply` | Applies a decision to durable state. No decision logic. | WAL refinement (other boundary) and trace replay |
| Seal machine | `src/stream/proposer/seal.rs` | `SealOp::advance` and the pure cores of §2.3 | Verus: pure cores fully. `advance` gets a `decreases` measure, and its output is constrained by a ghost `SealSpec` step. |
| Holder | `src/stream/proposer/holder.rs` (from `append.rs`) | `committed`, `may_link`, `report`, `receive` | Verus: per-position commit, both-majority links, fenced report |
| Reconfigure machine | `src/stream/proposer/reconfigure.rs` | `ReconfigureOp::advance` | Verus: barrier guard, phase order, `decreases` |
| Shell | `src/stream/writer/{mod,seal,reconfigure}.rs` | Locks, `driver::run`, timers, roster lookup, verified-link following (calls pure `journal-history`), metrics | Tests and DST. **Rule:** the shell constructs no `JournalError` except `Unavailable` on a transport failure. |

**Shell budget, as a gate.** `git grep -n 'JournalError::Fenced' src/stream/writer` returns
nothing. Today it returns 12 sites (`writer/mod.rs:304,325,382,635,662,961`, …). Every
`Fenced`, `Ended` and `Conflict` comes from a kernel output.

### 4.2 Verus laws (new or replacing scalar ones)

| Area | Law | Replaces |
| --- | --- | --- |
| `stream_keeper` | `promise_exclusive` (K1), `accept_under_full_proposal` (K2), `committed_stable` (K3), `extend_within_epoch` (K4), `nothing_after_end` (K6), `reconfigure_one_slot_domain_rule` (K7) | `may_seal`, `seal_matches`, `preserves_head`, `tombstone`, `delete_is_terminal` |
| `stream_proposer` | `choose_dominates`, `chosen_is_reported` (T7 core), `quorate_each_named_majority`, `seal_link_after_chosen`, `seal_fenced_only_in_promise_phase`, `fenced_current_is_max_seen_promise` (T5), `holder_commit_per_position`, `link_commit_both_majorities` (generic `n`), `report_fenced_definite`, `barrier_requires_learner_tail`, `advance_decreases` | `seal_quorum`, `committed_across`, `reports_fenced`, `a_seal_needs_every_named_ensemble` |
| `stream_writer` | `outranks_iff_entry_rank` (under same-epoch prefix), `quorum_is_majority(n)` | `outranks` laws, `head_quorum` |
| `stream_chain` | `link_follows` generic, `end_link_follows`, `cut_pair_iff_entry_count` | `publication_cut`, `link_under_promise` (proposal now enforced by K2) |

### 4.3 Verus-to-Lean equivalences

The current link is scalar: one result postcondition per function (`verification/link/README.md`
"Stream journal"; `Equivalences.lean:60-360`). This boundary moves it to whole transitions.
1. `link_keeper_decide : ∀ v r, abs (Generated.decide_spec v r) = Kernel.Keeper.step (absV v) (absR r)`.
   This needs struct projections for `AuthView`, `AuthRequest` and `EntryView` in
   `mappings.py`/`Bridge.lean`. The README notes the stream specs use none beyond
   `Ordering` today, so this is the main tooling cost.
2. `link_choose`, `link_named`, `link_quorate`, `link_seed`: the generated spec equals the
   `Kernel.System.elect` guard.
3. `link_holder_commit : Generated.committed_spec = Kernel.holderCommit`. This is the
   `HonestCommit` hypothesis, discharged.
4. `link_seal_refusal`, `link_fence_from_observations` ↔ T5's `ReportsFenced`.
5. `link_barrier ↔ Kernel.Next.link` guard.
6. **Simulation lemma (closes the known gap).** For each machine `M ∈ {SealOp, ReconfigureOp}`:
   ```lean
   theorem advance_refines : Generated.M_advance_spec st ev st' eff →
       absSys st = absSys st' ∨ Kernel.Next (absSys st) (absSys st')
   ```
   Each `advance` either stutters or performs exactly one abstract action. The Verus side
   proves `advance` satisfies `M_advance_spec`, a small relational spec written per phase.
   The Lean side proves the lemma once.

   This is what "the election, copy machines and `Writer::reconfigure` as a whole refine a
   Lean step relation" requires. The async shell is then trusted only to deliver events
   faithfully, and the DST covers that (section 5).

Old scalar links whose functions disappear are retired. Those that survive are restated
over generic `n`: `link_may_seal`, `link_outranks`, `link_acknowledged`, `link_covers`,
`link_can_sync_from`, `link_head_quorum`.

---

## 5. Evidence besides proofs

### 5.1 Proposer-decision trace replay (new)

Today `verification/lean/run_stream_traces.py` replays **keeper effects** only. Its
`FIXED` arities cover create, seal, sync, append, trim, check, read and recover. Proposer
choices are never replayed.

The proposal is to add a decision tape from the DST (`src/stream/keeper/simulation/*`)
with five row kinds:
- `elect(p, views[(keeper, promise, synced, entries)], chosen, named[], quorate)`;
- `seed(p, chosen_len, seal_index)`;
- `commit(p, x, acks_by_keeper, gov_before, gov_after, committed)`;
- `fenced(p, x, refusals, lanes_holding, sending, reported)`;
- `link(p, reconfigure, learner_tail, assigned, admitted)`.

A Lean executable checker (`Kernel/TraceCheck.lean`, `#eval`-able, `Decidable` guards)
replays each row against the `Kernel` definitions. The runner mirrors today's: record the
seeded corpus, replay it, then mutate real rows.

### 5.2 Negative controls

Each mutation must make the named law fail in Verus, Lean, the trace checker or the DST,
and must fail at the named place.

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | Keeper promises an equal epoch with a different nonce | K1 (Verus), T3 (Lean), DST double-commit check |
| N2 | Keeper accept checks the epoch only, not the nonce | K2 (Verus), T3 `author_is_sealer` |
| N3 | Keeper replies `Promised` before the promise is durable | DST crash-restart seeds (T1), WAL refinement |
| N4 | Rank by `(synced, tail)`, dropping links | `outranks_iff_entry_rank`; Lean `tail_alone_misses_a_link` (`StreamReconfiguration.lean:99`) |
| N5 | Rank by entries, ignoring `synced` | `choose_dominates` link; T2 |
| N6 | `quorate` checks only the chain-head ensemble | `quorate_each_named_majority`; T1 (the reconfigure step) |
| N7 | A `Reconfigure` commits on the outgoing majority only | `link_commit_both_majorities`; T1; TLC `link-outgoing-only` (FI C2) |
| N8 | The link is inserted before the learner acks the assigned tail | `barrier_requires_learner_tail`; T8 `admission_full_prefix`; TLC `no-barrier` (FI C4) |
| N9 | The holder commits post-link entries against the old ensemble | `holder_commit_per_position`; T8 `move_transparent` |
| N10 | `Fenced` with one refusal, or while a lane holds an unanswered send | `report_fenced_definite`; T4 |
| N11 | The seal reports `Fenced` after a sync was sent | `seal_fenced_only_in_promise_phase`; T4 |
| N12 | `Fenced.current` = requested epoch instead of max seen promise | T5; RTDB conformance test C3 (below) |
| N13 | A re-seal by the same `p` re-elects and syncs a new seed | T6; conformance C4 |
| N14 | A seed adopted from a view whose entries are below the max promised committed cut | `chosen_is_reported`/T7 |
| N15 | A keeper accepts an entry after `End` | K6, T9 |
| N16 | A `Reconfigure` puts `f+1` members in one zone | K7, `domain_rule_invariant` |
| P1 (positive) | Delete the `Stale` reply | T1–T9 still prove (K-stale) |

### 5.3 Consumer conformance suite (new; RTDB-shaped, from section 0.1)

These are tests in `contract/src/test_support.rs`. Each runs against the reference journal
(`contract/src/reference.rs`) and a DST cluster.

| # | Scenario | Pass condition |
| --- | --- | --- |
| C1 | **Activation race** (R6): two operators each `seal(e_i)` → `append(h+1)` | Exactly one append commits at `h+1`. The loser sees `Fenced` or `Conflict`. |
| C2 | **Commission race** (R5): `n` processes `seal(1)` | At most one proposal commits at epoch 1, and every loser's retry finds `head ≥ 1` or `Fenced`. |
| C3 | **Competing seal** (R1) | `Fenced.current` names a promise that exists, and `current+1` seals. |
| C4 | **Re-seal after `Unavailable`** (R4) | The returned `h ≥ acknowledged`. The process is not fenced. |
| C5 | **Handoff exactness** (R2, R3) | A released writer, then `seal(e+1)`, returns exactly the certified `cut.through`. |
| C6 | **Lossless cut** (R8) | `seal` → `end(h+1)` → every later `append` fails with `Ended`, and `create(genesis)` returns `Ended`. |
| C7 | **Move during appends** (R10) | Outcomes are equal to the same schedule with the move erased (T8). |

### 5.4 TLC

Study 119 keeps `reconfigure` and `takeover` (FI C1, C2, C4, C5). Add:
- an `n = 5` configuration;
- an `End` scenario;
- a `nonce` field in promises, with N1/N2 as TLC controls.

Liveness and fairness for G13 and G14 belong to the repair/liveness boundary.

---

## 6. Implementation steps

Each step lists the files it owns, in order, with its acceptance gate. All gates also
require:
- Lean with no `sorry`, and the axiom audit limited to `propext`, `Classical.choice` and
  `Quot.sound`;
- `verification/verus/run.py` and `verification/link/run.py` green, with their controls;
- DST at `LOGKEEPER_SIM_SEEDS=10000`;
- formatting only the changed files (no workspace `cargo fmt`).

| Step | Owns | Work | Gate |
| --- | --- | --- | --- |
| **S1. Lean kernel model** | `verification/lean/Logkeeper/Kernel/{Entry,Keeper,System,Agreement}.lean` (new); `lakefile` | Generic-`n` entries, keeper `step`, `Next`, T1–T3. Port the `StreamJournal`/`StreamIO` proofs. | T1–T3 proven. N1, N4–N7 as Lean controls. P1 proves. |
| **S2. Remaining Lean laws** | `Kernel/{Fence,Exact,Reconfigure,End,Live,Driver,TraceCheck}.lean`; delete `Kernel.lean` and `StreamReplacement.lean`; edit `StreamTrace.lean` | T4–T9, variants, executable checker | All proven. N8–N16 controls fail at the named theorem. |
| **S3. Keeper kernel** | `src/stream/kernel/{mod,keeper}.rs` (new); `src/stream/keeper/{rules,chain,state}.rs`; `src/stream/wire.rs` (add `proposal` to `Sync`/`Append`/`Trim`; drop bookmark, replay, `MarkReplay`, `Delete`, `Close`; add `End`); `verification/verus/stream_keeper/*` | Extract `decide`; full Verus spec; generic ensemble; `End`; domain rule at acceptance | Verus `stream_keeper` with K1–K7. `link_keeper_decide`. Keeper unit tests. Keeper-effect trace replay R1. |
| **S4. Seal machine** | `src/stream/proposer/{seal.rs (new), recovery.rs (delete), mod.rs, driver.rs}`; `src/stream/writer/{recovery.rs (delete), mod.rs}`; `verification/verus/stream_proposer/*` | `SealOp` as one `Operation`; `Broadcast`; drop `CloseSelection`; pure `fence_from_observations` | Verus cores plus `advance_decreases`. `link_choose`/`named`/`quorate`/`seed`/`seal_refusal`. Seal `advance_refines`. Decision-tape rows `elect` and `seed` replay. C2–C5 pass. Shell `Fenced` grep is 0 for the seal path. |
| **S5. Holder and reconfigure machine** | `src/stream/proposer/{append.rs → holder.rs, reconfigure.rs}`; `src/stream/writer/{append.rs, reconfigure.rs}`; `src/stream/placement.rs` (drop `rebalance`); `verification/verus/stream_proposer/*`, `stream_writer/*` | Generic per-position commit; barrier on ack (no admission signature); `ReconfigureOp`; delete `rebalance` and `HealthyMove`; fold `Enroll`/`Retire` into records with the G7/journal-stream owner | `link_holder_commit`, `link_barrier`. Reconfigure `advance_refines`. Rows `commit`, `fenced`, `link` replay. `keeper/simulation/reconfigure.rs` scenarios pass. C1, C7 pass. |
| **S6. `End` across layers** | `contract/src/{lib,reference,file,state}.rs` (`delete` → `end`); `history/src/chain.rs:309-318` (verify `End`; drop `Close`/`Delete`); `src/stream/writer/mod.rs` | `Writer::end`; `Ended` refusal; coordinate with the G8 owner | T9 linked (`end_link_follows`). C6 passes. The verifier rejects a chain with an entry after `End`. |
| **S7. Docs and inventory** | `verification/formal-inventory.md`, `verification/link/inventory.md`, `verification/target-journal.md` §4.3, §5, §10.1, `verification/verus/README.md` | Rows K1–K7, T1–T9. Fix the area count (8 today, FI lists 5). Remove the "Not covered: `Writer::reconfigure`" line. | Review by the owner. RTDB doc delta drafted for OD-A1 and OD-A2 (RTDB is read-only for this workflow). |

S1–S2 can run in parallel with S3. S4 depends on S3's wire change. S5 depends on S4,
because the holder starts from `SealOutcome::Sealed.seed`.

---

## 7. Owner decisions

**OD-A1. State the seal contract (adds G2.6–G2.8; changes `contract/src/lib.rs:205`).**

Options:
- (a) Keep the one-line doc.
- (b) State the full contract:
  1. `Ok(h)` means `h` covers every ack and every entry up to `h` was issued by a lower
     epoch (G2.8).
  2. `Fenced { current }` means the call sent no accept, and `current` is a promised epoch
     at least `e`, so `current + 1` is unpromised as of the observation (G2.7).
  3. `Unavailable` means the call may have fenced lower epochs and may have committed its
     own `Seal` link. A retry by the same writer converges.
  4. A same-writer re-seal of its open epoch returns `h' ≥` every `Ok` it got, and does not
     fence it (G2.6).

**Recommend (b).** RTDB already depends on all four (R1–R5). Today they hold by accident of
code paths that no law ties together.

**OD-A2. `close_at` becomes `seal` + `end` driven by RTDB (changes RTDB `activation/recovery.rs:1275`, RTDB §4.2 "Lossless source cut").**

Options:
- (a) Keep the seal-time exact-cut selection inside Logkeeper (`CloseSelection`).
- (b) RTDB seals with an epoch it chooses, checks the head (and the floor, from `View`),
  then calls `end(s, e, h+1)`.

**Recommend (b).**
- It deletes about 150 lines of seal-path special-casing.
- It makes the fence epoch RTDB's choice, as W4 requires.
- The floor binding of `Close` disappears; RTDB W5 owns it.

This depends on OD-4.

**OD-A3. Keepers enforce the full proposal on every mutation (strengthens G2.3; wire change).**

Options:
- (a) Keep the `(epoch, identity)` check (`keeper/rules.rs:364`).
- (b) Check `(epoch, nonce)`, with the identity coming from the transport.

**Recommend (b).** Today two `Writer` instances with one identity are separated only by
writer-side discipline. With (b) the keeper enforces G2.3 itself. Logkeeper was never
deployed, so the cutover costs nothing.

**OD-A4. Delete `Writer::rebalance` (removes a feature).**

Options:
- (a) Keep it.
- (b) Move it to ops tooling as a policy over `reconfigure`.
- (c) Delete it.

**Recommend (c).** No guarantee needs it, and it has no production caller. Genesis
rendezvous already spreads load (RTDB §4.10). If skew appears, (b) can be added later
without touching the kernel.

**OD-A5. Name the one case where a move is visible to RTDB (refines G14.1 and RTDB §4.10).**

Suppose a second member fails during the barrier, so the survivors are no longer a
majority of both ensembles. Appends then return `Unavailable`, and with two members lost
the stream is lost (section 9).

Options:
- (a) Leave RTDB §4.10 as "observes no moves".
- (b) Add "except `Unavailable` when a second member fails during the move, which is quorum
  loss".

**Recommend (b).** That is the exact precondition of T8 `move_transparent`.

**OD-A6. Drop `identity` from the `Seal` link (converged item 18).**

Options:
- (a) Keep `identity` and `proposal`.
- (b) Keep `proposal` only.
- (c) Keep neither.

**Recommend (b).**
- `proposal` identifies the epoch's author in T3/T6 audits and costs 16 bytes.
- `identity` serves only the repairer-tenure audit (TJ §5.6 step 4), which transport logs
  can carry.
- No RTDB path reads either field.

**OD-A7. Generic `n` in this boundary now (follows OD-2).**

**Recommend yes.** `Slot`, `[_; 3]`, `QUORUM` and the six-boolean `committed_across`
(`writer/decision.rs:150-160`) are the main obstacle to stating T1 once for all `n`. Lean
`StreamJournal` is fixed at `[0,1,2]` (`lean/Logkeeper/StreamJournal.lean:11`).

**Dependencies on converged decisions:**
- OD-1: timed entries leave SyncLane.
- OD-3: the domain rule at keeper acceptance needs verified zone labels for roster
  members, so the keeper reads the journal-stream records that replace `Enroll`.
- OD-4: `End`.
- OD-6: no bookmark in ranking.
