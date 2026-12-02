# Boundary 1: stream authority (seal, recover, reconfigure). Minimalist draft

2026-12-02. Snapshot: `origin/main` `521ad12d`, detached at `/Users/sachaichbiah/code/lk-kernel-design`.
Inputs: `verification/kernel/00-guarantees.md` (**GL**, the converged list G1–G14),
`verification/target-journal.md` (**TJ**), `verification/formal-inventory.md` (**FI**),
`verification/119-stream-journal/README.md` (**S119**), and the code cited inline. RTDB is
cited from `git -C ~/code/rtdb show origin/main:dev/doc/rtdb-multi-writer-driven.md` (**RTDB**).

Lens: minimalist. For every mechanism I ask which guarantee forces it. If none does, I
propose deleting it. If it is policy, I propose moving it to the shell.

---

## 0. Summary

The authority boundary can be reduced to:

- **Three keeper primitives:** `promise`, `accept` and `fetch`, defined over one entry log
  with one commit cut.
- **Two proposer machines:** `Seal` and `Replicate`.
- **One pure chain interpretation:** `governing` / `voters` / `epoch_at` / `valid_next`,
  shared by keeper, proposer and verifier.
- **Three link kinds:** `Seal`, `Reconfigure` and `End`.

**Reconfiguration is not a machine.** It is one `Replicate::propose(Link::Reconfigure)`
plus shell policy: when to propose and which spare. All of its safety comes from two
existing rules:
- the per-entry commit rule, under which a link needs a majority of the ensemble before it
  and of the ensemble after it;
- one keeper accept rule: a keeper accepts a `Reconfigure` that names itself only while it
  holds a complete ledger.

This closes FI's open item ("A Verus proof of `Writer::reconfigure` … not covered",
`verification/formal-inventory.md:74`) by deletion rather than by proof. Nothing
safety-relevant is left in `Writer::reconfigure` to prove.

Six mechanisms are deleted outright:
1. the `Stale` refusal and its following path;
2. the reconfiguration barrier and its signed admission;
3. the `(head, chain_head)` publication pair and its consistency rule;
4. the three-key seal rank;
5. the separate `Close` and `Delete` seal paths;
6. the extra `current_fence` round.

Four copies of "which ensemble governs position x" collapse into one function.

---

## 1. Guarantees delivered and assumptions

### Delivered by this boundary

| G | Part delivered here | Why here |
| --- | --- | --- |
| **G1** One history | All of it: one committed entry sequence across seals and reconfigurations, keeper prefixes, never rewound, no minority recovery | Starting fact of the boundary |
| **G2** Exclusive epochs | All five clauses: seal covers acks, fencing, mutations only under the sealed ballot, same-epoch restart fenced, definite `Fenced` | The seal and the `Fenced` report are this boundary's |
| **G3** Exact append outcome | The outcome classifier, `Ok` / definite / `Unavailable`, and its two authority-specific facts: an entry the reseal adopted reports `Ok`, and a `Fenced` entry is never committed. The append API surface (batch, retry and `Conflict` shape) is shared with the append boundary. | Recent fixes cluster here (`0dfab407`, `885c11f4`), all in the async shell |
| **G4** Durability across one domain | The hand-off part: a majority of the governing ensemble holds every committed entry across any number of `Reconfigure` links; the joiner holds a complete ledger before it votes; keepers check the domain rule at acceptance | Reconfiguration safety |
| **G8** Termination | The chain rules of `End` (what may follow it) | `End` is a link kind |
| **G13.2, G13.5** | The seal is obstruction-free, and `Seal` and `Replicate` terminate (a `decreases` measure) | Machines are this boundary's |
| **G14.1, G14.3 (safety halves)** | A live writer's reconfiguration issues no promise, so it never fences. A repair seal is an ordinary seal. | Structural lemma |

### Consumed from other boundaries

- **G9:** the transport identity and the keeper `writers` set (`view.seal_allowed`,
  `src/stream/keeper/rules.rs:393`).
- **G6:** the floor is a monotone field that the seal adopts as the maximum over its
  promisers. The trim primitive itself is outside this boundary.

### Fed to other boundaries

- **G5:** the committed `Seal` link at ballot `b` is the writer confirmation.
- **G10:** the verifier calls the same `governing` / `epoch_at` functions over a verified
  chain, so a leaf's epoch is derived and not carried.
- **G11:** salvage rests on G1.

### Assumptions

The safety laws use **A-crash, A-store and A-writers** only. G4 adds **A-loss(f)** and
**A-domain**. G13 adds **A-sync**. No law here uses A-keys, A-crypto or A-clock.

One premise is made explicit, as part of A-writers:

- **A-fresh:** two `Writer` instances never share an `owner = (identity, proposal)`.
- Today `proposal = Uuid::new_v4().as_u128()` (`src/stream/writer/mod.rs:153`), and the
  keeper binds the transport identity as well (`rules.rs:401-404`).
- So a collision needs the same authenticated identity and a 122-bit random collision.

---

## 2. The minimal kernel

### 2.1 What forces each piece

| Piece | Forced by | Without it |
| --- | --- | --- |
| Ballot `(epoch, owner)` with "strictly higher epoch, or identical" promise rule | G2.2, G2.4 | Two proposers at one epoch both seal (S119 TLC `protocol`) |
| Vote `(synced, log)`, and rank by `synced` then length | G1, G2.1 (Paxos) | Lost acks (`latest_synced_wins_even_if_shorter`, `verification/verus/stream_writer/laws.rs`) |
| Named-ensembles rule at seal: a majority of every ensemble the winner names after the proposer's known chain, re-ranked | G1 across links | S119 control `seal-chain-head-only` loses a record (`verification/119-stream-journal/README.md:174`) |
| Two-majority commit of `Reconfigure` | G1 across links | S119 control `link-outgoing-only` forks (`README.md:167`) |
| Per-entry commit, prefix-closed | G1, G4 | A record after an uncommitted link commits on the wrong ensemble |
| `Seal` link as an entry | G10.2 (epoch derived from the chain, because `Leaf.writer_epoch` is deleted, GL #17); G5 writer confirmation; G2.1 (the seal's commit point, "even at head 0", TJ §5.5) | No epoch boundaries and no writer confirmation |
| `End{size}` link | G8 | — |
| Keeper refuses to vote without a log (Departed, NotFound) | G1 | **New TLC probe, §5.2:** a stale proposer counts empty logs of discarded members as a majority, and forks |
| Joiner accepts a `Reconfigure` naming itself only with a complete ledger | G4 (leaves below the floor), G10.5 / G11 (a joiner must be able to sign heads and serve leaves) | S119: "the barrier … matters for leaves below the floor, which this model leaves out" (`README.md:180-182`) |
| Domain rule checked at `accept` of genesis and `Reconfigure` (OD-3) | G4 | Placement can co-locate today (`src/stream/placement.rs:8-37`, GL §6) |
| `Fenced` report = a majority of the governing ensemble fenced **and** no lane may hold the entry **and** unfenced lanes withhold it | G2.5 | `NoCommittedFenced` (S119) |

Nothing else in the current authority code is forced by a G. Section 2.5 lists what goes.

### 2.2 State

The abstract state, as in Lean. Rust mirrors it field for field (section 4).

```text
Ballot   = { epoch: u64, owner: (Identity, u128) }   // equality on owner only
Link     = Seal | Reconfigure { slot: u16, member: Member } | End { size: u64 }
Entry    = Record(bytes) | Link(Link)
Ensemble = Vec<Member>, length n = 2f+1, fixed by genesis   // OD-2: generic n

Keeper[k, s] = {
  promised : Option<Ballot>,
  synced   : Option<Ballot>,     // ballot of the vote `log`
  log      : Seq<Entry>,         // accepted entries, genesis excluded
  cut      : u64,                // committed entry count, cut <= |log|
  floor    : Lsn,                // G6, opaque here
  complete : bool,               // holds every leaf below floor (ledger complete)
  live     : bool,               // false once Departed or never held (NotFound)
}
```

**One cut, not two.** Today a keeper's committed state is the pair `(head, chain_head)`,
checked by a consistency rule (`publication_cut`, `src/stream/keeper/chain.rs:45-57`,
TJ §3.1). The pair exists only because two counters can disagree. One entry index `cut`
cannot disagree with itself, and both counters are derived from it:
- `head = |records(log[..cut])|`;
- `chain_head = |links(log[..cut])|`.

The Lean lemmas `link_takes_no_lsn` and `length_eq_tail_add_chainTail`
(`StreamReconfiguration.lean:52-63`) already relate these. G10 head statements still carry
`(size, root, chain_index)`, and the verifier keeps its Lemma 5 bound; that bound is
unaffected.

**One rank key.** Today the rank is `(synced, tail, chain_tail)` (`outranks`,
`src/stream/writer/decision.rs:44-70`). Within one ballot, every log is a prefix of one
issued sequence, so `|log| = tail + chain_tail` orders exactly as the triple does. The
rank becomes `(synced, |log|)`. `rank_is_prefix_order` (`StreamReconfiguration.lean:85`)
then reduces to `List.IsPrefix.length_le`. S119's "ranks without `chain_tail`" control
becomes "ranks by records only".

### 2.3 Primitives (exact signatures)

There is one pure chain interpretation. It lives in `history/src/authority.rs` (new) and
is used by keeper, proposer and verifier:

```rust
pub fn majority(n: usize, count: usize) -> bool;                          // 2*count > n
pub fn governing(genesis: &Ensemble, links: &[Link], entry: u64, at: &[u64]) -> Ensemble;
//   the ensemble after every Reconfigure strictly before entry index `entry`
pub fn voters(genesis: &Ensemble, log: &[EntryKind], i: u64) -> SmallVec<[Ensemble; 2]>;
//   [governing(i)] for a record or a Seal/End link; [governing(i), governing(i+1)] for a Reconfigure
pub fn epoch_at(log: &[EntryKind], i: u64) -> Option<u64>;               // epoch of the last Seal before i
pub fn valid_next(prefix: &ChainSummary, next: &Link, roster: &Roster) -> Result<(), LinkError>;
//   Reconfigure: exactly one slot changes, the result is a valid ensemble, and the domain rule holds (OD-3)
//   End:         `size` = records in prefix, and no End before it
//   after End:   only Seal or Reconfigure
```

It replaces four implementations of the same question:
- `Recovery::named`, `Recovery::epoch_of` (`src/stream/proposer/recovery.rs:331-374`);
- `State::governance`, `around`, `members` (`src/stream/proposer/append.rs:38-45, 985-1009`);
- `Chain::ensemble`, `ensemble_at`, `epoch_of` (`src/stream/keeper/chain.rs:235-308`);
- `Chain::epoch_of` in `history/src/chain.rs:393`.

There are three keeper primitives. Each is one total pure function, with `step` in
`src/stream/keeper/kernel.rs` (new):

```rust
pub enum KRequest {
    Promise { ballot: Ballot },
    Accept  { ballot: Ballot, start: u64, entries: Vec<Entry>, cut: u64 },
    Fetch   { ballot: Ballot, from: u64, max: u32 },          // read of the accepted log under promise
}
pub enum KReply {
    Promised { synced: Option<Ballot>, len: u64, cut: u64, floor: Lsn, chain_cut: u64 },
    Accepted { len: u64 },
    Entries  { from: u64, entries: Vec<Entry> },
    Fenced   { promised: Ballot },
    Refused(KRefusal),   // Gone { chain_cut } | Conflict { cut } | Incomplete | InvalidLink | Ended
}
pub fn step(k: &KState, req: &KRequest) -> (Option<KDelta>, KReply);
```

The `step` rules are these:
- **`Promise`:**
  - refused with `Gone { chain_cut }` if `!live`;
  - otherwise admitted iff `promised` is none, or `promised.epoch < b.epoch`, or
    `promised == b`;
  - else `Fenced { promised }`.

  It always replies with the vote summary. There is **no `Stale`** (section 2.5, D1).
- **`Accept`:**
  - requires `live` and `promised == b`;
  - if `synced == b`, then `start ≤ |log|`, and the overlap `log[start..]` must equal the
    prefix of `entries` (identical retry);
  - otherwise `start ≤ cut` (sync: the committed prefix is kept), and the new log is
    `log[..start] ++ entries` with `synced := b`;
  - every link in the new suffix satisfies `valid_next`;
  - a `Reconfigure` whose member is this keeper needs `complete`;
  - then `cut := max(cut, min(c, |log'|))`.

  This one rule replaces `Sync`, `Append` and `Publish`. An append is an accept at `start =
  |log|`, and a publication is an accept with no entries.
- **`Fetch`:** requires `live` and `promised == b`. It returns `log[from..from+max]`. This
  is today's `Recover` (`rules.rs:571-580`).

There are two proposer machines (sans-IO, `advance(event) -> Effects`), in `src/stream/proposer/`:

```rust
pub struct Seal { /* ballot, known: ChainSummary, promises: Map<KeeperId, Promised>, asked, winner, phase */ }
impl Operation for Seal { type Output = Result<Sealed>; }    // Sealed { seed_len, head: Lsn, floor, ensemble }

pub struct Replicate { /* ballot, seed, issued: Seq<Entry>, lanes: Map<KeeperId, Lane>, chosen: u64, waiters */ }
impl Replicate {
    pub fn propose(&mut self, entries: Vec<Entry>) -> Ticket;            // records, or exactly one link
    pub fn advance(&mut self, event: Event) -> Effects<Vec<(Ticket, Outcome)>>;
}
pub enum Outcome { Ok { last: Lsn }, Definite(JournalError), Unavailable }
pub fn outcome(lanes: &LaneFacts, gov: &[Ensemble], span: Range<u64>) -> Option<Outcome>;  // pure
```

`Seal` performs these steps:
1. `Promise` to the known governing ensemble.
2. Collect `Promised` replies.
3. Pick the winner by `(synced, len)`.
4. `Fetch` the winner's suffix above the known committed cut.
5. Compute the ensembles the winner names after `known`.
6. Promise any unasked member, then re-rank. This repeats, bounded by the number of links.
7. Once quorate on every named ensemble, set `seed := winner ++ [Seal(b)]` and hand off to
   `Replicate`.

`Replicate` completes the seal when the `Seal` link is chosen. Then:
- `Sealed.head = |records(seed)|`;
- `Gone { chain_cut }` from a majority sends the shell to locate (a `Chain` read and
  verify).

Today the re-ranking loop lives in the async shell (`src/stream/writer/recovery.rs:20-69`).
Here it moves into `Seal`.

`Replicate` holds the lanes of every keeper in any named ensemble plus optional
non-voting lanes (a pre-copy learner). Its rules:
- It sends each lane `Accept { start, entries, cut }`, with entries drawn only from
  `issued`.
- It marks entry `i` chosen iff `i-1` is chosen and, for every `E ∈ voters(i)`, a majority
  of `E` has `Accepted { len ≥ i+1 }` at this ballot.
- It answers each ticket with `outcome(...)`.

`propose` of a link is how reconfiguration and termination happen. There is no other
entry point.

### 2.4 Rust ownership of policy (not kernel)

These stay in the shell and appear in no safety theorem:

- **Spare choice.** `placement::spare` (`src/stream/placement.rs`), when detection fires
  (`lane_timeout`, `NotFound`, retired, key drift; TJ §5.2), and the timing of
  `propose(Reconfigure)`. One optional policy: pre-copy a learner lane first, then propose
  the link when that lane is within one run of the tail. This keeps healthy moves at `n`
  caught-up copies (see D2).
- **Repairer idle test** (`idle_ms ≥ idle_after`, TJ §5.6 step 3). The repairer then calls
  the ordinary `seal` and `propose`.
- **Locate.** `Chain` from the roster, verified against the anchor (G9/G10 layer).
- **Certificate piggyback** (G10). It is opaque bytes beside `Accept`, outside `KRequest`.
  The `certified` fields of `Request::Seal/Sync/Append` and `State::learns`
  (`src/stream/keeper/state.rs:884-901`) leave the kernel request.

### 2.5 Deleted, merged, moved

| # | Mechanism (where) | Verdict | Which G would need it; why not |
| --- | --- | --- | --- |
| D1 | `Refusal::Stale { links }` (`src/stream/wire.rs:441-444`), `chain::stale` (`src/stream/keeper/chain.rs:103-106`), `State::stale` (`keeper/state.rs:871-880`), `Request::Seal.chain_head`, `Chosen::Stale` (`proposer/recovery.rs:35-41`), `Stream::learn` and the "uncertified `Reconfigure`" corner of TJ §5.5 (`writer/mod.rs:330-353`) | **Delete.** A keeper always promises while it holds a log. A keeper without one (`Gone`) reports its committed chain index. | None. S119 says outright: "`Stale` never fires there. Safety does not rest on it" (`README.md:142-143`). Promising a stale proposer is safe: any majority of a committed link's outgoing ensemble contains a holder of that link (two-majority rule), so the winner names the new ensemble, and the named-ensembles rule then forces its majority. The load-bearing rule is the one that stays: **no vote without a log**. |
| D2 | Barrier and signed admission: `State::{hold, holds_tail, may_link, raise, release, joining, assigned}` (`proposer/append.rs:534-606`), `barrier`/`probe` (`writer/reconfigure.rs:762-893`), `chain::may_admit` (`keeper/chain.rs:93-96`), `Chain::admission`, `Statement::Admission`, the `admission` field of `Reconfigure` | **Delete** (OD-A1). Replaced by the keeper accept precondition "a `Reconfigure` naming me needs `complete`", plus the optional pre-copy policy (§2.4). | G4 two-copies holds without it (S119: "`TwoCopiesAfterChange` then holds even without the barrier", `README.md:180`). The joiner accepts the link only at its tail (contiguity) and only if complete, so every voter of the new ensemble that holds the link holds the full ledger. The signature proves nothing the transport and the `Enrollment` share do not (GL #16). |
| D3 | `(head, chain_head)` publication pair: `publication_cut` (`keeper/chain.rs:45-57`), `State::cut_link` (`proposer/append.rs:520`), `Recovery::head_link` (`recovery.rs:393`), `CatchUp::cut` (`proposer/reconfigure.rs:74`), `sync_head_valid` (`keeper/rules.rs:148`) | **Merge** into one entry-index `cut` | The rule only guards an inconsistency the representation creates |
| D4 | Rank triple `outranks(synced, tail, chain_tail)` (`writer/decision.rs:44-70`) | **Merge** into `(synced, len)` | Same order on prefixes; one fewer key |
| D5 | `CloseSelection`, `Recovery::adopt(.., close)`, `is_closed`, `closed_cut`, `advances_closed_floor`, `seal_stream_as(.., close)` (`writer/mod.rs:297-376`, `proposer/recovery.rs:256-318`), `delete_stream` sealing at `promised + 1` without the caller's epoch (`writer/mod.rs:913-943`) | **Fold** into `Replicate::propose(Link::End{size})` under the caller's ballot (GL OD-4) | G8 needs one terminal link. The seal does not need to know about termination. |
| D6 | `Io::current_fence` extra `Check` round (`writer/mod.rs:954-967`) | **Delete** (OD-A3). `Fenced { current }` reports the highest promise in the refusals already received. | The bug in `0dfab407` was in exactly this call (`writer/append.rs:326-328`): it resolved the wrong ensemble for the extra round. RTDB uses `current` only as `competing_seal` (RTDB §4.2 "Takeover"), and a stale value costs one more `Fenced`. |
| D7 | `SealPolicy` (`writer/mod.rs:65-67`) | **Delete** (GL #12) | — |
| D8 | `Slot::{First, Second, Third}`, `[KeeperId; 3]`, `QUORUM = 2`, `Effects::{Pair, Round}` (`proposer/mod.rs:23-69`, `writer/decision.rs:4`) | **Generalize** to `Ensemble` and `Effects::Send(Vec<Send>)` (GL OD-2) | Artefacts of `n = 3` |
| D9 | `Request::Join` as a separate request (`keeper/state.rs:692`, `writer/reconfigure.rs:718-736`) | **Fold** into the first `Accept` (sync from the floor), which carries the genesis, all links and the leaves below the floor | The log already contains every link, and the sync already carries the leaves (TJ §5.3 step 3) |
| D10 | Bookmark/replay in seal adoption (`proposer/recovery.rs:189-221`, `rules.rs:416-422`) | **Delete** (GL OD-6) | — |
| D11 | `Recovery::adopt`'s check against `Delete`, and `refusal()`'s special `Deleted` (`proposer/mod.rs:243-248`) | **Fold** into `valid_next` (after `End`, only `Seal`/`Reconfigure`) and `KRefusal::Ended` | G8 |
| D12 | Timed reservation gating links (`proposer/append.rs:602-604`) | **Move out** with timed originals (GL OD-1) | — |
| D13 | `writer/recovery.rs` as a whole (`choose`/`adopted`/`uncommitted` loops) | **Merge** into the `Seal` machine | The protocol lives in the shell today, unproved |
| D14 | `writer/decision.rs` scalar predicates (`acknowledged`, `covers`, `seal_quorum`, `committed_across`, `reports_fenced`) | **Merge** into `authority::majority/voters` and `Replicate::outcome` | Each is a fragment of one per-entry commit rule |
| D15 | `close_resealed` special path (`proposer/append.rs:278-308`) | **Merge** into `outcome` (an entry of the old ballot reports `Ok` iff the new seed holds it, `Definite(Fenced)` iff it lies past the new seed) | G3/G2.5 law, not a special case |

The opening path (`writer/opening.rs`, `keeper/state.rs:1096-1147`) also moves out of this
boundary, under GL OD-7. Nothing here depends on it.

Kept, and why:
- **`Fetch`:** the winner's uncommitted suffix must be read under the promise.
- **`Discard`/`Departed`:** this is maintenance (G14), and its only kernel footprint is
  `live = false`.
- **The domain rule:** it moves from best effort (`preserves_failure_domains`,
  `writer/authority.rs:382-401`) into `valid_next`.

---

## 3. Core laws (Lean) and the model structure

### 3.1 Model

New directory `verification/lean/Logkeeper/Kernel/`. The old `Kernel.lean` is deleted
first (GL #25).

- **`Kernel/Entry.lean`:** `Ballot`, `Link`, `Entry`, `records`, `links`, `apply`,
  `gov`, `voters`, `epochAt`, `WellFormed` (`valid_next` folded over the log), and the
  domain rule `DomainOK (zone) (E) := ∀ z, (E.filter (zone · = z)).length ≤ f`. These
  restate the entry section of `StreamReconfiguration.lean:22-103` and generalize
  `Fin 3` to `List M`. `JournalRefinement.Majority` is already generic
  (`JournalRefinement.lean:11`).
- **`Kernel/Keeper.lean`:** `Keeper`, `Request`, `Reply`, and `Keeper.step : Keeper →
  Request → Keeper × Reply` (total). Also `Keeper.votes` (the durable vote history) as in
  `DurableAcceptor.State.votes`.
- **`Kernel/System.lean`:**
  - `System := { keepers : M → Keeper, issued : Ballot → List Entry, seed : Ballot → Option (List Entry), net : Multiset Msg }`.
  - Actions:
    - `deliver` (keeper step on a message in `net`);
    - `lose`/`dup` (network);
    - `crash` (volatile state only; durable fields persist, A-store);
    - `sealDone b seed`, which requires the quorate-on-named-ensembles evidence in
      `net` replies;
    - `issue b es`, which requires `seed b ≠ none` and appends to `issued b`;
    - `send b k start c`, where the entries are a slice of `issued b`.
  - Definitions:
    - `Holds s b k h := ∃ log, (s.keepers k).votes b log ∧ h <+: log`;
    - `Chosen s b h := ∀ i < h.length, ∀ E ∈ voters g h i, Majority E (Holds s b · (h.take (i+1)))`;
    - `Committed s h := ∃ b, Chosen s b h`.
- **`Kernel/Laws.lean`:** the theorems in section 3.2.
- **`Kernel/Seal.lean` and `Kernel/Replicate.lean`:** the machines as Lean functions
  (`advance : M → Event → M × Effects`), with refinement theorems into `System`
  (section 3.3).

### 3.2 Laws, stated for Lean

The ambient is `Reachable s`, from `init g` where genesis ensemble `g` satisfies
`DomainOK`. `s ⟶* s'` is the reflexive-transitive step closure. `seedOf b` is the seed
that `sealDone` installed.

```lean
-- G1: one history, across any number of seals and Reconfigure links (generalizes
--     StreamReconfiguration.committed_entries_agree_across_reconfiguration, which today
--     takes PrefixAgreement.Rules for one link as hypotheses rather than deriving them).
theorem one_history (r : Reachable s) (c₁ : Committed s h₁) (c₂ : Committed s h₂) :
    h₁ <+: h₂ ∨ h₂ <+: h₁

-- G1: never rewound or rewritten (votes are durable; Chosen is monotone in votes).
theorem committed_stable (r : Reachable s) (t : s ⟶* s') (c : Committed s h) : Committed s' h

-- G1: every keeper's committed prefix is a prefix of a committed history.
theorem keeper_cut_committed (r : Reachable s) (k : M) :
    Committed s ((s.keepers k).log.take (s.keepers k).cut)

-- G1: at most one record per LSN and one link per chain index (corollaries of one_history
--     via records/links projections; existing link_takes_no_lsn).
theorem one_record_per_lsn  (r) (c₁ : Committed s h₁) (c₂ : Committed s h₂) (x : Nat) :
    (records h₁)[x]? = none ∨ (records h₂)[x]? = none ∨ (records h₁)[x]? = (records h₂)[x]?
theorem one_link_per_index  (r) (c₁ c₂) (j : Nat) : -- same over `links`

-- G2.1: a completed seal's seed covers every history committed when it was invoked.
theorem seal_covers (r : Reachable s₀) (t : s₀ ⟶* s) (done : s.seed b = some seed)
    (invokedAfter : s₀.promisedNone b) (c : Committed s₀ h) : h <+: seed

-- G2.2: after seal b completes, every later commit at a ballot below b, or at another owner
--       of the same epoch, is a prefix of b's seed (nothing new commits from them).
theorem fenced_after_seal (r : Reachable s) (done : s.seed b = some seed) (t : s ⟶* s')
    (c : Chosen s' b' h) (below : b'.epoch < b.epoch ∨ (b'.epoch = b.epoch ∧ b' ≠ b)) :
    h <+: seed

-- G2.3: a keeper's log at ballot b is a prefix of issued b, and issue needs seed b.
theorem votes_follow_issuer (r) : (s.keepers k).votes b log → log <+: s.issued b ∧ ∃ sd, s.seed b = some sd ∧ sd <+: log

-- G2.4: at most one owner per epoch completes a seal (same-epoch restart is fenced).
theorem one_owner_per_epoch (r) (d₁ : s.seed b₁ ≠ none) (d₂ : s.seed b₂ ≠ none)
    (same : b₁.epoch = b₂.epoch) : b₁ = b₂

-- G2.5: a Fenced report is definite.
--   FencedReport s b i := Majority (gov g (s.issued b) i) (promised > b)
--                       ∧ ∀ k, ¬ Holds s b k ((s.issued b).take (i+1))
--                       ∧ ¬ InFlight s b i
theorem fenced_is_definite (r) (rep : FencedReport s b i) (t : s ⟶* s') (withhold : NoResend b i t) :
    ∀ h, Committed s' h → ¬ ((s.issued b).take (i+1) <+: h ∧ epochAt h i = some b.epoch)

-- G3 (authority part): an old-ballot entry adopted by a later seal is committed; one past
-- the seed's length is definitively fenced (replaces close_resealed's comments with a law).
theorem adopted_is_committed (r) (done : s.seed b = some seed) (sealChosen : Chosen s b seed)
    (i < seed.length) : Committed s (seed.take (i+1))

-- G4: across any number of Reconfigure links, a majority of the tip ensemble holds every
--     committed entry with a complete ledger. Generalizes two_copies_after_change and
--     admission_transfers_prefix (StreamReconfiguration.lean:383-418) from one change of
--     [a,b,c] to arbitrary n and arbitrary chains.
theorem majority_holds (r) (c : Committed s h) (tip : Committed s C) (longest : ∀ h', Committed s h' → h' <+: C) :
    Majority (gov g C C.length) (fun k => h <+: (s.keepers k).log ∧ (s.keepers k).complete)

-- G4 domain: every ensemble named by a committed history satisfies the domain rule.
theorem domains_hold (r) (c : Committed s h) (j ≤ h.length) : DomainOK zone (gov g h j)

-- G4 consequence under A-loss(f) ∧ A-domain: losing any f members, or any one domain,
-- leaves a holder of every committed entry (pure combinatorics over majority_holds).
theorem survives_f_or_one_domain (maj : Majority E holds) (dom : DomainOK zone E)
    (lost : (E.filter lostP).length ≤ f ∨ ∃ z, ∀ m ∈ E, lostP m → zone m = z) :
    ∃ m ∈ E, holds m ∧ ¬ lostP m

-- G8: End is terminal for records; only Seal/Reconfigure links may follow it.
theorem end_terminal (r) (c : Committed s h) (hEnd : h[i]? = some (.link (.end_ z)))
    (c' : Committed s h') : (records h').length ≤ z ∧ ∀ j > i, ∀ e, h'[j]? = some e → e.isSealOrReconfigure

-- G14.1 (safety half): Replicate actions never change a promise.
theorem replicate_preserves_promises (st : ReplicateStep s s') : ∀ k, (s'.keepers k).promised = (s.keepers k).promised

-- No minority recovery: sealDone requires Majority of every named ensemble.
theorem seal_needs_majorities (r) (done : s.seed b = some seed) (E ∈ named g known seed) :
    Majority E (fun k => (s.keepers k).promised ≥ b)
```

Liveness, as enabledness in Lean and fairness in TLC:

```lean
-- G13.2: if no keeper of any named ensemble holds a promise above b and a majority of each
--        named ensemble delivers, a finite step sequence completes seal b.
theorem seal_obstruction_free (r) (quiet : NoHigherPromise s b) (resp : ResponsiveMajorities s) :
    ∃ s', s ⟶* s' ∧ s'.seed b ≠ none ∧ Chosen s' b (s'.seed b).get!
-- G13.5: each machine's measure strictly decreases on every non-stuttering event.
theorem seal_measure_decreases : Seal.advance m e = (m', eff) → eff ≠ .pending → μ m' < μ m
```

### 3.3 Refinement of the machines (closing the known gap)

FI lists no proof that the election, copy and reconfiguration machines, driven as a whole,
refine a Lean step relation (`formal-inventory.md:74`). The kernel closes it with three
theorems over the Lean images of the Rust machines (linked in section 4.3):

```lean
-- An abstraction from machine state + System to System, with an invariant Inv.
theorem seal_refines (inv : Inv m s) (adv : Seal.advance m e = (m', eff)) :
    ∃ s', s ⟶* s' ∧ Inv m' s' ∧ EffectsRealizable eff s'
theorem replicate_refines (inv : Inv m s) (adv : Replicate.advance m e = (m', eff)) :
    ∃ s', s ⟶* s' ∧ Inv m' s' ∧ EffectsRealizable eff s'
theorem outcome_sound (inv : Inv m s) :
    (Replicate.outcome m t = some (.ok last)  → Committed s ((s.issued m.ballot).take (idx last + 1))) ∧
    (Replicate.outcome m t = some (.definite e) → NothingOfTicketCommitted s t) ∧
    (Replicate.outcome m t = some .unavailable → True)
```

`Inv` includes the following:
- every send's entries are a slice of `issued b`;
- an `Accept` to a lane whose last known `cut` is `c` starts at `≤ c` (sync) or at its
  `len` (append);
- the per-entry chosen index equals `Chosen` over acknowledged lengths;
- after `FencedReport`, no lane is sent entry `i` (the withhold rule,
  `proposer/append.rs:784-791`, becomes an invariant rather than a comment).

Reconfiguration needs no theorem of its own. `Writer::reconfigure` calls
`Replicate::propose(Link::Reconfigure)`, and `replicate_refines` covers it.

### 3.4 Existing Lean files: keep, restate or retire

| File | Verdict |
| --- | --- |
| `PrefixAgreement.lean`, `DurableAcceptor.lean` | **Keep.** `Kernel.System` instantiates `PrefixAgreement.Ledger` per configuration segment, and `one_history` is proved by strong induction on ballots, re-using `later_ballot_inherits_chosen_prefix` per segment. |
| `JournalRefinement.lean` | **Keep `Majority`, `majorities_overlap`.** Delete the `Kernel.Step` use at lines 133–194 (GL #25). |
| `Kernel.lean` | **Retire** (GL #25). Its namespace is reused. |
| `StreamReplacement.lean` | **Retire** (GL #24). Drop its import from `StreamTrace.lean:1` and `Logkeeper.lean:14`. |
| `StreamReconfiguration.lean` | **Restate.** The entries/rank/hand-off sections (lines 22–418) become lemmas of `Kernel/Entry.lean` and `Kernel/Laws.lean`, and `committed_entries_agree_across_reconfiguration` becomes a corollary of `one_history`. The certificate lemmas (lines 168–196) move to the attestation layer (G10). The stream-ID lemmas (lines 420–490) move to the identity layer (G7). The cut lemmas (lines 140–166) move to G10, since the verifier bound stays. |
| `StreamJournal.lean` | **Restate** on `Kernel.Keeper`. It models records only, with `KeeperId := Fin 3` (line 10) and rank `(synced, tail)`, and it is subsumed. Its linked definitions (`SealAllowed`, `MayAppend`, `Covers`, `QuorumAccepted`, …; `verification/link/inventory.md`) are re-linked to `Kernel.Keeper.step` projections. `tombstone_is_terminal` is replaced by `end_terminal`. |
| `StreamRecovery.lean` | **Restate partly.** The epoch-run machinery (`Run`, `Describes`, lines 14–82) is replaced by `epochAt` over links. `recover_reply_exact` and the dispatch lemmas stay for `Fetch`. |
| `StreamProposer.lean` | **Keep** (ticket and driver dedup), generalized from `Fin 3` slots to keeper IDs. |
| `StreamIO.lean`, `StreamAsync.lean`, `StreamWriter.lean`, `StreamRpc.lean`, `StreamHead.lean`, `StreamRead.lean`, `StreamWAL.lean` | **Out of this boundary.** They belong to G3/G5/J6. They should later be re-based on `Kernel.Keeper`, since they model the records-only keeper. |

---

## 4. Rust shape

### 4.1 The verified kernel (pure, sans-IO)

| Module | Contents | From |
| --- | --- | --- |
| `history/src/authority.rs` (new) | `majority`, `governing`, `voters`, `epoch_at`, `valid_next` (domain rule, `End` rules) | the four copies in §2.3; `writer/authority.rs:382-401` |
| `src/stream/keeper/kernel.rs` (new) | `KState`, `KRequest`, `KReply`, `step` | `keeper/rules.rs::decide` (Seal/Sync/Append/Recover arms, lines 384–580); `keeper/chain.rs` free predicates; acceptance logic now inside `keeper/state.rs::plan_append/plan_sync` (lines 1229–1460) |
| `src/stream/proposer/seal.rs` (new) | `Seal: Operation` | `proposer/recovery.rs` (Election, Recovery, SyncLane), `writer/recovery.rs` |
| `src/stream/proposer/replicate.rs` (new) | `Replicate`, `outcome` | `proposer/append.rs` State, `writer/decision.rs`, `writer/batch.rs`, `proposer/mutation.rs`'s refusal fold |
| `src/stream/proposer/mod.rs` | generic `Effects`, `Event`; ticket matching unchanged | as today, minus the `Slot` enum |

**Kernel discipline.** Kernel functions take and return plain data. They have no
`async`, no locks, no clocks and no `Bytes` I/O; payloads are opaque. Record payloads are
represented in specs by digest only.

### 4.2 The shell (thin, async)

| Shell file | Keeps |
| --- | --- |
| `src/stream/proposer/driver.rs` | Runs any `Operation` over the transport with tickets and deadlines (unchanged, 105 lines) |
| `src/stream/keeper/state.rs`, `wal*.rs` | Applies `KDelta` to the WAL and records, fsyncs, then sends `KReply`. No decisions. |
| `src/stream/writer/mod.rs` | Stream cache, locate, contract verbs → `Seal`/`Replicate` calls, waiter channels |
| `src/stream/writer/append.rs` | Turns contract `append` into `propose` + waiting on tickets; no outcome logic (today 735 lines with outcome logic; `885c11f4` and `0dfab407` both patched it) |
| `src/stream/writer/reconfigure.rs` | Detection and spare policy, optional pre-copy lane, `propose(Reconfigure)`, stats. Shrinks from 1032 lines to policy only. |

**Gate for thinness** (a CI grep): the names `majority`, `voters`, `governing`,
`epoch_at`, `outcome`, `rank` and `Promise`/`Accept` construction must not appear under
`src/stream/writer/` except as calls into the kernel. No `JournalError::Fenced` is
constructed outside `replicate.rs` and `seal.rs`.

### 4.3 Verus laws and Verus-to-Lean links

Verus areas, restated: each area verifies the production function against a `spec fn`,
and that spec is what the link translates.

| Area | Verified function(s) | Laws (each with a mutation control in `area.json`) |
| --- | --- | --- |
| `stream_authority` (new; replaces the `stream_chain` chain-rule laws) | `governing`, `voters`, `epoch_at`, `valid_next`, `majority` | two majorities intersect (generic `n`); `voters` of a `Reconfigure` = both sides; one slot changes; domain rule; nothing but `Seal`/`Reconfigure` after `End` |
| `stream_keeper` (restated) | `kernel::step` | promise admits only a strictly higher epoch or the identical ballot; accept needs the identical promise; sync keeps `log[..cut]`; same-ballot overlap is identical; `cut` monotone and `≤ len`; a joiner link needs `complete`; `!live` never votes |
| `stream_proposer` (restated) | `Seal::advance`, `Replicate::advance`, `outcome` | seal completes only quorate on every named ensemble; winner = max `(synced, len)`; chosen index = per-entry `voters` majorities, prefix-closed; `Fenced` ⇒ fence majority ∧ no holder ∧ no in-flight ∧ withheld; `decreases` measure on both machines |
| `stream_writer` | **Retire.** Its laws move to `stream_proposer` (`acknowledged`, `outranks`) or to G5 (`fresh_sample` and the other head predicates). | — |
| `stream_append_batch` | Re-point to `outcome` (exact coverage of a ticket span) | `ok_covers_whole_span`, `retry_verifies_overlap` |

Link equivalences, added to `verification/link/specs.json` and `Equivalences.lean`:

| Verus spec | Lean definition |
| --- | --- |
| `authority::majority` | `JournalRefinement.Majority` (count form) |
| `authority::governing` | `Kernel.gov` |
| `authority::voters` | `Kernel.voters` |
| `authority::epoch_at` | `Kernel.epochAt` |
| `authority::valid_next` | `Kernel.ValidNext` |
| `kernel::spec_step` | `Kernel.Keeper.step` |
| `seal::spec_rank` | `Kernel.Rank` |
| `seal::spec_advance` | `Kernel.Seal.advance` |
| `replicate::spec_chosen` | `Kernel.Replicate.chosenIndex` |
| `replicate::spec_outcome` | `Kernel.Replicate.outcome` |

The translator already maps `Seq` to `List`, `Map` to option-valued functions, and enums
to inductives (`verification/link/README.md`, "Representations"). Keeper IDs are `u128`
and map to `Nat`. Any construct it cannot translate is recorded as **Open** in
`inventory.md`, following the existing convention. The 38 existing scalar equivalences
covered by the restated functions are replaced; their controls are re-pointed in
`controls.json`.

**Chain of evidence.** Rust function ⊨ Verus `spec fn`, which =link= the Lean machine,
which ⊑ `Kernel.System` (by `*_refines`), which ⊨ G1/G2/G4/G8 (by `Kernel/Laws.lean`).

---

## 5. Evidence besides proofs

### 5.1 Simulation trace replay (differential)

The seeded simulator (`src/stream/keeper/simulation/{recovery,reconfigure,repair,combined}.rs`)
emits one row per kernel call:
- `(keeper, KState digest before, KRequest, KReply, KDelta)`;
- `(machine, event, effects)`.

A Lean executable (`verification/lean/check_kernel_trace.lean`, a sibling of
`check_stream_trace.lean`) re-runs `Kernel.Keeper.step`, `Seal.advance` and
`Replicate.advance` on each row and requires equal outputs. It also evaluates `Committed`
on the replayed durable state and asserts `one_history`, `majority_holds` and
`fenced_is_definite` at every row.

`run_stream_traces.py` is extended in its existing style: it records the corpus, replays
it, then mutates real rows so that each guard rejects exactly one control. Its fixed view
columns `e0,e1,e2` (`verification/lean/run_stream_traces.py:23`) become a variable-length
ensemble.

### 5.2 TLC (Study 119)

Keep `NoFork`, `NoCommittedFenced` and `TwoCopiesAfterChange` (`README.md:151-158`).
Change and add the following:
- **Drop `JoinerHoldsHistory`'s barrier form.** It becomes `VoterHoldsLedger`: every keeper
  that holds a `Reconfigure` naming itself holds a complete ledger. Add leaves below the
  floor to the endgame model; S119 says the current model leaves them out.
- **New scenario `stale-proposer`:**
  - ensemble moves `[1,2,3] → [1,2,4] → [1,4,5]`;
  - keepers 2 and 3 are discarded;
  - a proposer that knows only `[1,2,3]` seals.

  With "no vote without a log", `NoFork` holds. Its control `departed-promises` lets a
  `Gone` keeper promise an empty view, and must fork.
- **New scenario `end-then-repair`:** `End{z}`, then a repair seal and a `Reconfigure`.
  Invariant: no record above `z`.

### 5.3 Negative controls (each must fail at the named layer)

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | `voters(Reconfigure)` returns only the old ensemble | Verus `stream_authority`; TLC `link-outgoing-only`; Lean `one_history` proof breaks; trace replay `NoFork` |
| N2 | Seal completes on the known ensemble only (skip named ensembles) | Verus `stream_proposer`; TLC `seal-chain-head-only` |
| N3 | Rank by `(synced, |records|)` (ignore links) | Verus; Lean `tail_alone_misses_a_link` witness; TLC |
| N4 | Promise admits an equal epoch with another owner | Verus `stream_keeper`; link control; Lean `one_owner_per_epoch` |
| N5 | `Fenced` reported while a lane is in flight, or with one fence | Verus `outcome`; TLC `NoCommittedFenced`; trace replay |
| N6 | Remove the withhold rule (send pending entries to unfenced lanes after a fence majority) | Lean `Inv` breaks; TLC `NoCommittedFenced` |
| N7 | Accept a `Reconfigure` naming self without `complete` | Verus `stream_keeper`; TLC `VoterHoldsLedger` |
| N8 | A `Gone` keeper promises | TLC `departed-promises`; Verus `stream_keeper` |
| N9 | Sync with `start > cut` replaces committed entries | Verus `stream_keeper`; Lean `keeper_cut_committed` |
| N10 | Count a record after an uncommitted link (drop prefix closure) | Verus `stream_proposer`; TLC |
| N11 | `valid_next` skips the domain rule | Verus `stream_authority`; Lean `domains_hold` |
| N12 | A record accepted after `End` | Verus; TLC `end-then-repair` |
| N13 | `Seal` returns before its `Seal` link is chosen | Lean `seal_covers` composition with G5; simulation linearizability check (`journal_contract::conformance::history::linearizable`, used at `simulation/mod.rs:22-26`) |
| N14 | Shell constructs `Fenced` (re-introduce `current_fence`) | CI thinness grep |

---

## 6. Implementation steps (ordered; file ownership; gates)

Each step has disjoint file ownership, so that parallel agents do not collide. A step
starts only after its predecessors' gates pass.

| Step | Owns | Work | Acceptance gate |
| --- | --- | --- | --- |
| **K0** Lean deletions | `verification/lean/Logkeeper/{Kernel,StreamReplacement,StreamTrace,JournalRefinement}.lean`, `verification/lean/Logkeeper.lean`, TLA `replacement` scenario | Delete `Kernel.lean` and `StreamReplacement.lean`; strip `Kernel.Step` from `JournalRefinement.lean:133-194`; drop the imports | `lake build` green; axiom audit (`propext`, `Classical.choice`, `Quot.sound` only); link runner green |
| **K1** Lean kernel model and laws | `verification/lean/Logkeeper/Kernel/*.lean` (new) | §3.1–3.2, and §3.3 statements against Lean machine definitions | No `sorry`; standard axioms; `#guard` witnesses for N1/N3/N4 counterexamples; `committed_entries_agree_across_reconfiguration` re-derived as a corollary |
| **K2** TLC probes | `verification/119-stream-journal/*` | `stale-proposer`, `departed-promises`, `VoterHoldsLedger` with leaves, `end-then-repair`; drop the barrier from the endgame spec | Every invariant holds on the spec; every control fails at its expected invariant (`run.py`) |
| **K3** Shared authority, generic `n` | `history/src/authority.rs` (new), `history/src/chain.rs`, `history/src/lib.rs`, `verification/verus/stream_authority/` (new) | Implement §2.3; `history` chain verification calls it | `cargo test -p journal-history`; Verus `stream_authority` ≥ all functions verified with controls failing; links `link_governing`, `link_voters`, `link_epoch_at`, `link_valid_next` |
| **K4** Keeper kernel and wire | `src/stream/keeper/kernel.rs` (new), `keeper/rules.rs`, `keeper/chain.rs`, `keeper/state.rs`, `src/stream/wire.rs`, `src/stream/codec*` | `Promise`/`Accept`/`Fetch` and the `step` deltas; delete `Stale`, `may_admit`, `publication_cut`, `sync_head_valid`, `Join` (folded); hard cutover of the wire version | Keeper unit tests; Verus `stream_keeper` on `step`; `link_keeper_step`; keeper-row trace replay (§5.1) green and controls N4/N7/N8/N9 failing |
| **K5** Seal machine | `src/stream/proposer/seal.rs` (new), `proposer/recovery.rs` (delete), `writer/recovery.rs` (delete), `proposer/mod.rs` | §2.3 `Seal`; generic `Effects` | Verus `Seal::advance` laws + `decreases`; `link_seal_advance`, `link_rank`; simulation `recovery.rs` green; N2/N3 fail |
| **K6** Replicate machine | `src/stream/proposer/replicate.rs` (new, from `append.rs`), `proposer/append.rs` (delete), `proposer/mutation.rs`, `writer/append.rs`, `writer/batch.rs`, `writer/decision.rs` (delete), `verification/verus/{stream_proposer,stream_append_batch,stream_writer}` | `outcome` owns `Ok`/definite/`Unavailable`; `close_resealed` folded; `current_fence` deleted | Verus `outcome`/chosen laws; `link_outcome`, `link_chosen`; `writer/tests/batch.rs` green; N5/N6/N10/N14 fail |
| **K7** Reconfiguration as policy | `src/stream/writer/reconfigure.rs`, `src/stream/placement.rs`, `src/stream/repair*` | Delete barrier/probe/admission/hold; keep detection, spare and pre-copy policy; repairer uses `seal` + `propose` | Simulation `reconfigure.rs`, `repair.rs` green; TLC `VoterHoldsLedger`; FI line 74 item removed; `writer/reconfigure.rs` contains no quorum/rank/outcome code (thinness grep) |
| **K8** `End` link (with the G8 boundary owner) | `src/stream/writer/mod.rs` (`delete`/`close_at` paths), `history/src/chain.rs` Close/Delete, `contract/src/lib.rs` `delete` doc | `propose(End{size})` under the caller's ballot; `Close`/`Delete` kinds removed | Contract conformance tests; N12 fails; RTDB `close_at` semantics restated in TJ |
| **K9** Docs and inventory | `verification/target-journal.md` §3.1, §4.3, §4.5, §5.3–5.5; `verification/formal-inventory.md`; `verification/link/inventory.md`; `verification/verus/README.md` | Rewrite to the kernel; fix the FI area count (GL §6) | Inventory rows = harness declarations; FI rows cite `Kernel.*` theorems |

The order is forced:
- K1 before K3–K6, so that the Rust specs are written against existing Lean definitions;
- K4 before K5 and K6 (wire);
- K6 before K7 (the barrier code lives in `append.rs`).

---

## 7. Owner decisions

**OD-A1. Delete the reconfiguration barrier and the signed admission.**

What changes:
- TJ §5.3 step 4 and §5.3's "Full history before effect";
- RTDB lines that promise "admission waits about one round trip at the barrier" and "A
  `Reconfigure` waits for outstanding timed reservations";
- the RTDB G1/G6 row "a `Reconfigure` link admits a spare only once it holds the full
  history".

Options:
- (a) keep the barrier and the signature;
- (b) keep the barrier, drop the signature (GL #16);
- (c) drop both. A keeper accepts a `Reconfigure` naming itself only with a complete
  ledger, and the writer may pre-copy as policy.

**Recommend (c).**
- Safety is unchanged: S119 already shows two copies without the barrier, and the joiner's
  ledger rule covers leaves.
- The RTDB sentence stays true when reworded as "a spare *votes* only once it holds the
  full history".
- The cost is a healthy move that proposes the link before the learner is caught up. That
  move has `n-1` caught-up members until the joiner accepts the link, which lasts at most
  one run with the pre-copy policy.
- The gain: about 400 lines of shell control flow (`writer/reconfigure.rs:762-893`,
  `proposer/append.rs:534-606`), one signed statement kind, and the one-RTT append stall,
  all removed.

**OD-A2. Delete the `Stale` refusal; "no vote without a log" stays.** This changes TJ §5.5.

Options:
- (a) keep `Stale` with links;
- (b) always promise, re-rank over named ensembles, and have `Gone { chain_cut }` drive
  locate.

**Recommend (b).** S119 notes that safety never rested on `Stale`. Option (b) removes the
TJ §5.5 corner case of an uncertified `Reconfigure` held by one member, and a refusal kind.
It must land together with the K2 `stale-proposer` probe.

**OD-A3. `Fenced { current }` means "an epoch that fenced you", not "the newest quorum
promise".** This changes the contract doc of `Fenced`, `contract/src/lib.rs:166`, in spirit
only; the text already says "A higher epoch has sealed".

Options:
- (a) keep the extra `Check` round;
- (b) report the highest promise seen in the refusals.

**Recommend (b).** RTDB computes `max(state.epoch, last_allocated, competing_seal) + 1`
(RTDB §4.2), so a lower `current` costs at most one retry. The extra round caused
`0dfab407`.

**OD-A4. What may follow `End`.**

GL G8 says both "no epoch extends the stream" and "membership changes stay allowed until
fully trimmed". A repairer cannot reconfigure without sealing.

Options:
- (a) nothing follows `End`, and an ended stream is never repaired;
- (b) only `Seal` and `Reconfigure` links follow `End`, with no records.

**Recommend (b)**, and restate G8 as "no *record* extends the stream".

**OD-A5. `Seal` link body.**

Options:
- (a) `{proposal, identity}` as today (TJ §4.3);
- (b) `{proposal}` only. The promise still binds the transport identity, so G2.4 and A-fresh
  are unchanged.

**Recommend (b)** unless RTDB A7 "seal identity" is read as an audit requirement on the
chain. In that case (a) is kept as an inert field, with no law. This is GL #18.

**OD-A6. Generic `n` inside the authority kernel now** (GL OD-2). Recommend yes:
- `Ensemble = Vec<Member>` and `majority(n, count)`;
- the wire carries `n` from the genesis;
- deployment stays `n = 3` until GL OD-2 deployment (c) is chosen.

Not owner decisions, but internal simplifications recorded for review:
- the single entry-index cut (D3);
- the `(synced, len)` rank (D4);
- folding `Join` into the first `Accept` (D9);
- `Fetch` kept as the only promise-bound read.
