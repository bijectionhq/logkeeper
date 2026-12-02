# Boundary 1: stream authority (seal, recover, reconfigure). Converged design

2026-12-02. This document merges three independent drafts:
- `drafts/1-authority-minimal.md` (**M**);
- `drafts/1-authority-consumer.md` (**C**);
- `drafts/1-authority-proof.md` (**P**).

> **Revision note (2026-12-02).** Superseded in part by README revision 2: D12 (record entries are leaves) by X20 (abstract payloads); the `Join` rule by X23 (`role`, member-key check, repairers admitted); the ballot binding by X24; `Discard` becomes a kernel request (X22); `Accept` carries `floor` (X27) and no attachment (X26); `Observe` runs the named-ensembles loop (X21). The §6 ownership column is superseded by README G.2/G.2b.

Snapshot: Logkeeper `origin/main` `521ad12d` (read-only at `/Users/sachaichbiah/code/lk-kernel-design`).
RTDB `origin/main:dev/doc/rtdb-multi-writer-driven.md` is cited as **RTDB §n**. Other citations:
- **GL** means `verification/kernel/00-guarantees.md` (G1–G14, OD-1 … OD-10);
- **TJ §n** means `verification/target-journal.md`;
- **FI** means `verification/formal-inventory.md`;
- **S119** means `verification/119-stream-journal/README.md`.

Owner decisions that this boundary adds are **OD-A1 … OD-A8**. Where the drafts agreed, this
design adopts their position. Where they disagreed, I decided on the merits (strongest
guarantee first, then smallest kernel). Section 0.3 records each disagreement and the reason
for the choice. I checked every repository claim used below. I built nothing.

---

## 0. Verified facts and the decision record

### 0.1 Facts this design rests on (each re-checked)

1. **Mutations are bound to `(epoch, identity)`, not to the proposal.**
   - `Request::{Sync, Append, Trim}` carry `epoch` but no `proposal` (`src/stream/wire.rs:121-150`).
   - The keeper's `promised` check compares only epoch and owner identity
     (`src/stream/keeper/rules.rs:364-369`).
   - Only `Seal` compares the proposal (`seal_matches`, `rules.rs:396-399`).

   So G2.3 ("only with the same identity and proposal") holds today only through quorum
   intersection, not as a local keeper rule.
2. **The Lean and Rust seal predicates mean different things.**
   - Lean `SealAllowed` compares identity only (`lean/Logkeeper/StreamJournal.lean:46`).
   - Rust `may_seal` is fed `identical = seal_matches(epoch ∧ owner, stored proposal, requested proposal)`.
   - The link `may_seal ↔ StreamJournal.SealAllowed` (`verification/link/specs.json`, area
     `stream_keeper`) is true of the booleans, but the booleans differ in meaning.
3. **The seal's decisions run in async code that no proof reaches.**
   - `writer/recovery.rs::choose` (lines 21-69) runs `Election`, then fetches links and
     suffixes with direct `io.call`s, then asks missing named-ensemble members one by one under
     `tokio::time::timeout`, and then re-ranks.
   - `writer/mod.rs::seal_stream_as` (lines 297-376) adds epoch comparison, `CloseSelection`,
     the `Stale` follow path and `close_resealed`.
   - `verification/verus/stream_proposer/proof.rs` includes only `proposer/ticket.rs` and
     `writer/decision.rs`.
   - FI "Not covered" lists `Writer::reconfigure` and the repairer.
4. **The verified core is scalar and fixed at `n = 3`.** Examples:
   - `seal_quorum(a, b, c)` and `committed_across(...)` (`writer/decision.rs:137-160`);
   - `reports_fenced(fences, held, sending)` (`decision.rs:165`);
   - `[KeeperId; 3]` across the writer;
   - Lean `KeeperId := Fin 3` (`StreamJournal.lean:10-11`).

   `seal_quorum`, `committed_across` and `reports_fenced` have Verus laws but no Lean link.
5. **The Lean writer is an oracle.**
   - `StreamIO.Next.choose` lets any collected round elect (`StreamIO.lean:330-333`).
   - Links live in a separate abstract model.
     `StreamReconfiguration.committed_entries_agree_across_reconfiguration`
     (`StreamReconfiguration.lean:327`) covers one link, and it takes `Rules`/`RulesAfter` as
     hypotheses rather than deriving them from a step relation.
6. **The two most recent fixes are in this boundary's shell.**
   - `0dfab407` changed one line in `writer/append.rs`: the ensemble passed to `current_fence`
     was looked up at the wrong position.
   - `885c11f4` added exact-coverage gates in `writer/append.rs` and `writer/batch.rs`.
7. **`Stale` carries no safety.**
   - S119: "`Stale` never fires there. Safety does not rest on it" (`README.md:142-143`).
   - A departed keeper keeps its chain and serves chain reads (TJ §5.7). So a proposer can
     always locate the stream through `Chain`, which verifies against the anchor (TJ §5.5
     "Locate").
8. **The barrier matters, but its signature does not.**
   - S119: "`TwoCopiesAfterChange` then holds even without the barrier. The barrier keeps the
     admission true (`JoinerHoldsHistory`), and that matters for leaves below the floor"
     (`README.md:178-182`).
   - Lean `two_copies_after_change` and `admission_transfers_prefix`
     (`StreamReconfiguration.lean:383-425`) use only that the joiner holds the prefix, never a
     signature.
9. **`close_at` fuses an election mode into the seal.**
   - `close_selected` seals at `promised + 1` internally (`writer/mod.rs:403-441`), with
     `CloseSelection` matched inside `choose`.
   - `delete_stream` seals at `promised + 1` without the caller's epoch (`writer/mod.rs:911-943`).
10. **`current_fence` is an extra `Check` round.**
    - It runs in `writer/mod.rs:954-967` and is called from `writer/append.rs:326-328`,
      `seal_stream_as` and `authority`.
    - It computes the maximum promise over a quorum.
11. **`Writer::rebalance` has no production caller.** The only callers are in
    `writer/tests/reconfigure.rs:158-191`.
12. **RTDB depends on unstated seal properties.** All sites are in RTDB `origin/main`:
    - `db/src/multi.rs:681-712`: `Fenced { current }` becomes `competing_seal`.
    - `db/src/multi.rs:600-626`: handoff requires `head == cut.through`, else `Corrupted`.
    - `db/src/multi.rs:664`: a staged restore requires `seal == Lsn(1)`.
    - `db/src/multi/pipeline.rs:1728-1745`: `recover_writer` re-seals its own epoch and
      requires `head ≥ acknowledged`.
    - `db/src/journal.rs:296-333`: racing commissioners call `seal(1)`.
13. **Keepers hold no zone labels today.** Zones live only in the journal-chain roster
    (`history/src/genesis.rs:164-200`), which the writer reads (`writer/authority.rs:382-401`).

### 0.2 Agreements adopted without change

All three drafts agree on the following, and this design adopts them:
- the boundary owns G1, G2, the authority half of G3, the admission and domain half of G4,
  the link rule of G8, G13.2, G13.5, and the safety half of G14.1;
- the rank is `(synced, |entries|)` and replaces the triple
  `(synced, tail, chain_tail)`;
- a `Reconfigure` commits on a majority of both ensembles, and a seal needs a majority of
  every ensemble the winner names;
- one sans-IO `Seal` machine absorbs `Election`, `Recovery`, `SyncLane` and
  `writer/recovery.rs`;
- `Close` and `Delete` fold into `End` under the caller's sealed epoch. `close_at` becomes
  `seal`, then a check by RTDB, then a conditional `end`;
- the admission signature is deleted;
- `SealPolicy`, the bookmark and timed entries leave the seal path;
- `n` is generic in code and proofs now (GL OD-2);
- the domain rule is checked at acceptance (GL OD-3);
- `Kernel.lean` and `StreamReplacement.lean` are deleted.

### 0.3 Disagreements and the choice made

| # | Topic | M | C | P | Chosen | Why |
| --- | --- | --- | --- | --- | --- | --- |
| D1 | Keeper requests | `Promise`, `Accept`, `Fetch`; `Join` folded into the first `Accept` | `Promise`, `Accept`, `Observe` | `Promise`, `Install`, `Accept`, `Join` | **`Promise`, `Accept`, `Fetch`, `Join`** | One `Accept` rule covers sync, append and publication (M, C), because a sync is an accept at `start ≤ cut` and an append is an accept at `start = len`. But M's fold of `Join` contradicts M's own rule "no vote without a log": a spare with no state answers `Gone` to `Promise`, so it can never be promised and then accepted. A learner must exist before its promise, so `Join` stays. `Observe` belongs to G5 (boundary "observation"), not here. |
| D2 | Proposer machines | `Seal` + `Replicate`; a move is `propose(Reconfigure)` plus shell policy | `SealOp` + `Holder` + `ReconfigureOp` | `Seal` + `Epoch`, with the move as a sub-state | **`Seal` + `Holder`, with the move as a `Holder` sub-state (P's structure, C's name)** | The barrier holds the issue order of the same sequence the holder owns, so a separate `ReconfigureOp` would have to share the holder's issue queue. One machine that owns `issued` makes "votes at `b` are prefixes of `issued b`" structural. `Epoch` is already the contract's epoch type, so the machine is named `Holder`. |
| D3 | Barrier | Delete; the keeper accepts a `Reconfigure` naming itself only with a complete ledger; pre-copy is optional policy | Keep, on the joiner's ack, with no signature | Keep (`Holding`), with no signature | **Keep the barrier as a pure guard in `Holder`, with no signature** | M's rule lets the link commit on `{a, b}` while `d` holds nothing, because `d` need not vote. The move then reports done with `n − 1` full copies, and G14's restoration "completes" while the stream is still one loss from losing its last copy. That breaks GL G4's admission rule ("takes effect only after the joiner holds every entry through the link") and RTDB's G1/G6 row (RTDB §4.10). Enforcing it in the commit rule instead (the joiner must vote) would wedge the epoch if the joiner died after the link was issued, because an issued entry cannot be withdrawn within a ballot. The barrier holds the link, not the entry, so it can abort cleanly. Cost: one round trip per move. |
| D4 | `Stale` | Delete | Keep, outside the safety kernel | Keep as a hint (oracle bit in Lean) | **Delete (OD-A2)** | All three agree it carries no safety (fact 7). With it deleted, a stale proposer learns links through the winner's `Fetch` and the named-ensembles loop, or through `Chain` and locate when a majority answers `Gone`. Departed keepers keep their chains (TJ §5.7), so locate always has a verifiable source. One refusal kind, its wire field (`Seal.chain_head`) and the TJ §5.5 uncertified-link corner all go. P's oracle bit proves less than deleting the reply. |
| D5 | `Fenced.current` and the extra `Check` round | Delete the round; report the highest promise in the fencing replies | One pure `fence_from_observations`; T5 also claims `current + 1` is fresh | Keep the round in the shell, restricted (L7b) | **Delete the round. `current` is the maximum promise in the fencing majority's replies, computed by one pure function (OD-A3)** | The `Check` round computes a maximum over a quorum (fact 10). The fencing majority's own replies already are such a quorum, observed during the operation. C's freshness claim (`current + 1` unpromised) is false: a minority may already hold a higher promise. RTDB needs only a witnessed epoch at or above the competitor's seal (RTDB §4.2), and a low value costs one retry. Deleting the round removes the code path of `0dfab407`. |
| D6 | Seal contract (re-seal, exactness, outcome meanings) | Not stated | Adds G2.6 to G2.8 | Not stated | **Adopt C's additions as G2.6–G2.8 (OD-A1)** | RTDB already relies on them (fact 12), and today they hold only because of particular code paths. |
| D7 | Cut representation | One entry index, kernel and wire | Entry index in the kernel; wire keeps `(head, chain_head)` with a link lemma | `Cut { head, chain_head }` | **One entry index `cut`, kernel and wire** | The consistency rule `publication_cut` (`keeper/chain.rs:45-57`) exists only because two counters can disagree. The hard cutover allows a wire change. `head` and `chain_head` are derived from the index. G10 head statements still carry `(size, chain_index)`; that is the history layer's encoding. |
| D8 | What may follow `End` | `Seal` and `Reconfigure` | Nothing; no seal completes | `Seal` and `Move` | **`Seal` and `Reconfigure` links only. The contract `seal` reports `Ended` (OD-A4)** | GL G8 requires G4 to hold for an ended stream that still retains records, and repair needs a ballot. Consumers still see no new epoch, because the contract `seal` on an ended stream returns `Ended` once it has committed the `End`. |
| D9 | `Seal` link body | `{proposal}` | `{proposal}` | Full ballot, identity included | **`{epoch, proposal}` (OD-A5)** | RTDB A7's "seal identity" is the proposal ID ("its proposal ID binds every seal it makes", RTDB §4.2). With one owner per epoch (L8), the proposal names the epoch's author. The transport identity is audit data that transport logs can carry. |
| D10 | Lean structure | Abstract `System` with ghost `issued`/`seed`, plus `*_refines` theorems for the machines | `HonestCommit` hypothesis plus `advance_refines` | The `System` step runs the real machines | **Two layers: abstract `Kernel.System` (laws), and `Kernel.Impl` (keeper `step` + `Seal.advance` + `Holder.advance`) with `impl_refines`** | P's goal (no oracle at the bottom) is met by `impl_refines`. M's layering keeps the laws stable when a machine changes. C's `HonestCommit` is discharged, not assumed. |
| D11 | `Committed` | `∃ b, Chosen` | A keeper's committed prefix | `Chosen` with a set `Q` | **`Committed s h := ∃ b, Chosen s b h`. "Every keeper cut is committed" is a theorem (L3)** | Defining "committed" as a keeper's cut would make G1 rest on keeper honesty. Durable votes are the definition. |
| D12 | Ledger completeness flag | `complete` in keeper state | `complete` on `Accept` (chunk staging) | `ledger_complete` on admission | **No flag in the kernel. A kernel record entry is its leaf (payload digest), so a log is contiguous from genesis by construction. Chunk staging is a storage-refinement obligation** | G6 trims bytes, never entries or leaves (GL G6). Once the kernel log is a log of leaves, "complete ledger" is the same as "holds the log through `p`", and the barrier condition "the joiner accepted through `p − 1`" already says it. |
| D13 | `rebalance` | Not addressed | Delete (OD-A4) | Not addressed | **Delete (OD-A6)** | No guarantee needs it, and it has no production caller (fact 11). |
| D14 | Move visibility to RTDB | Not addressed | Name the case (OD-A5) | Implicit | **State `move_transparent` under A-loss for both ensembles, and correct the RTDB wording (OD-A7)** | A move whose joiner and one other member fail together breaks A-loss for the new ensemble, and appends become `Unavailable`. RTDB §4.10's "observes no moves" holds only under that premise. |
| D15 | Verus area names | `stream_authority`, restated `stream_keeper` and `stream_proposer` | Restated `stream_*` | `kernel_quorum`, `kernel_acceptor`, `kernel_seal`, `kernel_epoch` | **`kernel_authority`, `kernel_keeper`, `kernel_seal`, `kernel_holder`** | One area per kernel module, named after it. The `stream_*` areas that remain belong to other boundaries (section 4.3). |

---

## 1. Guarantees delivered and assumptions

### 1.1 Delivered here

| G | Part delivered by this boundary | Consumer need |
| --- | --- | --- |
| **G1** | All of it, across seals, recoveries, reconfigurations, crashes and partitions: one committed entry sequence; every keeper cut is a prefix of it; links take no LSN; records are contiguous; nothing is rewound; no minority recovery. | R-G3, R-G6, RTDB I2/I3, A1, `journal-regressed` |
| **G2.1–G2.5** | Seal covers every prior acknowledgement; fencing; mutations only under the caller's full sealed ballot; a same-epoch restart is fenced; `Fenced` is definite. | RTDB W1, takeover, activation, A7 |
| **G2.6** (new, OD-A1) | **Own re-seal.** A writer that re-seals its own open ballot gets `h ≥` every `Ok(last)` it received at that ballot. It is not fenced by doing so, and no election runs. | `recover_writer` (fact 12) |
| **G2.7** (new, OD-A1) | **Meaning of `Fenced { current }`.** `current` is an epoch that some keeper of the relevant ensemble promised, with `current > e`, or `current = e` under another owner. It is the maximum over the fencing majority's replies, so it is at least the epoch of every seal that held a majority of that ensemble before those replies. | `competing_seal` (RTDB §4.2) |
| **G2.8** (new, OD-A1) | **Seal exactness ("no invention").** Every entry a seal adopts was issued by a lower-epoch ballot. Corollary: if no lower ballot issued anything past a committed prefix `S`, the seal returns `head = records(S)`. | Handoff, staged restore, activation (fact 12) |
| **G3** (authority part) | The classifier: `Ok(last)` only when the whole span is committed and a covering cut is published; `Fenced` is definite; an entry that a later seal adopted reports `Ok`, never `Fenced`. Batch shape, retry identity and `Conflict` belong to the append boundary, which calls this boundary's `outcome`. | A3, R-G4, R-G7 |
| **G4** (hand-off part) | A majority of every governing ensemble holds every committed entry across any number of `Reconfigure` links. A joiner holds every entry through `p − 1` before a link at `p` is issued (the barrier). Every committed ensemble meets the domain rule (no domain holds more than `f` members). Keepers check that rule at acceptance. | R-G1, `require_protected_journal`, RTDB §4.10 |
| **G8** (link part) | `End { size }` is a link appended under the caller's sealed ballot, at `size = records before it`. After it, no record and no second `End` commit. Only `Seal` and `Reconfigure` links may follow (OD-A4). | `close_at`, W5, Abandon |
| **G9** (authority part) | Identity comes from the transport and is part of the ballot. A proposer follows only links adopted from a promise majority's logs, or links verified against the anchor. A keeper never redirects. | RTDB §4.4 attester |
| **G13.2, G13.5** | The seal is obstruction-free. `Seal` and `Holder` terminate, each with a `decreases` measure. | R-G7 ("never wedge") |
| **G14.1, G14.3** (safety half) | A holder's own move sends no `Promise` to any existing member, so it never fences the holder and never changes its ballot. Under A-loss for both ensembles, a move changes no outcome (`move_transparent`). A repair seal is an ordinary seal. | RTDB §4.10, A7 |

### 1.2 Consumed from and exported to other boundaries

**Consumed:**
- **G6:** `floor` is opaque here. A seal adopts the maximum floor over its promisers. `Trim`
  uses this boundary's mutation binding (K2).
- **G9:** transport identities and the keeper's `writers` set.
- **G10 layer:** `verify(anchor, authority)` for `Join` and for locate.

**Exported:**
- **To G5:** `Committed`, the keeper's `cut`, and the `promised` ballot (the writer
  confirmation reads it).
- **To G10:** `epoch_at(position)`, derived from `Seal` links (so `Leaf.writer_epoch` is
  deleted, GL item 17), and the lemma "a keeper attests only `log[..cut]`".
- **To G11:** L1 and L3.
- **To G14:** the move sub-state and L19.

### 1.3 Assumptions

**Safety** (G1, G2, the G3 classifier, G8): **A-crash, A-store and A-writers** only. There are
no keys, no clocks and no timing.

**G4** adds **A-loss(f)** and **A-domain**. The zone map `zone : Member → Zone` is a parameter.
Its authenticity (operator attestation in the journal-stream records, GL item 19) is the
history layer's concern.

**G13 and G14** add **A-sync**.

Two premises are part of A-writers and are stated explicitly:
- **A-fresh.** Two `Writer` instances never share `(identity, proposal)`. Today
  `proposal = Uuid::new_v4().as_u128()` (`writer/mod.rs:153`), which gives 122 random bits, and
  the keeper also binds the transport identity.
- **A-issue.** At most one `Holder` instance ever issues under a ballot. Section 2.3 makes
  this structural: a `Writer` that has dropped a ballot's `Holder` never re-issues under that
  ballot.

---

## 2. The minimal kernel

### 2.1 Values

```text
Ballot   = { epoch: u64, identity: Identity, proposal: u128 }   // identity from the transport
           // order: by epoch only; equality: all three fields
Link     = Seal { epoch: u64, proposal: u128 }                   // identity not stored (OD-A5)
         | Reconfigure { slot: u16, member: Member }
         | End { size: u64 }
Entry    = Record(Leaf)          // a leaf: payload digest; bytes are storage, trimmed by G6
         | Link(Link)            // index, at and previous digest are derived from position
Ensemble = Vec<Member>, len = 2f + 1, no duplicates, f fixed by genesis   (GL OD-2)
```

**Pure chain interpretation.** Keeper, proposer and verifier share one implementation:

```text
majority(n, count)        = 2·count > n
gov(g, log, i)            = genesis ensemble g, updated by every Reconfigure in log[..i]
voters(g, log, i)         = [gov(i)]                 for a record, Seal or End at i
                          = [gov(i), gov(i + 1)]     for a Reconfigure at i
epoch_at(log, i)          = epoch of the last Seal in log[..i]
valid_next(prefix, link, zone) =
    Reconfigure: exactly one slot changes; no duplicates;
                 ∀ z. |{m ∈ result | zone m = z}| ≤ f            (domain rule, OD-3)
    End:         size = |records(prefix)|; no End in prefix
    any link after an End: only Seal or Reconfigure
records after an End: never valid
```

This replaces four implementations of the same question:
- `Recovery::{named, epoch_of}` (`proposer/recovery.rs:331-374`);
- `State::{governance, around, members}` (`proposer/append.rs`);
- `Chain::{ensemble, ensemble_at, epoch_of}` (`keeper/chain.rs:235-308`);
- `Chain::epoch_of` (`history/src/chain.rs:393`).

It also replaces `preserves_failure_domains` (`writer/authority.rs:392`).

**Rank.** `rank(view) = (view.synced.epoch, |view.log|)`.
- Within one ballot, every vote is a prefix of `issued b` (L7).
- So length order is prefix order. This is the existing `rank_is_prefix_order`
  (`StreamReconfiguration.lean:85`), together with `length_eq_tail_add_chainTail` (line 56).

### 2.2 Keeper: one total `step` over four requests

```text
KState = {
  promised : Option<Ballot>,
  synced   : Option<Ballot>,   // ballot of the vote `log`
  log      : Seq<Entry>,       // accepted, contiguous from genesis
  cut      : u64,              // committed entry count, cut ≤ |log|
  floor    : Lsn,              // G6; opaque here
  live     : bool,             // false when absent, departed or quarantined
}

KRequest = Join    { authority }                       // the verification result is an input
         | Promise { b }
         | Accept  { b, start, entries, cut }
         | Fetch   { b, from, max }
KReply   = Joined { len } | Promised { synced, len, cut, floor }
         | Accepted { len } | Entries { from, entries }
         | Fenced { promised } | Gone | Conflict { cut } | InvalidLink | Ended { size }

step : (KState, KRequest) -> (KState, KReply)        // total, deterministic, no I/O
```

**Rules.** Each rule is a Verus postcondition and a Lean definition.

- **Join.**
  - It requires a verified authority (G10 layer) and no live state.
  - It creates `{ promised: none, synced: none, log: verified committed chain prefix, cut: |log|, live }`.
  - The learner holds no records yet. Records arrive by `Accept` from `start = 0`, carrying
    leaves below the floor and bodies above it.
- **Promise `b`.**
  - `!live` gives `Gone`. There is no vote without a log.
  - Otherwise the promise is admitted iff `promised = none`, or `promised.epoch < b.epoch`, or
    `promised = b`. It then persists and replies `Promised`.
  - Otherwise the reply is `Fenced { promised }`.
  - There is **no `Stale`** (D4) and no `chain_head` argument.
- **Accept `b, start, entries, c`.** These must all hold:
  - `live`;
  - `promised = b`, comparing all three fields (OD-A8);
  - if `synced = b`: `start ≤ |log|`, the overlap `log[start..]` is identical to the
    corresponding prefix of `entries`, and `log' = log ++ (the rest of entries)`;
  - otherwise: `start ≤ cut`, `log' = log[..start] ++ entries`, `log[..cut] <+: log'`, and
    `synced := b`;
  - every link in the new suffix satisfies `valid_next` against its prefix;
  - no record follows an `End`.

  Then `cut := max(cut, min(c, |log'|))`. The reply is `Accepted { len = |log'| }`.

  Refusals:
  - wrong ballot: `Fenced`;
  - a non-identical overlap, or an attempt to rewrite the committed prefix: `Conflict`;
  - a link that fails `valid_next`: `InvalidLink`;
  - a record after a committed `End`: `Ended`.

  This one rule is today's `Sync`, `Append` and publication (an accept with no entries).
- **Fetch `b, from, max`.** It requires `live` and `promised = b`, and it returns
  `log[from .. from + max]`. This is today's `Recover` (`rules.rs:571-580`).

`Trim` (G6) uses the same binding as `Accept`: `promised = b` and `synced = b`.

### 2.3 Proposer: two sans-IO machines

Both machines implement the existing `Operation` / `advance(event) -> Effects` shape
(`proposer/mod.rs`), with these changes:
- `Effects::Send(Vec<(KeeperId, KRequest)>)` replaces the `Pair`/`Round` arities;
- time arrives only as `Expired(keeper)` and `Timer` events.

**`Seal`** (`src/stream/proposer/seal.rs`):

```text
Seal::new(stream, known: VerifiedChain, b) -> Seal
Output = Sealed { holder_seed: Seq<Entry>, head: Lsn, floor: Lsn, ensemble: Ensemble }
       | Ended { size }        // the adopted history holds End; the Seal link was still committed
       | Fenced { current }    // definite: no Accept was sent (L9)
       | Unavailable           // may have fenced lower ballots; may have committed its Seal link
```

The machine runs these phases:
1. **Promise** `b` to `gov(known)`.
2. **Elect.** Once a majority of `gov(known)` has answered `Promised`, pick the winner by
   `rank`.
3. **Fetch** the winner's log above the highest promised `cut`.
4. **Named ensembles.** For every ensemble that a `Reconfigure` in the winner's log names
   after `known`, require a promise majority. Promise any unasked member and re-rank over all
   promises. Each pass consumes a link, so the loop is bounded.
5. **Hand off.** Set `seed = winner_log ++ [Seal { b.epoch, b.proposal }]` and hand it to a
   new `Holder`. `Seal` completes when the `Holder` reports the `Seal` link chosen and
   published.

Reporting rules:
- **`Fenced`** is reported only in phases 1–4, and only when fences make a promise majority
  of some required ensemble impossible. `current` is the maximum fenced promise in those
  replies (G2.7).
- **`Gone`** from a majority of `gov(known)` makes the shell locate the stream (`Chain` from
  the roster, verified against the anchor) and restart on the located chain.

**`Holder`** (`src/stream/proposer/holder.rs`, from `proposer/append.rs::State`):

```text
Holder::from(seed, b) -> Holder
Event  = Submit(ticket, records) | ProposeLink(ticket, Link) | StartMove(slot, spare)
       | Reply(KeeperId, KReply) | Expired(KeeperId) | Timer
Effects= Send(..)* | Resolve(ticket, Outcome)* | MoveDone(Moved | Aborted)
Outcome= Ok { last } | Definite(JournalError) | Unavailable
```

Its state:
- `issued : Seq<Entry>`, append-only;
- per-lane `acked_len` and `in_flight`;
- `chosen`;
- `published`;
- `move : Idle | CatchingUp(d) | Holding(d, p) | Linked(i)`.

Its pure core:
- **`chosen`.** The largest `i` such that every `j < i` has, for every `E ∈ voters(j)`, a
  majority of `E` with `acked_len > j` at `b`. It is prefix-closed by construction.
- **`outcome(ticket)`.** One of:
  - `Ok { last }` iff `chosen` covers the ticket's whole span, and an `Accept` whose
    `cut ≥ span end` was acknowledged by a majority of every governing ensemble of the span.
    This is `885c11f4` stated as a rule (L13).
  - `Definite(Fenced { current })` iff a majority of `gov(first position of span)` replied
    `Fenced`, no lane has acknowledged or holds an unanswered send of any entry of the span,
    and the holder withholds the span from every lane from then on. `current` is the maximum
    over those replies. The first position is the rule that `0dfab407` fixed.
  - `Unavailable` when the holder closes otherwise.
- **The move.** The steps are:
  1. `StartMove(slot, d)` sends `Join` to `d`, then `Promise b` to `d`. A learner's promise
     fences nothing, because `d` holds no other ballot.
  2. A non-voting learner lane catches up with `Accept` from 0.
  3. When `d` is within one run of `|issued|`, the move enters **`Holding`**: no new entry
     is issued.
  4. When `d` has acknowledged `|issued|`, the holder issues `Reconfigure { slot, d }` at
     `p = |issued|` and releases.
  5. The move is `Moved` when the link is chosen and published.

  `Expired(d)` while `Holding` releases the hold and aborts with no link.
  **No move event emits `Promise` to an existing member** (L19).
- **`ProposeLink(End { size })`** is issued only if `size = |records(issued)|` and no record
  submission is pending. Otherwise it gets `Definite(Conflict { head })`. This is the
  contract's conditional `end(s, e, at)` with `at = size + 1` (OD-A4).
- **Adopted entries (today's `close_resealed`).** Suppose the holder is closed by a newer
  ballot whose seed holds entry `i`. Then `i` reports `Ok`. If `i` lies past that seed,
  `i` reports `Definite(Fenced)`. Otherwise it reports `Unavailable` (L14).

**A-issue made structural.** The holder is the only owner of `issued b`.
- When a `Writer` drops a holder (closed by a newer ballot), it records `b` as retired.
- A later `seal(e)` with `e = b.epoch` from the same `Writer` is answered as a same-epoch
  restart, through the keepers' promise rule (`Fenced`), and never by re-issuing.
- Today `seal_stream_as` restarts an `Active` from the retained `recovery` at the same
  epoch (`writer/mod.rs:327-361`). That is safe only because a majority already promised
  above `b`, so the invariant is not structural today.
- **Own re-seal (G2.6).** `seal(b.epoch)` while the holder for `b` is open runs no
  election. It sends one publication round and returns the holder's published head. This is
  today's `active.epoch == epoch` branch (`writer/mod.rs:300-309`), made a rule.

### 2.4 Shell (thin, async, unverified)

| File | Keeps |
| --- | --- |
| `src/stream/proposer/driver.rs` | Runs any `Operation` over the transport with tickets and deadlines. Shape unchanged. |
| `src/stream/keeper/state.rs`, `wal*.rs` | Applies the `step` delta to the WAL, syncs, then replies. No decisions. |
| `src/stream/writer/mod.rs` | Stream cache, locate, the retired-ballot set, contract verbs mapped to `Seal`/`Holder`, waiters. |
| `src/stream/writer/append.rs` | `Submit` plus waiting on tickets. No outcome logic. |
| `src/stream/writer/reconfigure.rs` | Detection (`lane_timeout`, `NotFound`, retired, key drift; TJ §5.2), `placement::spare`, `StartMove`, stats. No quorum, rank or barrier code. |

**Gate for thinness** (a CI grep over `src/stream/writer/`). None of the following may appear
except as calls into the kernel:
- `JournalError::Fenced` construction (today 16 non-test matches under `src/stream/writer`, for example `writer/mod.rs:304,325,382`);
- `majority`, `voters`, `gov`, `rank`;
- construction of a `Link`;
- matching on `KReply::`.

### 2.5 Deleted, folded and moved (this boundary)

| # | Today | Verdict | Reason |
| --- | --- | --- | --- |
| X1 | `Refusal::Stale`, `chain::stale` (`keeper/chain.rs:103-106`), `State::stale` (`keeper/state.rs:871-880`), `Request::Seal.chain_head`, `Chosen::Stale`, `Stream::learn` (`writer/mod.rs:723-747`), the TJ §5.5 uncertified-link corner | **Delete** (OD-A2) | D4 |
| X2 | Admission signature: `Statement::Admission`, `probe` (`writer/reconfigure.rs:869`), `may_admit` (`keeper/chain.rs:93`), the `admission` field of `Reconfigure` | **Delete** the signature. The barrier stays as a pure `Holder` guard. | GL item 16, D3 |
| X3 | Async barrier polling: `change`, `barrier`, `settle`, `deliver` (`writer/reconfigure.rs:577-893`), with its `sleep(20ms)` polling | **Fold** into the `Holder` move sub-state | D2 |
| X4 | The `(head, chain_head)` pair: `publication_cut`, `sync_head_valid`, `State::cut_link`, `CatchUp::cut` | **Fold** into one entry-index `cut` | D7 |
| X5 | Rank triple `outranks` (`writer/decision.rs:57`) | **Fold** into `rank` | §2.1 |
| X6 | `CloseSelection`, `close`, `close_at`, `close_selected`, `Recovery::adopt(.., close)`, `is_closed`; `delete_stream` sealing at `promised + 1` | **Fold** into `ProposeLink(End)` under the caller's ballot (GL OD-4, OD-A4) | Fact 9 |
| X7 | `Io::current_fence`, `Io::promised` as a fence source, `Writer::authority`'s fence path | **Delete** (OD-A3) | D5 |
| X8 | `writer/recovery.rs` in full; `Election`, `Recovery` and `SyncLane` as separate machines | **Fold** into `Seal` | Fact 3 |
| X9 | `writer/decision.rs` scalar predicates (`seal_quorum`, `committed_across`, `reports_fenced`, `acknowledged`, `covers`) | **Fold** into `majority`/`voters`/`chosen`/`outcome` | Fact 4 |
| X10 | `Slot::{First, Second, Third}`, `[KeeperId; 3]`, `QUORUM = 2`, `Effects::{Pair, Round}` | **Generalize** to `Ensemble` and `Send(Vec)` | GL OD-2 |
| X11 | `Writer::rebalance`, `placement::rebalance` (`placement.rs:108`), `HealthyMove` | **Delete** (OD-A6) | Fact 11 |
| X12 | `SealPolicy` (`writer/mod.rs:65`, `keeper/mod.rs:70`) | **Delete** | GL item 12 |
| X13 | Bookmark and replay in seal adoption and `Sync` | **Delete** | GL OD-6 |
| X14 | Timed entries in `SyncLane`/`fetch_run`, and the barrier's wait for timed reservations (`proposer/append.rs:602-604`) | **Move out** | GL OD-1 |
| X15 | `Enroll`/`Retire` links, `Writer::enroll/retire`, `journal_link` | **Fold** into journal-stream records | GL item 19 |
| X16 | `certified` fields on `Seal`/`Sync`/`Append` | **Move out of `KRequest`.** Certificates travel as an opaque attachment beside `Accept`. | G10 layer |
| X17 | `refusal()`'s "one `Deleted` is definite" (`proposer/mod.rs:243-248`) | **Replace** with `Ended`, which is definite only from a keeper whose `log[..cut]` holds `End` (L17) | G8 |

Kept, and why:
- **`Fetch`:** the winner's uncommitted suffix must be read under the promise.
- **`Join`:** a learner must exist before its promise (D1).
- **`Discard`/`departed`:** maintenance for G14. Their only kernel footprint is `live = false`.

---

## 3. Core laws and the Lean model

### 3.1 Model structure

New directory `verification/lean/Logkeeper/Kernel/` (Lean 4.35). The namespace of the deleted
`Kernel.lean` is reused.

| File | Contents |
| --- | --- |
| `Kernel/Quorum.lean` | `Majority` (count form, generic), `majorities_overlap`, `DomainOK zone f E`, `survives_f_or_one_domain`. Moved from `JournalRefinement.lean:11-89`, which today imports `Kernel` for `Replica`. |
| `Kernel/Entry.lean` | `Ballot`, `Link`, `Entry`, `records`, `links`, `gov`, `voters`, `epochAt`, `ValidNext`, `WellFormed`, `rank`. Restates `StreamReconfiguration.lean:22-103` with `Fin 3` generalized to `List M`. |
| `Kernel/Keeper.lean` | `KState`, `KRequest`, `KReply`, `Keeper.step` (total), `Keeper.votes` (durable vote history, as `DurableAcceptor.State.votes`). |
| `Kernel/System.lean` | Abstract system (described below). |
| `Kernel/Laws.lean` | L1–L19. |
| `Kernel/Seal.lean`, `Kernel/Holder.lean` | The machines as executable Lean functions `advance : S → Event → S × Effects`. |
| `Kernel/Impl.lean` | `ImplState = keepers × machines × net`. `ImplNext` applies `Keeper.step`, `Seal.advance` and `Holder.advance`. Also `abs`, `Inv` and `impl_refines`. |
| `Kernel/Live.lean` | Enabledness and measures (L20). |
| `Kernel/TraceCheck.lean` | A decidable replay checker (§5.1). |

**`Kernel/System.lean`** defines:
- `System := { keepers : M → KState, issued : Ballot → List Entry, seed : Ballot → Option (List Entry), net : Multiset Msg }`.
- Actions:
  - `deliver` (a keeper step on a message in `net`);
  - `lose` and `dup`;
  - `crash`, which keeps durable fields (A-store);
  - `sealDone b seed`, guarded by promise majorities of every named ensemble in `net`
    replies;
  - `issue b es`, which needs `seed b ≠ none` and appends to `issued b`;
  - `send b k start c`, whose entries are a slice of `issued b`, with `c` guarded by `Chosen`.
- Definitions:
  - `Holds s b k h := ∃ log, (s.keepers k).votes b log ∧ h <+: log`;
  - `Chosen s b h := ∀ i < h.length, ∀ E ∈ voters g h i, Majority E (Holds s b · (h.take (i+1))) ∧ (h.take (i+1)) <+: s.issued b`;
  - `Committed s h := ∃ b, Chosen s b h`.

**The refinement chain** (this closes FI "Not covered" for the seal and `Writer::reconfigure`):

```lean
theorem impl_refines (inv : Inv i) (st : ImplNext i i') :
    Inv i' ∧ Relation.ReflTransGen System.Next (abs i) (abs i')
theorem impl_laws : ImplReachable i → System.Reachable (abs i)   -- every law below transfers
```

Each `advance` either stutters or performs exactly one abstract action. `Inv` includes:
- every send is a slice of `issued b`;
- the holder's `chosen` equals `Chosen` over acknowledged lengths;
- after a `Fenced` report, the span is never sent again (the withhold rule,
  `proposer/append.rs:784-791`, becomes an invariant);
- a move issues the link only after the joiner's acknowledgement.

### 3.2 Keeper laws (one step; Verus postconditions, Lean lemmas)

| ID | Statement | Replaces |
| --- | --- | --- |
| K1 `promise_admits` | `Promise b` is admitted iff `promised = none ∨ promised.epoch < b.epoch ∨ promised = b`. `promised` is monotone in epoch, and at equal epoch it is unchanged. | `may_seal`, `seal_matches`; fixes fact 2 |
| K2 `mutation_bound` | A change to `log`, `synced` or `cut` implies `Accept b` (or `Trim b`) with `promised = b`, all three fields equal. | `rules::promised` (fact 1) |
| K3 `committed_stable` | `log'[..cut] = log[..cut]`, `cut' ≥ cut`, and `cut' ≤ |log'|`. | `preserves_head`, `may_replace_link`, `sync_head_valid` |
| K4 `extend_within_ballot` | `synced = b → log <+: log'`. | Append arm |
| K5 `synced_le_promised` | `synced.epoch ≤ promised.epoch`, and equal epoch implies an equal ballot. | Implicit today |
| K6 `valid_links` | Every link in `log'` satisfies `ValidNext` on its prefix: one slot, no duplicates, `DomainOK`, `End` size, only `Seal`/`Reconfigure` after `End`, no record after `End`. | `link_follows`, `valid_reconfigure` (no domain rule today), `delete_is_terminal` |
| K7 `no_vote_without_log` | `¬live → step` leaves the state unchanged and replies `Gone`. | `live`, `NotFound` |
| K8 `fetch_exact` | `Fetch` returns `log.extract from (from + max)`. | `recover_reply_exact` (`StreamRecovery.lean`) |

### 3.3 System laws

The ambient hypothesis is `System.Reachable s` from `init g`, where `DomainOK zone f g` holds.
`s ⟶* s'` is the reflexive-transitive closure of `Next`.

```lean
-- G1
theorem one_history (r : Reachable s) (c₁ : Committed s h₁) (c₂ : Committed s h₂) :
    h₁ <+: h₂ ∨ h₂ <+: h₁                                                     -- L1
theorem committed_stable (r) (t : s ⟶* s') (c : Committed s h) : Committed s' h   -- L2
theorem keeper_cut_committed (r) (k : M) :
    Committed s ((s.keepers k).log.take (s.keepers k).cut)                    -- L3
theorem links_take_no_lsn (h) (i) : lsnOf h (i+1) = lsnOf h i ↔ (h[i]?).isLink   -- L4a
theorem one_record_per_lsn (r) (c₁ : Committed s h₁) (c₂ : Committed s h₂) (x) :
    (records h₁)[x]? = none ∨ (records h₂)[x]? = none ∨ (records h₁)[x]? = (records h₂)[x]?  -- L4b
theorem one_link_per_index (r) (c₁ c₂) (j) : -- the same over `links`                       -- L4c
theorem seal_needs_majorities (r) (d : s.seed b = some sd) (E ∈ named g known sd) :
    Majority E (fun k => b ≤ (s.keepers k).promised)                          -- L18

-- G2
theorem seal_covers (r) (d : s.seed b = some sd) (c : Chosen s b' h) (lt : b'.epoch < b.epoch) :
    h <+: sd                                                                  -- L5 (G2.1)
theorem fenced_after_seal (r) (d : s.seed b = some sd) (t : s ⟶* s') (c : Chosen s' b' h)
    (below : b'.epoch < b.epoch ∨ (b'.epoch = b.epoch ∧ b' ≠ b)) : h <+: sd    -- L6 (G2.2)
theorem votes_follow_issuer (r) (v : (s.keepers k).votes b log) :
    log <+: s.issued b ∧ ∃ sd, s.seed b = some sd ∧ sd <+: s.issued b         -- L7 (G2.3)
theorem one_owner_per_epoch (r) (d₁ : s.seed b₁ ≠ none) (d₂ : s.seed b₂ ≠ none)
    (e : b₁.epoch = b₂.epoch) : b₁ = b₂                                       -- L8 (G2.4)
theorem fenced_is_definite (r) (rep : FencedReport s b span) (t : s ⟶* s') (c : Committed s' h) :
    ¬ (∃ i ∈ span, (s.issued b).take (i+1) <+: h ∧ epochAt h i = some b.epoch) -- L9a (G2.5)
theorem seal_fenced_sent_no_accept (r) (rep : SealReportsFenced s b) :
    ∀ m ∈ s.net, ¬ m.isAcceptAt b                                             -- L9b (G2.5)
theorem fenced_current_witnessed (rep : ReportsFenced s b cur) :
    ∃ k q, (s.keepers k).promised = some q ∧ q.epoch = cur ∧
      (cur > b.epoch ∨ (cur = b.epoch ∧ q ≠ b))                               -- L10 (G2.7)
theorem reseal_covers_own_acks (r) (ack : HolderAcked s b last) (re : ResealReturns s b h') :
    last ≤ h'                                                                 -- L11 (G2.6)
theorem seed_issued (r) (d : s.seed b = some sd) :
    ∃ b', b'.epoch < b.epoch ∧ sd.dropLast <+: s.issued b' ∨ sd.dropLast = [] -- L12 (G2.8)
corollary handoff_exact (r) (d : s.seed b = some sd) (cS : Committed s S)
    (quiet : ∀ b', b'.epoch < b.epoch → s.issued b' <+: S) : sd.dropLast = S

-- G3 (authority part)
theorem ok_is_exact (inv : Inv i) (o : Holder.outcome m t = some (.ok last)) :
    Committed (abs i) ((abs i).issued m.ballot |>.take (idx last + 1)) ∧
    PublishedOnMajorities (abs i) m.ballot (idx last + 1)                     -- L13
theorem adopted_is_committed (r) (d : s.seed b = some sd) (c : Chosen s b sd) (i < sd.length) :
    Committed s (sd.take (i+1))                                               -- L14

-- G4
theorem majority_holds (r) (c : Committed s h) (C : Committed s T) (longest : ∀ h', Committed s h' → h' <+: T) :
    Majority (gov g T T.length) (fun k => h <+: (s.keepers k).log)            -- L15a
theorem admission_full_prefix (inv : Inv i) (issueLink : HolderIssues i (.reconfigure j d) p) :
    (abs i).issued b |>.take p <+: ((abs i).keepers d).log                    -- L15b
theorem domains_hold (r) (c : Committed s h) (j ≤ h.length) : DomainOK zone f (gov g h j)   -- L16a
theorem survives_f_or_one_domain (maj : Majority E holds) (dom : DomainOK zone f E)
    (lost : (E.filter lostP).length ≤ f ∨ ∃ z, ∀ m ∈ E, lostP m → zone m = z) :
    ∃ m ∈ E, holds m ∧ ¬ lostP m                                              -- L16b

-- G8
theorem end_terminal (r) (c : Committed s h) (he : h[i]? = some (.link (.end_ z))) (c' : Committed s h') :
    (records h').length = z ∧ ∀ j > i, ∀ e, h'[j]? = some e → e.isSealOrReconfigure   -- L17a
theorem ended_reply_definite (r) (rep : (s.keepers k) replies Ended) :
    ∃ i, ((s.keepers k).log.take (s.keepers k).cut)[i]? = some (.link (.end_ _))    -- L17b

-- G14.1 (safety half)
theorem own_move_never_fences (inv : Inv i) (mv : HolderMoveStep i i') :
    ∀ k ∈ gov g ((abs i).issued b) _, ((abs i').keepers k).promised = ((abs i).keepers k).promised  -- L19a
theorem move_transparent (inv : Inv i) (loss : ALoss f (both ensembles of the move)) :
    HolderOutcome i b x = HolderOutcome (eraseMove i) b x                     -- L19b
```

**Proof plan for L1** (the core):
1. Use strong induction on the epoch of the later ballot, segment by segment.
2. The base case is `PrefixAgreement.later_ballot_inherits_chosen_prefix`, instantiated per
   governing ensemble.
3. The step uses three facts:
   - `gov g h i` depends only on `h.take i`;
   - the induction hypothesis puts `h.take i` inside the later seal's seed, so `gov g h i`
     is among the ensembles that `sealDone` required (L18);
   - quorum intersection then gives a promiser whose vote holds `h.take (i+1)`, and rank
     dominance carries it into the seed.
4. A `Reconfigure` uses both voter majorities.

This replaces `committed_entries_agree_across_reconfiguration`. That theorem covers one link
and assumes its `Rules`; the new proof covers any number of links and derives the rules. L4 is
a corollary through the `records` and `links` projections.

**Proof plan for L16b.** `DomainOK` gives at most `f` members per domain, so losing one domain
is losing at most `f` members. A majority (`f + 1`) then keeps a survivor. For `n = 5` laid out
2-2-1, this proves "one zone or any two keepers", not both (GL §5).

**Liveness** (`Kernel/Live.lean`; TLC handles fairness, §5.3):

```lean
theorem seal_obstruction_free (r) (quiet : ∀ k, ∀ q, (s.keepers k).promised = some q → q.epoch ≤ b.epoch → ...)
    (resp : ResponsiveMajorities s) : ∃ s', s ⟶* s' ∧ (s'.seed b).isSome      -- L20a (G13.2)
theorem seal_measure_decreases   : Seal.advance m e = (m', eff) → ¬ eff.stutter → μS m' < μS m     -- L20b
theorem holder_move_decreases    : Holder.advance m e = (m', eff) → ¬ eff.stutter → μM m' < μM m   -- L20c (G13.5)
```

The measures are:
- `μS = (unasked named members, unnamed links in the winner, outstanding tickets)`;
- `μM = (move phase, joiner lag, outstanding tickets)`.

The ticket half reuses `StreamProposer.schedule_receive`.

### 3.4 Existing Lean files: keep, restate or retire

| File | Verdict |
| --- | --- |
| `PrefixAgreement.lean`, `DurableAcceptor.lean` | **Keep.** Generalize `Chosen`/`Rules` from a fixed `members` list to the per-entry `gov`. The ballot becomes `Ballot`: ordered by epoch, with equality on all fields. |
| `JournalRefinement.lean` | **Split.** `Majority`, `majorities_overlap`, `durable_fence_excludes_stale_majority` and `distinct_zone_configuration_has_majority_after_loss` (lines 11-89) move to `Kernel/Quorum.lean`. The `Kernel.Step` part (lines 104-232) is deleted with `Kernel.lean`. |
| `Kernel.lean`, `StreamReplacement.lean` | **Delete** (GL items 24–25). Drop the imports at `Logkeeper.lean:1,14` and `StreamTrace.lean:1`, and the `Replace` trace rows. |
| `StreamReconfiguration.lean` | **Restate.** Lines 22-103 (entries, rank) go to `Kernel/Entry`. Lines 205-418 (handoff) become L1/L15 corollaries. Lines 140-196 (`CutOK`, certificate lemmas) go to the G10 layer. Lines 428-490 (genesis, IDs) go to the G7 boundary. `deleted_id_is_never_recreated` is replaced by L17 together with G7's `Ended`. |
| `StreamJournal.lean`, `StreamIO.lean` | **Restate** on `Kernel.Keeper`/`Kernel.Impl`. Port `execution_refines_prefix_agreement`, `every_action_refines` and `seal_covers_acknowledged`. The ghost `Writer` and the `choose`/`issue` actions are replaced by the machines. The capacity and discard actions go to the append boundary. |
| `StreamWriter.lean` | **Keep** `Origins` as the basis of L12. **Retire** `delete_quorum_blocks_live_quorum`. |
| `StreamRecovery.lean` | **Retire** `Run`/`Describes`, which `epochAt` replaces. **Keep** `recover_reply_exact` for K8. The dispatch lemmas go to the append boundary. |
| `StreamProposer.lean` | **Keep**, generalized from `Fin 3` to keeper IDs. It is the driver's correctness. |
| `StreamRpc.lean` | **Retire** the delete and tombstone theorems. The rest goes to the observation boundary. |
| `StreamAsync`, `StreamHead`, `StreamRead`, `StreamWAL`, `StreamIOWitness`, `StreamTrace` | Out of this boundary. Re-base them on `Kernel.Keeper` later. |

---

## 4. Rust shape, Verus and the Verus-to-Lean link

### 4.1 Verified kernel modules (pure, sans-IO)

| Module (target) | Contents | From |
| --- | --- | --- |
| `history/src/authority.rs` (new) | `majority`, `gov`, `voters`, `epoch_at`, `valid_next` (domain rule, `End` rules), `rank` | The four copies in §2.1; `writer/authority.rs:382-401` |
| `src/stream/keeper/kernel.rs` (new) | `KState`, `KRequest`, `KReply`, `step` | `keeper/rules.rs::decide` (today `#[cfg(not(verus_keep_ghost))]`, `rules.rs:225`, so only its helpers are verified); `keeper/chain.rs` predicates; `keeper/state.rs` plan logic |
| `src/stream/proposer/seal.rs` (new) | `Seal: Operation`, `fenced_current(replies)` | `proposer/recovery.rs`, `writer/recovery.rs` |
| `src/stream/proposer/holder.rs` (from `append.rs`) | `Holder`, `chosen`, `outcome`, the move sub-state | `proposer/append.rs`, `writer/decision.rs`, the decision half of `writer/append.rs`, `writer/reconfigure.rs` |
| `src/stream/proposer/mod.rs` | Generic `Effects`/`Event`, ticket matching | As today, minus `Slot` |

**Kernel discipline.** Kernel modules have:
- no `async`, locks, clocks, `Arc` or `tokio`;
- payloads represented by leaf digest only;
- specs over `Seq`/`Map` views.

### 4.2 The domain check needs zones at the keeper

`valid_next` takes `zone`. The keeper must hold a verified roster no older than the one
the writer used. It takes that roster from the journal-stream records (GL item 19), verified
by the history layer.

A keeper whose roster lacks the joiner refuses with `InvalidLink`. The writer then retries
after the keeper learns the newer roster. This affects liveness only.

This is an interface obligation on boundary "history". Fact 13 shows it does not exist today.

### 4.3 Verus areas

| Area | Verified functions | Laws (each with a mutation control in `area.json`) | Replaces |
| --- | --- | --- | --- |
| `kernel_authority` (new) | `majority`, `gov`, `voters`, `epoch_at`, `valid_next`, `rank` | Two majorities of one ensemble intersect (generic `n`, over `Seq<bool>`); `voters(Reconfigure)` is both sides; exactly one slot changes; domain rule; only `Seal`/`Reconfigure` after `End`; `rank` is prefix order on same-ballot prefixes | The chain-rule laws of `stream_chain`; `two_majorities_of_one_ensemble_share_a_member` |
| `kernel_keeper` (restates `stream_keeper`) | `kernel::step` | K1–K8 | `may_seal`, `seal_matches`, `preserves_head`, `may_append`, `tombstone`, `delete_is_terminal`, `sync_head_valid`, `may_admit`, `stale` |
| `kernel_seal` (new) | `Seal::advance`, `fenced_current` | Completes only when quorate on every named ensemble; winner is the maximum `rank`; the `Seal` link follows the adopted chain; `Fenced` only before the first `Accept`; `fenced_current` is the maximum over the fencing replies; `decreases` | `outranks` laws, `seal_quorum`, `a_seal_needs_every_named_ensemble` |
| `kernel_holder` (new) | `Holder::{chosen, outcome, advance}` | `chosen` is per-entry, prefix-closed and monotone; a link needs both majorities; `Ok` implies covered and published; `Fenced` implies a fence majority at the first position, no holder, nothing in flight, and withheld; the move issues a link only after the joiner's acknowledgement; the move emits no `Promise` to members; `End` only at `size = records`; `decreases` | `committed_across`, `reports_fenced`, `acknowledged`, `covers`; the coverage laws of `stream_append_batch` (shared with the append boundary) |

Areas that remain outside this boundary:
- `stream_writer`'s head-sampling laws go to the observation boundary;
- `stream_chain`'s signing predicates (`may_sign_head`, `may_sign_link`, `signed_size`) go to G10;
- `stream_append_wire`, `stream_wal` and `stream_wal_replay` are unchanged.

### 4.4 Verus-to-Lean equivalences

These go in `verification/link/specs.json` and `Equivalences.lean`:

| Link theorem | Verus spec | Lean definition |
| --- | --- | --- |
| `link_majority` | `authority::majority` | `Kernel.Majority` (count form) |
| `link_gov`, `link_voters`, `link_epoch_at` | `authority::{gov, voters, epoch_at}` | `Kernel.gov`, `Kernel.voters`, `Kernel.epochAt` |
| `link_valid_next` | `authority::valid_next` | `Kernel.ValidNext` |
| `link_rank` | `authority::rank` | `Kernel.rank` (`link_outranks` is retired as a corollary) |
| `link_keeper_step` | `kernel::spec_step` | `Kernel.Keeper.step` |
| `link_seal_advance`, `link_fenced_current` | `seal::spec_advance`, `seal::spec_fenced_current` | `Kernel.Seal.advance`, `Kernel.Seal.fencedCurrent` |
| `link_holder_chosen`, `link_holder_outcome`, `link_holder_advance` | `holder::spec_*` | `Kernel.Holder.*` |

The translator needs these additions:
- structs and enums emitted as Lean structures and inductives;
- `Seq` mapped to `List` and `Map` to option functions, which the README already describes;
- `u128` keeper IDs mapped to `Nat`.

Any construct the translator cannot handle is recorded as **Open** in `link/inventory.md`,
following the existing convention.

The existing scalar links whose functions disappear are retired:
- `may_seal ↔ SealAllowed` is replaced, which fixes fact 2;
- `seal_matches`, `covers`, `acknowledged`, `outranks` and `sync_head_valid` are retired.

Their controls are re-pointed in `controls.json`.

**Chain of evidence:**
1. Each Rust function satisfies its Verus `spec fn`.
2. That spec equals, through the link, the Lean `step`/`advance`.
3. `ImplNext` refines `System.Next` (`impl_refines`).
4. `System` satisfies L1–L19.

The trusted base is the driver (tickets proved in `StreamProposer`), the translator, the
transport (A-writers) and storage (A-store).

---

## 5. Evidence besides proofs

### 5.1 Differential trace replay

The seeded simulator (`src/stream/keeper/simulation/{recovery,reconfigure,repair,combined}.rs`)
records two kinds of row:
- per keeper: `(KState digest, KRequest, KReply, delta)`;
- per machine: `(machine, event, effects)`.

`Kernel/TraceCheck.lean` replays every row through `Keeper.step`, `Seal.advance` and
`Holder.advance`, and requires identical outputs. This catches translator bugs that the link
cannot catch. On every replayed durable state it also evaluates L1, L3, L9a, L16a and L17a as
decidable predicates.

`verification/lean/run_stream_traces.py` is extended in its existing style: record the corpus,
replay it, then mutate real rows. Its fixed view columns `e0,e1,e2` become a variable-length
ensemble.

### 5.2 Negative and positive controls

Each mutation must fail at the named place.

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | `voters(Reconfigure)` returns only the old ensemble | `kernel_authority`; Lean L1; TLC `link-outgoing-only`; replay L1 |
| N2 | Seal completes on the known ensemble only | `kernel_seal`; L18, L1; TLC `seal-chain-head-only` |
| N3 | Rank by `(synced, records)`, ignoring links | `link_rank`; Lean `tail_alone_misses_a_link`; TLC |
| N4 | Rank by length, ignoring `synced` | `kernel_seal`; L5 |
| N5 | Promise admits an equal epoch with another proposal | `kernel_keeper` K1; L8; TLC nonce control |
| N6 | `Accept` checks epoch and identity only (today's behaviour) | K2; L7 |
| N7 | Keeper replies `Promised` before the promise is durable | DST crash-restart seeds; WAL refinement |
| N8 | `Gone` keeper promises an empty view | K7; TLC `departed-promises` must fork |
| N9 | Sync with `start > cut`, or rewriting `log[..cut]` | K3; L3 |
| N10 | `chosen` counts an entry after an unchosen link | `kernel_holder`; L1 |
| N11 | `Fenced` while a lane is in flight, or with one fence | `kernel_holder`; L9a; TLC `NoCommittedFenced` |
| N12 | Fence ensemble resolved at the span's last position (revert of `0dfab407`) | `kernel_holder`; L9a, with a sim witness that has a move inside the span |
| N13 | `Ok` when coverage misses one record (revert of `885c11f4`) | `kernel_holder`; L13 |
| N14 | Remove the withhold rule | `Inv`; TLC `NoCommittedFenced` |
| N15 | Link issued before the joiner acknowledges `p − 1` | `kernel_holder`; L15b; TLC `JoinerHoldsHistory` |
| N16 | Move emits `Promise` on abort | L19a |
| N17 | `Reconfigure` puts `f + 1` members in one zone | K6; L16a |
| N18 | Record accepted after `End` | K6; L17a; TLC `end-then-repair` |
| N19 | `Seal` reports `Fenced` after an `Accept` was sent | `kernel_seal`; L9b |
| N20 | `fenced_current` returns the requested epoch | `link_fenced_current`; L10; conformance C3 |
| N21 | Own re-seal re-elects | L11; conformance C4 |
| N22 | Seal returns before its `Seal` link is chosen | L5 composed with G5; simulation linearizability (`journal_contract::conformance::history`) |
| N23 | Shell constructs `Fenced` | CI thinness grep |
| P1 (positive) | No `Stale` reply exists | L1–L19 prove; TLC `stale-proposer` holds `NoFork` |
| P2 (positive) | No admission signature exists | L15b proves |

### 5.3 TLC (Study 119)

Keep `NoFork`, `HeadsConsistent`, `SurvivorCertifiedCommitted`, `NoCommittedFenced`,
`TwoCopiesAfterChange` and `JoinerHoldsHistory` (`README.md:151-158`). Add:
- leaves below the floor in the endgame model, so that `JoinerHoldsHistory` covers them;
- **`stale-proposer`:**
  - the ensemble moves `[1,2,3] → [1,2,4] → [1,4,5]`;
  - keepers 2 and 3 are departed;
  - a proposer that knows only `[1,2,3]` seals with no `Stale`.

  Control `departed-promises` must fork.
- **`end-then-repair`:** `End{z}`, then a repair seal and a `Reconfigure`. Invariant: no
  record above `z`.
- a 5-keeper `reconfigure` configuration with 2-2-1 zones and small bounds;
- `proposal` in promises and mutations, with N5/N6 as TLC controls;
- fairness for G13.2 (one seal completes without a competing seal) and for the move's abort
  path.

Drop the `replacement` scenario (GL item 24).

### 5.4 Consumer conformance suite (RTDB-shaped)

These tests go in `contract/src/test_support.rs`. Each runs against the reference journal and
a DST cluster.

| # | Scenario | Pass condition |
| --- | --- | --- |
| C1 | Activation race: two writers each `seal(e_i)` then `append(h + 1)` | Exactly one append commits at `h + 1`. The loser sees `Fenced` or `Conflict`. |
| C2 | Commission race: `n` processes call `seal(1)` | At most one proposal commits at epoch 1. Every loser sees `Fenced`, or later finds `head ≥ 1`. |
| C3 | Competing seal | `Fenced.current` is a promised epoch at or above the competitor's, and `current + 1` eventually seals. |
| C4 | Re-seal after `Unavailable` | `h ≥ acknowledged`, and the writer is not fenced. |
| C5 | Handoff exactness | A released writer, then `seal(e + 1)`, returns exactly `cut.through`. A staged restore returns `Lsn(1)`. |
| C6 | Lossless cut | `seal`, check, `end(h + 1)`. Every later append returns `Ended`, `create(genesis)` returns `Ended`, and `seal` returns `Ended`. |
| C7 | Move during appends | The outcomes equal those of the same schedule with the move erased (L19b), under A-loss. |

---

## 6. Implementation steps

Every gate also requires:
- Lean with no `sorry`, and an axiom audit limited to `propext`, `Classical.choice` and
  `Quot.sound`;
- `verification/verus/run.py` and `verification/link/run.py` green, with their controls
  failing as expected;
- DST at `LOGKEEPER_SIM_SEEDS=10000`;
- formatting only of changed files, never workspace `cargo fmt`.

Each step owns disjoint files, so parallel agents do not collide.

| Step | Owns | Work | Acceptance gate |
| --- | --- | --- | --- |
| **K0** Lean deletions | `lean/Logkeeper/{Kernel,StreamReplacement,StreamTrace,JournalRefinement}.lean`, `lean/Logkeeper.lean`, the TLA `replacement` scenario | Delete `Kernel.lean` and `StreamReplacement.lean`; move `Majority` and the zone lemma into `Kernel/Quorum.lean`; drop the imports and the `Replace` rows | `lake build` green; axiom audit; link runner green |
| **K1** Lean entries and keeper | `Kernel/{Quorum,Entry,Keeper}.lean` | §2.1–2.2 definitions; K1–K8; `rank_is_prefix_order`; L16b | Lean controls N3, N5, N6, N9, N17, N18 fail at the named lemma |
| **K2** Lean system and laws | `Kernel/{System,Laws}.lean` | L1–L18 | **Design gate:** if L1 or L15 needs `Stale`, an admission signature or a ledger flag, stop and report. N1, N2, N4, N10 fail. P1 and P2 prove. |
| **K3** Lean machines and refinement | `Kernel/{Seal,Holder,Impl,Live,TraceCheck}.lean` | Executable machines (`#eval` on 3- and 5-keeper examples); `impl_refines`; L19, L20 | N11–N16, N19–N22 fail at `Inv` or at the named law |
| **K4** TLC | `verification/119-stream-journal/*` | §5.3 | Invariants hold; every control fails at its expected invariant; new baselines in `EXPECTED.md` |
| **R1** Shared authority, generic `n` | `history/src/authority.rs` (new), `history/src/lib.rs`, `verification/verus/kernel_authority/` | §2.1 functions; `history/src/chain.rs` calls them (coordinate with the G10 owner for link kinds) | `cargo test -p journal-history`; `kernel_authority` green; `link_majority`, `link_gov`, `link_voters`, `link_epoch_at`, `link_valid_next`, `link_rank` |
| **R2** Keeper kernel and wire | `src/stream/keeper/kernel.rs` (new), `keeper/{rules,chain,state}.rs`, `src/stream/wire.rs`, `src/stream/codec*`, `verification/verus/kernel_keeper/` | `Join`/`Promise`/`Accept`/`Fetch`; `proposal` on `Accept`/`Trim`; one entry-index `cut`; delete `Stale`, `chain_head`, `publication_cut`, `sync_head_valid` and `may_admit`; `End` link kind; domain check against the keeper's roster (needs §4.2 from the history boundary) | Keeper tests; `kernel_keeper` K1–K8; `link_keeper_step`; wire tables regenerated; keeper-row replay; N5–N9, N17, N18 fail |
| **R3** Seal machine | `src/stream/proposer/seal.rs` (new); delete `proposer/recovery.rs` and `writer/recovery.rs`; `proposer/mod.rs` | §2.3 `Seal`; generic `Effects`; `fenced_current` | `kernel_seal` green with `decreases`; `link_seal_advance`, `link_fenced_current`; ported tests `a_seal_needs_a_majority_of_every_ensemble_the_winning_history_names` and `re_ranking_adopts_a_newly_promised_longer_history`; C2–C5 pass; N2–N4, N19, N20 fail |
| **R4** Holder machine | `src/stream/proposer/holder.rs` (from `append.rs`), `proposer/{reconfigure,mutation}.rs`, `writer/batch.rs` (shared with the append boundary), `verification/verus/{kernel_holder,stream_append_batch}` | `chosen`, `outcome`, the move sub-state, `End`, retired ballots; delete `close_resealed`'s special path | `kernel_holder` green; `link_holder_*`; `writer/tests/batch.rs` green; simulation `reconfigure` and `combined` green; C1, C7 pass; N10–N16, N21 fail |
| **R5** Thin shell | `src/stream/writer/{mod,append,reconfigure}.rs`, `src/stream/placement.rs`, `src/stream/repair*`, delete `writer/decision.rs` | Map contract verbs to the machines; delete `current_fence`, `CloseSelection`, `delete_stream`, `rebalance` and the barrier polling; the repairer uses `seal` and `StartMove` | Thinness grep passes (N23); simulation `repair` green; `writer/reconfigure.rs` has no quorum, rank or barrier code |
| **R6** Contract | `contract/src/{lib,reference,file,state,test_support}.rs` | `seal` doc per OD-A1; `end(s, e, at)` replaces `delete` (with the G8 owner); `Ended`; suite C1–C7 | C1–C7 pass on the reference journal and on DST |
| **L1** Translator | `verification/link/{translate.py,mappings.py,Bridge.lean}` | Structs, enums, `Seq`/`Map` views | Generates Lean for `KState`, `Seal` and `Holder` views; existing equivalences still pass |
| **L2** Equivalences | `verification/link/{specs.json,Equivalences.lean,controls.json,inventory.md}` | §4.4 | Each theorem has a Verus-side and a Lean-side control that fails inside it |
| **E1** Trace replay | `verification/lean/run_stream_traces.py`, `src/stream/keeper/simulation/*` (recording only), `src/stream/testing.rs` | §5.1 | Every seeded trace replays with identical effects; the existing mutation controls plus N1–N23 fail |
| **D1** Docs and inventory | TJ §3.1, §4.3, §5.3–5.5, §10.1; FI; `verification/verus/README.md`; `verification/link/inventory.md` | Rewrite to this kernel. Fix FI's area count (8 areas exist, FI lists 5). Remove "`Writer::reconfigure` not covered". Draft the RTDB doc changes for OD-A4, OD-A7 and GL OD-1 (§4.2 line "A `Reconfigure` waits for outstanding timed reservations"). RTDB is read-only for this workflow. | FI rows cite `Kernel.*` theorems; inventory rows equal the harness declarations |

**Order:**
- K0 → K1 → K2 → K3 is the critical path. Start it first, because K2 is the design gate.
- K4 runs in parallel with K1.
- R1 and R2 start after K1, so that Rust specs target existing Lean definitions.
- R3 needs R2 (wire). R4 needs R3, because a `Holder` is built from `Seal`'s seed. R5 needs R4.
- R6 needs R4 and OD-4/OD-A4.
- L1 starts with K1. L2 needs L1, R2, R3 and R4.
- E1 needs R3 and R4. D1 comes last.

---

## 7. Owner decisions

Converged decisions this boundary depends on:
- **GL OD-1:** timed entries leave the seal and the barrier.
- **GL OD-2:** generic `n` in code and proofs now; deployment as chosen there.
- **GL OD-3:** domain rule. Here it needs the keeper to hold zone labels (§4.2).
- **GL OD-4:** `End`.
- **GL OD-6:** no bookmark.

New decisions:

**OD-A1. State the seal contract (adds G2.6–G2.8; changes `contract/src/lib.rs:205`, which
today reads "Fences every append under a lower epoch and returns the head").**

Options:
- (a) Keep the one-line doc.
- (b) State four rules:
  1. `Ok(h)`: `h` covers every acknowledgement, and every entry through `h` was issued by a
     lower epoch (G2.8).
  2. `Fenced { current }`: the call sent no accept, and `current` is a promised epoch above
     `e`, or equal to `e` under another proposal. It is the maximum over the fencing majority
     (G2.7). It is **not** a promise that `current + 1` is free.
  3. `Unavailable`: the call may have fenced lower epochs and may have committed its own
     `Seal` link. A retry by the same writer converges.
  4. A same-writer re-seal of its open epoch returns `h ≥` every `Ok` it received and does
     not fence it (G2.6).

**Recommend (b).** RTDB already depends on all four (fact 12). Rule 2 is deliberately weaker
than draft C's freshness claim, which no implementation can meet.

**OD-A2. Delete the `Stale` refusal (changes TJ §5.3 step 2 and §5.5).**

Options:
- (a) Keep `Stale { links }`.
- (b) Keep it as a hint that no law uses.
- (c) Delete it.

Under (c):
- a keeper with a log always answers `Promise` by its promise rule;
- `Gone` from a majority drives locate through `Chain`;
- links are learned through `Fetch` and the named-ensembles loop.

**Recommend (c).** The S119 `stale-proposer` probe and its `departed-promises` control must
land with it. Safety never rested on `Stale` (fact 7). Departed keepers keep their chains, so
locate always has a verifiable source.

**OD-A3. Delete the `current_fence` `Check` round (refines the meaning of `Fenced.current`).**

Options:
- (a) Keep the extra round.
- (b) Keep it in the shell, allowed only to raise `current` or to weaken `Fenced` to
  `Unavailable`.
- (c) Delete it. `current` is the maximum promise in the fencing majority's own replies.

**Recommend (c).**
- Both compute a maximum over a quorum.
- (c) removes one round, four ad-hoc computations (fact 10) and the code path of `0dfab407`.
- RTDB's `competing_seal + 1` costs at most one retry when `current` is low (RTDB §4.2).

**OD-A4. What may follow `End`, and `close_at` (restates GL G8's "no epoch extends the
stream"; changes RTDB `server/src/multi/activation/recovery.rs:1275` and RTDB §4.2 "Lossless
source cut").**

Options for what follows `End`:
- (a) Nothing. An ended stream that still retains records can never be repaired, so G4 ends
  at `End`.
- (b) Only `Seal` and `Reconfigure` links. No record and no second `End`. The contract
  `seal` returns `Ended`.
- (c) Only a `Reconfigure` under the ballot that wrote `End`. Repair becomes impossible once
  that writer is gone.

Options for `close_at`:
- (i) Keep the election mode `CloseSelection::Exact` inside the seal.
- (ii) RTDB calls `seal(e)` with an epoch it chooses, checks `h` and the `View` floor, then
  calls the conditional `end(s, e, h + 1)`.

**Recommend (b) and (ii).**
- G8 becomes "no record, and no epoch visible to a consumer, extends the stream".
- (ii) makes the fence epoch RTDB's choice, as W4 requires.
- The floor freeze of `Close` moves to RTDB W5.
- RTDB's needed atomicity ("rejects every later append") follows from L6 and L17a: only this
  writer commits under `e`, and the conditional `end` refuses if it appended in between.

**OD-A5. `Seal` link body (GL item 18).**

Options:
- (a) `{identity, proposal}`, as today (TJ §4.3).
- (b) `{epoch, proposal}`.
- (c) `{epoch}` only.

**Recommend (b).**
- With L8, the proposal names the epoch's single author, which is RTDB A7's "seal identity"
  (RTDB §4.2).
- The repairer-tenure audit (TJ §5.6 step 4) moves to transport logs.

**OD-A6. Delete `Writer::rebalance` and `placement::rebalance` (removes a feature).**

Options:
- (a) Keep it.
- (b) Move it to ops tooling, as a policy over `StartMove`.
- (c) Delete it.

**Recommend (c).**
- No guarantee needs it, and it has no production caller (fact 11).
- Genesis rendezvous spreads load (RTDB §4.10).
- (b) can be added later without touching the kernel.

**OD-A7. State the one case where RTDB can see a move (refines RTDB §4.10 "RTDB observes no
moves" and G14.1).**

A move is transparent (L19b) while each of its two ensembles keeps a responsive majority,
which is A-loss(f) applied to both. For example: rotating `c → d` in `[a,b,c]`, then losing
`a` and `d` together, loses two of `[a,b,d]`. Appends then report `Unavailable`, as they would
for any quorum loss.

Options:
- (a) Keep the RTDB sentence as written.
- (b) Add "while no two members of either ensemble of the move fail together (A-loss)".

**Recommend (b).** It is an RTDB doc correction, not a behaviour change.

**OD-A8. Keepers enforce the full ballot on every mutation (implements GL G2.3 locally; wire
change).**

Options:
- (a) Keep the `(epoch, identity)` check (`keeper/rules.rs:364-369`). G2.3 then holds only by
  quorum intersection.
- (b) `Accept` and `Trim` carry `proposal`, and the keeper compares the full ballot.

**Recommend (b).**
- K2 and L7 become local rules.
- The Lean and Rust seal predicates stop disagreeing (fact 2).
- The cost is 16 bytes per mutation. The hard cutover makes the wire change free.
- This changes no consumer-visible guarantee: GL G2.3 already states it. It is listed here
  because it changes the keeper's acceptance rule.

**Not owner decisions, recorded for review:**
- one entry-index `cut` in kernel and wire (D7);
- the `(synced, len)` rank (§2.1);
- the barrier kept as a pure guard with no signature (D3);
- kernel record entries are leaves, with no ledger flag (D12);
- `Join` kept as a request (D1);
- the retired-ballot rule that makes A-issue structural (§2.3). The current code re-starts
  `Active` from the retained `recovery` at the same epoch, which is safe today only because a
  majority already promised above it;
- G13 and G14 liveness: Lean proves enabledness and measures; TLC checks fairness.
