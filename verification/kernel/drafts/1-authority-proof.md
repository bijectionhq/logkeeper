# Boundary 1: stream authority (seal, recover, reconfigure), proof-first draft

2026-12-02. Lens: proof-first. Snapshot: Logkeeper `origin/main` `521ad12d`
(`/Users/sachaichbiah/code/lk-kernel-design`, read-only). Guarantee IDs (G1–G14), assumptions
(A-*) and owner decisions (OD-1 … OD-10) are those of `verification/kernel/00-guarantees.md`
(**GL**). TJ = `verification/target-journal.md`, FI = `verification/formal-inventory.md`.
New owner decisions of this draft are numbered **OD-A1 …**.

The boundary owns everything that decides *who may commit* and *what a new writer adopts*:
the keeper's promise and link acceptance, the election and adoption of a history (seal), the
installation of that history on the members (recover), the per-entry commit rule over
governing ensembles, the classification of an append outcome as `Fenced`, and the
membership change (reconfigure). It does not own record retention (G6), reads (G5), the
authentication layer (G10/G11), or the repairer's *policy* (when to fence an idle stream,
G14.2–3), but it exports the laws those boundaries build on.

---

## 0. What I read, and what is true today

These facts drive the design; each is cited.

1. **The proposer is half sans-IO.** `src/stream/proposer/mod.rs` defines a clean machine
   (`Operation::advance(event, elapsed) -> Effects`, `Proposer::step` with tickets), and
   `proposer/driver.rs` (105 lines) is a thin async interpreter. But the seal does not run
   inside it end to end:
   - `writer/recovery.rs::choose` (lines 18–66) loops in async code: it runs the `Election`
     machine, then calls `adopted` / `uncommitted` (direct `io.call` for `Chain` and `Recover`),
     then `Recovery::adopt`, then `Recovery::quorate`, then asks *missing* named-ensemble
     keepers one by one with `tokio::time::timeout` (lines 52–62) and re-ranks with
     `Recovery::choose`. The decision "which history, under which quorum" is spread over
     async code that no proof sees.
   - `writer/mod.rs::seal_stream_as` (lines 297–370) holds further decisions: epoch
     comparison against the active epoch, `CloseSelection` matching, the `Stale` follow path,
     `close_resealed`.
   - `writer/reconfigure.rs::{change, barrier, settle, deliver}` (lines 577–700, 762–867) is
     a polling loop over `active.state.lock().proposer` with `tokio::time::sleep(20ms)` and
     `RPC_TIMEOUT / 10` waits. The barrier, the admission check, the link construction and the
     abort path are decisions in async code.
   - `writer/mod.rs::current_fence` (lines 954–967) turns a `Fenced` into `Unavailable` or
     enriches its epoch with a `Check` round. The two most recent fixes in this area are
     exactly here: `0dfab407` (resolve a refused append fence at the batch start: the
     governing ensemble was looked up at the wrong position) and `885c11f4` (require exact
     coverage for append success). Both are decisions in `writer/append.rs` outside the
     verified core.
2. **The verified core is scalar.** The Verus areas prove 3-boolean predicates:
   `seal_quorum(a,b,c)`, `committed_across(old_a..new_c)`, `reports_fenced(fences, held,
   sending)`, `outranks(...)` in `writer/decision.rs`, and `may_seal`, `may_append`,
   `link_follows`, `link_under_promise`, `stale`, `may_admit` in `keeper/rules.rs` and
   `keeper/chain.rs`. `verification/verus/stream_proposer/proof.rs` includes only
   `proposer/ticket.rs` and `writer/decision.rs`; no Verus proof touches `Election::advance`,
   `Recovery::choose`, `State::commit_links`, `State::fenced` or `SyncLane`. FI "Not covered"
   says so for `Writer::reconfigure`.
3. **The link is scalar and partly drifted.** `verification/link/specs.json` links
   `may_seal ↔ StreamJournal.SealAllowed`, `outranks ↔ SealRankBelow`, `acknowledged ↔
   QuorumAccepted`, tickets, etc. None of `seal_quorum`, `committed_across`,
   `reports_fenced`, or any `keeper/chain.rs` predicate is linked (they are Verus-only).
   Drift: Rust `may_seal(has_promise, current, epoch, same_identity)` is fed
   `identical = seal_matches(same epoch && same owner, stored proposal, requested proposal)`
   (`keeper/rules.rs:396–400`), i.e. identity **and proposal**; Lean `SealAllowed` is
   `k.promised < epoch ∨ (k.promised = epoch ∧ k.identity = identity)`
   (`StreamJournal.lean:46`), identity only. The link theorem is true of the booleans but the
   boolean means different things on the two sides.
4. **Mutations are bound to (epoch, identity), not to the proposal.** `rules::promised`
   (`keeper/rules.rs:364–369`) ignores the stored proposal, and `Request::{Append, Sync,
   Trim}` carry only `epoch` (`wire.rs:113–150`). G2.3 says "only with the same identity and
   proposal". Today this holds only through quorum intersection (a second proposal at the
   same epoch cannot gather a majority), not as a local keeper rule.
5. **The Lean model has a ghost writer.** `StreamJournal.Step` and `StreamIO.Next` model the
   keeper exactly, but the writer is an oracle `Writer { round, issued, advertised }`
   (`StreamJournal.lean:116–119`); `StreamIO.Next.choose` lets any two collected seal replies
   form a round (`StreamIO.lean:333–337`). Everything is `Fin 3`, records only, one fixed
   ensemble. Links and reconfiguration live in a separate abstract model:
   `StreamReconfiguration.committed_entries_agree_across_reconfiguration` covers **one**
   link and takes `Rules (through L epoch)` and `RulesAfter (governedBy L incoming) epoch` as
   hypotheses, not as consequences of a step relation (`StreamReconfiguration.lean:327–370`).
   No theorem composes a chain of reconfigurations, and none derives the hypotheses from the
   machines.
6. **Seal and close are fused.** `Recovery::adopt(links, tip, close)` chooses between a
   `Seal` and a `Close` link inside the seal (`proposer/recovery.rs`, `adopt`), and
   `Recovery::epoch_of` treats `Close` as a seal. `refusal()` treats a single `Deleted` as
   definite (`proposer/mod.rs:247–251`).
7. **The admission's signature is not used by any safety proof.** Lean
   `admission_transfers_prefix` and `two_copies_after_change`
   (`StreamReconfiguration.lean:383–425`) use only that the joiner durably *holds* the prefix
   (`L.voted d vote`). This confirms GL §4 item 16 from the proof side.
8. **`Stale` is not needed for safety.** The named-ensemble rule (TJ §5.5: a seal holds a
   majority of the ensemble at its chain head and of every ensemble the winning history names
   after it, `Recovery::quorate`) already forces a seal behind a committed `Reconfigure` onto
   the new ensemble, because the winning history of any majority of the old ensemble contains
   the committed link (G1 induction) and so names the new ensemble. `Stale` (`keeper/chain.rs:
   103`, `state.rs:873–879`) shortens that path and carries certificates; it is liveness and
   G10 plumbing, not a safety rule.

---

## 1. Guarantees delivered, and assumptions

| G | What this boundary must deliver | Part |
| --- | --- | --- |
| **G1** | One committed entry sequence across seals, reconfigurations, crashes; links take no LSN; committed positions never rewritten; no minority recovery. | All of it. This boundary is where G1 is decided. |
| **G2** | Seal covers every prior ack; nothing commits under a lower epoch or another proposal at the same epoch afterwards; mutations only under the caller's sealed ballot; same-epoch restart fenced; `Fenced` definite. | All of it. |
| **G3** | The classification half: `Fenced` is definite (nothing committed, ever); `Unavailable` is a prefix; success only on exact coverage. Conditional `at = head + 1`, retry identity and `Conflict` belong to the append boundary but use this boundary's commit function. | Classifier and commit function. |
| **G4** | Admission rule (joiner holds every entry through the link before it takes effect), and the domain rule checked at `Reconfigure` acceptance. Sync durability is the storage boundary's. | Admission and domain checks. |
| **G7** | Genesis is link 0 of the chain; a seal never re-creates. | Only that link 0 is the genesis digest. |
| **G8** | `End{size}` is a link appended under the caller's sealed ballot; after it no record and no second `End`. | The link rule. Retention is G6's. |
| **G13** | Seal obstruction-free; every proposer machine terminates on a bounded number of events. | Enabledness and `decreases`. |
| **G14.1, G14.3 (interface)** | A live writer's own reconfiguration never fences it and never changes its ballot; a move contains no seal, so a repair move costs at most the one seal the repairer chose. | The move machine. The repairer's idle policy is boundary "repair". |

Exported laws (consumed elsewhere): `committed` (the ghost `C(s)` and the per-keeper committed
cut) for G5/G6/G10; `epochOf(position)` from `Seal` intervals for G10 and `Leaf.writer_epoch`
deletion; "a keeper attests only its committed cut" for G10.

**Assumptions.** Safety (G1, G2, G3-classifier, G7, G8): A-crash, A-store, A-writers only. No
keys, no clocks, no timing. G4 adds A-loss(f) and A-domain. G13/G14 add A-sync. Nothing in this
boundary uses A-keys, A-crypto or A-clock: shares, certificates and admission signatures are
outside the kernel (see §2.4).

---

## 2. The minimal kernel

### 2.1 Values

```text
Ensemble   = { members : Vec<KeeperId>, f : u8 }      -- len = 2f+1, Nodup (OD-2: generic now)
Ballot     = { epoch : u64, proposer : (Identity, u128) }   -- the proposal nonce is part of it
Link       = Seal   { ballot }                        -- after the adopted history
           | Move   { slot : u8, member : Member }    -- "Reconfigure"; one slot per link
           | End    { size : Lsn }
Entry      = Records(run) | Link(index, previous_digest, ballot, at : Lsn, Link)
History    = Vec<Entry>       -- genesis is chain index 0, implicit
Cut        = { head : Lsn, chain_head : LinkIndex }   -- prefix of a History (publication cut)
```

Two derived functions are the only places where ensembles and epochs come from:
- `gov(history, i) : Ensemble` — the ensemble of the last `Move` before entry `i`, starting
  from the genesis ensemble. A `Move` entry itself is governed by **both** `gov(i-1)` and
  `gov(i+1)`.
- `epochOf(history, lsn) : Ballot` — the ballot of the last `Seal` before `lsn`
  (today `Recovery::epoch_of` and `Chain::epoch_of`; `Leaf.writer_epoch` is deleted, GL §4 item 17).

Rank for election: `rank(view) = (synced_ballot.epoch, entries.len())`. Within one epoch every
keeper holds a prefix of one proposer's entry order, so this is prefix order. The wire may keep
`(synced, tail, chain_tail)`; the lemma `tail + chainTail = length`
(`StreamReconfiguration.length_eq_tail_add_chainTail`) plus `rank_is_prefix_order` makes the two
equal on reachable states. The kernel definition uses the single length.

### 2.2 Keeper primitive: one total `step` for authority messages

Per stream, per keeper (the acceptor):

```text
Acceptor = { promise : Option<Ballot>, synced : Option<Ballot>,
             log : History (accepted, durable), cut : Cut (committed), floor : Lsn,
             ensemble_view : derived from log }

step : (Acceptor, Msg) -> (Acceptor, Reply)       -- deterministic, total, no I/O
Msg  = Promise { ballot, chain_head }             -- today Request::Seal
     | Install { ballot, from, entries, cut }      -- today Request::Sync (one rule for chunks)
     | Accept  { ballot, at, entries, cut }        -- today Request::Append (records and links)
     | Join    { authority }                       -- learner copy; verification is outside
Reply = Promised(view) | Installed(tail) | Accepted(tail) | Fenced(promise) | Conflict(cut)
      | NotMember | Ended(cut) | ...
```

Rules (each one Verus-proved, each one a Lean definition):
- **P1 promise.** Admit `Promise(b)` iff `promise = None ∨ promise.epoch < b.epoch ∨ promise = b`.
  `promise = b` is the idempotent retry. Anything else is `Fenced(promise)`. (Today `may_seal` +
  `seal_matches`; the Lean side must change from identity to the full ballot, §0.3.)
- **P2 mutation binding.** `Install`, `Accept` (and `Trim`, owned by retention) are admitted only
  if `promise = Some(b)` with the **full ballot** equal (§0.4, OD-A1). `Accept` additionally needs
  `synced = Some(b)`.
- **P3 continuation.** An accepted link continues the chain tail, at the record tail, with the
  previous digest (`link_follows`); no entry follows an `End` except `Seal`/`Move` links (OD-A2).
- **P4 committed prefix is immutable.** `Install`/`Accept` never replace an entry at or below
  `cut` unless identical (`preserves_head`, `may_replace_link`), and `cut` is monotone and within
  `log` (`sync_head_valid`, `publication_cut`).
- **P5 move acceptance.** A `Move` is accepted only if the resulting ensemble keeps the domain
  rule (no domain holds more than `f` members, OD-3) and the slot's new member is not already a
  member. Domain labels come from the roster, which the keeper already holds for `Join`
  (`state.rs:692–700`).
- **P6 learner.** A learner (`Join`ed, not a member of `gov`) accepts promises and entries; the
  proposer does not count it until the `Move` naming it. Its admission is the reply
  `Accepted(tail)` with `tail = assigned` and `ledger_complete` (`may_admit`); **no signature**.

Everything else the keeper does today on these requests (bookmark, replay mark, staged timed
originals, opening-namespace quota, close-floor freeze, `Damaged`) is deleted or belongs to
another boundary (§2.5).

### 2.3 Proposer primitives: two pure machines

Both are `advance(&mut self, Event) -> Effects` with no clock reads inside: time arrives only
as `Event::Expired(slot)` and `Event::Timer`, exactly as `proposer/mod.rs` already does.

**Machine S: `Seal`** (replaces `Election` + `Recovery` + the async loop in
`writer/recovery.rs::choose` + `SyncLane` + the seal publication in `seal_stream_as`).

```text
Seal::new(stream, known_chain : VerifiedChain, ballot) -> Seal
Event  = Invoke | Reply(KeeperId, Reply) | Expired(KeeperId) | Timer
Effects= Send(KeeperId, Msg)* | Complete(SealOutcome)
SealOutcome = Sealed { history_cut : Cut, ensemble : Ensemble, epoch_state : Epoch }
            | Follow(links)        -- a Stale hint with verifiable links: re-run on the new chain
            | Fenced(Ballot)       -- definite: a higher promise exists (see L7)
            | Unavailable
```

Phases, all inside the machine:
1. **Elect.** Send `Promise(b)` to every member of `gov(known_chain)`. Collect `Promised(view)`.
2. **Adopt.** Choose the source with maximal `rank`; fetch its entries above the highest
   committed cut among the promises (today `adopted`/`uncommitted` do this with direct I/O; here
   they are `Send(source, Recover)` effects and `Reply` events).
3. **Quorate.** For every ensemble the adopted history names after `known_chain.head`
   (`Recovery::named`), require a promise majority. If some named member has not been asked,
   emit `Promise(b)` to it and **re-rank over all promises** (today lines 41–65 of
   `writer/recovery.rs`). Each pass consumes at least one link, so the loop is bounded by the
   adopted chain length (the `decreases` measure).
4. **Install.** Append `Seal{b}` after the adopted history and `Install` it on every member of
   the final ensemble (today `SyncLane`, kept as a sub-machine).
5. **Publish.** Complete when a majority of the final ensemble has installed and accepted a
   publication of `Cut(adopted tail, seal link)`.

No `close` parameter, no `CloseSelection`, no bookmark, no replay mark (§2.5).

**Machine E: `Epoch`** (the existing `proposer/append.rs::State` plus the move, absorbing
`writer/reconfigure.rs::{change, barrier, settle, deliver}` and the decision half of
`writer/append.rs`).

```text
Epoch::from(Sealed) -> Epoch
Event   = Submit(waiter, at, records) | ProposeLink(Link) | StartMove(slot, spare)
        | LaneReply(KeeperId, Reply) | Expired(KeeperId) | Timer
Effects = Send(KeeperId, Msg)* | Resolve(waiter, Outcome)* | MoveDone(MoveOutcome)
Outcome = Ok(last) | Fenced(Ballot) | Refused(Conflict|TooLarge|Full|Trimmed) | Unavailable
```

Its pure core is three functions, which are the heart of the Verus proof:
- `commit(&self) -> Cut` — the longest prefix in which every record has a majority of `gov(at)`
  accepting it at `b`, and every link a majority of `gov` before **and** after it
  (`commit_links` + `advance` in `proposer/append.rs:1011–1060`). Prefix-closed by construction.
- `classify(&self, waiter) -> Option<Outcome>` — `Ok(last)` only when `commit` covers the whole
  submitted span **and** a publication of a covering cut reached a majority
  (`publication`, `885c11f4`); `Fenced` only when a majority of `gov(first position of the
  span)` refused with a fence and no lane may hold any entry of the span (`fenced`,
  `reports_fenced`, `0dfab407`); otherwise `None` (pending) or `Unavailable`.
- `move_step(&mut self, ...)` — the move as states of this machine, not a separate task:
  `Joining → CatchingUp → Holding → Linked(index) → Settled | Aborted`. `Holding` is the barrier
  (`hold`, `holds_tail`, `may_link` already in `State`). `Linked` appends `Move{slot, member}` at
  the assigned tail through the same `ProposeLink` path. `Settled` is `commit() ≥ index` plus a
  covering publication on both ensembles (`link_settled`). Abort is an `Expired(joiner)` while
  `Holding`; it emits no link. **The move emits no `Promise`**: it can never change the ballot.

`End{size}` is `ProposeLink(End{size})`, accepted by the machine only when `size = head` and no
submission is pending above `head` (conditional, like `at = head + 1`).

### 2.4 What is not in the kernel (authority side)

| Mechanism | Verdict | Where it goes |
| --- | --- | --- |
| Admission **signature** in `Reconfigure` (`writer/reconfigure.rs:790–835`, `Statement::Admission`) | **Delete** (GL §4 item 16, confirmed by §0.7). | The ack is `Accepted(tail = assigned)` from a complete ledger. |
| `Close` link, `CloseSelection`, `close`/`close_at` inside the seal (`writer/mod.rs:297–420`, `Recovery::adopt`) | **Fold** into `End` appended after a normal seal (OD-4, OD-A3). | `close_at(head, floor)` = `seal(e)` then `end(e, size = head)`; the floor check moves to RTDB, which reads the `View`. |
| `Delete` link, tombstones, the single-`Deleted`-is-definite rule (`proposer/mod.rs:247`) | **Fold** into `End` + G6. | `Ended` is definite only from a keeper whose **committed** cut contains `End` (law L10). |
| `Enroll`/`Retire` as links (`writer/reconfigure.rs:337–395`, `journal_link`) | **Fold** into journal-stream records (GL §4 item 19). | The kernel link kinds are exactly `Seal`, `Move`, `End`; placement and verifiers read the records. |
| Bookmark / replay in `Recovery::choose` and `Sync` (`recovery.rs` `choose`, `rules.rs` Sync branch) | **Delete** (OD-6). | Removes the `Corrupted` branch and the `with_replay` plumbing from the seal. |
| Timed entries in recovery (`fetch_run` `Entry::Timed`, `SyncLane` timed handling) | **Move out** (OD-1). | Records are opaque; the seal no longer special-cases any entry. |
| `Stale { links }` refusal | **Keep as a hint.** No safety law may depend on it (§0.8). | Liveness and certificate delivery; `Follow` outcome of machine S. |
| `current_fence` `Check` round (`writer/mod.rs:954–995`) | **Keep in the shell, restricted.** | It may only raise `Fenced.current` or weaken `Fenced` to `Unavailable`; it may never produce `Fenced` from a non-`Fenced` classification (law L7b). |
| `preserves_failure_domains` (`writer/authority.rs:382–401`) | **Replace** by keeper rule P5 and the verifier check (OD-3). | Writer-side check stays as an early refusal only. |
| `stats`, `in_progress`, `stalls`, `counted_change` | Shell. | Unchanged, outside proofs. |
| Keyed opening (`writer/opening.rs`, quota carve-out in `state.rs:628–638`) | **Move out** (OD-7). | Not authority. |
| `SealPolicy` (`writer/mod.rs:65`, `keeper/mod.rs:70`) | **Delete** (GL §4 item 12). | — |
| `Slot::{First, Second, Third}`, `[KeeperId; 3]`, `QUORUM = 2`, `seal_quorum(a,b,c)` | **Restate generic** (OD-2). | `Ensemble`, `majority(&[bool])`. |

### 2.5 The thin shell

After the change the async shell for this boundary is:
- `proposer/driver.rs` (unchanged in shape): interpret `Effects`, feed `Event`s, own timers.
- `Writer::seal(stream, epoch)`: look up the stream's verified chain, take the stream's
  mutation lock, `driver::run(Seal::new(...))`, install the resulting `Epoch` as the active
  epoch, map `SealOutcome` to `JournalError`.
- `Writer::reconfigure(stream, slot, spare)`: send `StartMove` to the active `Epoch` and await
  `MoveDone`.
- The active-epoch task: one loop that feeds `LaneReply`/`Expired`/`Timer` into `Epoch` and
  executes its effects (today spread across `writer/append.rs` and `writer/reconfigure.rs`).

**Shell rule (grep gate):** no file in `src/stream/writer/` matches on `Reply::` or `Refusal::`,
compares epochs, counts members, or constructs a `Link`. Those live in `src/stream/proposer/`
(pure) and `src/stream/keeper/{rules,chain}.rs` (pure).

---

## 3. Core laws and the Lean model

### 3.1 Model structure

One model, entries not records, generic `n`, and **the proposer is the real machine, not a
ghost oracle**:

```text
Logkeeper/Kernel/Quorum.lean     Ensemble (List K, Nodup, length = 2f+1), Majority, majorities_overlap,
                                 DomainRule, majority_after_domain_loss
Logkeeper/Kernel/Entry.lean      Entry, Link, History, tail, chainTail, gov, epochOf, rank, Cut, CutOK
Logkeeper/Kernel/Acceptor.lean   Acceptor, Msg, Reply, step : Acceptor → Msg → Acceptor × Reply
Logkeeper/Kernel/Seal.lean       Seal machine: state, Event, Effects, advance
Logkeeper/Kernel/Epoch.lean      Epoch machine: commit, classify, move_step, advance
Logkeeper/Kernel/System.lean     World = keepers × proposers × network (multiset; loss, dup, reorder)
                                 Next: deliver | drop | dup | proposerStep | proposerCrash
                                       | keeperRestart (durable kept) ; Reachable
Logkeeper/Kernel/Committed.lean  Chosen, C(s), the laws L1–L12 below
```

`System.Next.proposerStep` applies **`Seal.advance` / `Epoch.advance`**, the same Lean
definitions that the Verus link proves equal to the Rust functions. That is what closes the
known gap: today `StreamIO.Next.choose` lets any two collected seal replies make a round and
`Writer.issued` is an oracle; in the new model the round, the adopted history, the issued
entries and the advertised cuts are fields of the proposer machine state, and every one of
them is produced by `advance`.

### 3.2 Definitions the laws use

- `Chosen σ b h` : there is a set `Q` such that for every entry index `i < |h|`, `Q ∩ gov(h, i)` is a
  majority of `gov(h, i)` (both ensembles for a `Move`), and every keeper in `Q` durably holds a
  log at ballot `b` with `h` as a prefix. (Generalizes `PrefixAgreement.Chosen` from one fixed
  member list to the per-entry governing ensemble.)
- `C σ` : the longest `h` with `∃ b, Chosen σ b h` (well defined by L1).
- `committedAt σ k` : keeper `k`'s `log.take(cut)`.
- `sealed σ p b h` : proposer `p` completed machine S with `Sealed` at ballot `b` and cut `h`.
- `acked σ w` : machine E resolved waiter `w` with `Ok(last)`.

### 3.3 Laws (ready to become Lean theorems)

All quantify over `Reachable σ` and use only A-crash, A-store, A-writers unless noted.

- **L1 `chosen_prefix_agree`** (G1). `Chosen σ b₁ h₁ → Chosen σ b₂ h₂ → h₁ <+: h₂ ∨ h₂ <+: h₁`.
  This replaces `committed_entries_agree_across_reconfiguration` (one link) with any number of
  `Move` links, proved by induction on the chain using the both-majorities rule at each link.
- **L2 `committed_is_prefix_of_C`** (G1). `committedAt σ k <+: C σ` for every keeper `k`, and
  `Next σ σ' → C σ <+: C σ'` (only grows; never rewound or rewritten).
- **L3 `links_take_no_lsn`, `records_contiguous`** (G1, A1). For `h = C σ`: the LSNs of the records
  of `h` are `1..tail h`, and a link's `at` is the tail before it. (Restated from
  `StreamReconfiguration.link_takes_no_lsn`.)
- **L4 `seal_covers_chosen`** (G2.1, G2.2, R-G6). `sealed σ p b h → Chosen σ b' h' → b'.epoch < b.epoch
  → h' <+: h`. Stated without time: any history chosen at a lower epoch, before or after the
  seal, is inside the seal's cut. (Restates `later_ballot_inherits_chosen_prefix` over `gov`.)
  Corollary `seal_covers_acks`: every `acked` waiter of a lower epoch has its records in `h`.
- **L5 `one_proposer_per_epoch`** (G2.2, G2.4). If two distinct ballots `b ≠ b'` with
  `b.epoch = b'.epoch` both have a promise majority of the same governing ensemble, contradiction.
  Corollary: a restart with a new proposal at the same epoch never seals.
- **L6 `mutation_under_own_ballot`** (G2.3). Every entry in any keeper's log at a position written
  in epoch `e` was sent by the unique proposer `p` whose ballot has epoch `e` and which completed
  `Promise` on that keeper (local, from P2; no quorum argument needed once OD-A1 holds).
- **L7 `fenced_is_definite`** (G2.5, G3). If machine E resolves `w` with `Fenced`, then for every
  `σ'` reachable from `σ`, no entry of `w`'s span is in `C σ'`. Plus **L7b
  `shell_never_strengthens`**: the shell's mapping from `Outcome` to `JournalError` is monotone in
  the order `Fenced ⊑ Unavailable`, `Ok`, `Refused ⊑ Unavailable` (it may weaken, never invent).
- **L8 `ok_is_exact`** (G3). `Ok(last)` only if every position in `at ..= last` is in `C σ` with
  the submitted payloads, and a majority of each governing ensemble holds a publication covering
  `last`. (`885c11f4` becomes a theorem.)
- **L9 `move_needs_both_majorities`** and **`admission_transfers_prefix_n`** (G1, G4). A `Move`
  link in `C σ` was accepted by a majority of `gov` before it and of `gov` after it; and every entry
  of `C σ` up to the link is durably held by a majority of the incoming ensemble. Generalizes
  `two_copies_after_change` / `admission_transfers_prefix` from `[a,b,c] → [a,b,d]` to `n = 2f+1`.
  Uses no signature.
- **L10 `end_is_terminal`** (G8). If `End{z} ∈ C σ` then for every `σ'`: `tail (C σ') = z`, and no
  second `End` is in `C σ'`. Links after `End` are only `Seal` and `Move` (OD-A2). Plus
  `ended_reply_definite`: a keeper replies `Ended` only if `End` is in `committedAt σ k`.
- **L11 `domain_rule_invariant`** (G4, OD-3). Every `gov(C σ, i)` satisfies `DomainRule f`.
  Corollary (A-domain, A-loss): `majority_after_domain_loss`: removing all members of any single
  domain leaves a majority of every governing ensemble (restates
  `JournalRefinement.distinct_zone_configuration_has_majority_after_loss`).
- **L12 `no_minority_recovery`** (G1). `sealed σ p b h` implies a promise majority of every
  ensemble in `gov(h, ·)` after the proposer's verified chain head (the named-ensemble rule).
- **L13 `own_move_never_fences`** (G14.1). Along any run of machine E with ballot `b` in which no
  other proposer promises, `move_step` never produces `Fenced`, and no event of the move emits
  `Promise`. (A fence can only come from another ballot.)
- **L14 `machines_terminate`** (G13.5). `Seal` and `Epoch.move_step` admit a measure that every
  non-`Pending` `advance` decreases: for S, `(unasked named members, adopted chain length −
  quorate ensembles, outstanding tickets)`; for the move, `(phase, joiner lag)`; each `Expired` or
  `Reply` consumes a ticket (`StreamProposer.schedule_receive` already proves the ticket half).

Liveness beyond enabledness (G13.1–2, G14) is a TLC check with fairness in
`verification/119-stream-journal` and is not stated as a Lean theorem here.

**What `Stale` does to the proofs.** `Acceptor.step` on `Promise` may reply `Stale` or `Promised`
nondeterministically whenever `chain::stale` holds (modeled as an oracle bit). L1–L12 must hold
for every choice of that bit. That is the formal statement of "Stale is a hint".

### 3.4 Keep, restate, retire (Lean)

| File | Verdict | Reason |
| --- | --- | --- |
| `PrefixAgreement.lean` | **Keep**, generalize `Chosen`/`Rules` from `members` to `gov`. | Its proof shape (`later_ballot_inherits_chosen_prefix`, `every_chosen_prefix_agrees`) is the L1/L4 core. |
| `DurableAcceptor.lean` | **Keep**, ballot becomes `Ballot` (lex on epoch only, equality on proposer). | It is the acceptor's durable promise/accept; `durable_acceptor_traces_supply_quorum_reply_coverage` gives `ReplyCoverage` for free. |
| `JournalRefinement.lean` | **Restate** into `Kernel/Quorum.lean`: keep `Majority`, `majorities_overlap`, `durable_fence_excludes_stale_majority`, `distinct_zone_configuration_has_majority_after_loss`; drop the `Kernel.Step` part (lines 104–236). | GL §4 item 25. |
| `StreamReconfiguration.lean` | **Restate.** Keep `Entry`, `records`, `links`, `tail`, `chainTail`, `link_takes_no_lsn`, `rank_is_prefix_order`, `CutOK` lemmas; generalize the handoff to a chain (L1, L9); move `certificate_has_genuine_signer` / `certified_statement_is_committed` to `Attest`; move `one_genesis_per_stream` / `fresh_nonce_gives_fresh_id` to the identity boundary; retire `deleted_id_is_never_recreated` (replaced by L10 + G7's `Ended`). | Single-link theorem with hypotheses becomes chain theorem with derived hypotheses. |
| `StreamJournal.lean` | **Restate** as `Kernel/Acceptor.lean`: relation `Step` → total `step`; `Keeper.history` becomes entries; `SealAllowed` takes the full ballot; `KeeperId := Fin 3` → generic. Keep `append_requires_sync`, `seal_tie_has_same_identity` (renamed `seal_tie_has_same_ballot`), `trim_below_head` as lemmas; `keeper_step_refines_durable_acceptor` stays as the bridge. | Exact keeper model, wrong shape (relation, records only, Fin 3). |
| `StreamIO.lean` | **Restate** as `Kernel/System.lean`: keep packets, `deliver`/`drop`/`restart`, reply evidence; **replace the ghost `Writer` and the `choose`/`certify`/`issue` actions by proposer machine steps**. The capacity/pending part (`rejectCapacity`, `discard`, `loseAppend`) goes to the append boundary. | This is the refinement gap. |
| `StreamWriter.lean` | **Keep** `same_epoch_agrees`, `recovery_agrees`, `recovery_record`, `sendable_*` as lemmas over the new System; **retire** `delete_quorum_blocks_live_quorum`. | Delete is gone. |
| `StreamRecovery.lean` | **Keep** the run/recover-reply lemmas (used by machine S's Adopt/Install); move `Dispatch`, `append_dispatch_after_freeze`, `issued_position_cannot_be_reassigned` to the append boundary. | — |
| `StreamProposer.lean` | **Keep**, generalize `Fin 3` slots to `Fin n`. | Ticket schedule = driver correctness. |
| `StreamRpc.lean` | **Retire** `delete_reply_tombstone`, `delete_completion`, `tombstone_persists`, `delete_blocks_future_quorum`; rest to head/read boundary. | Delete is gone. |
| `StreamReplacement.lean`, `Kernel.lean` | **Retire** (GL §4 items 24–25). `StreamTrace.lean` drops the import. | — |

---

## 4. Rust shape, Verus, and the Verus-to-Lean link

### 4.1 The verified kernel (pure)

| Function (target) | Today | Verus law (postcondition) | Lean counterpart |
| --- | --- | --- | --- |
| `kernel::quorum::majority(votes: &[bool]) -> bool` | `seal_quorum(a,b,c)`, `QUORUM`, `head_quorum` | `r == (count(votes) * 2 > votes.len())` | `Quorum.Majority` |
| `kernel::quorum::both(old: &[bool], new: &[bool]) -> bool` | `committed_across` | `r == majority(old) && majority(new)` | `Entry.MoveCommitted` |
| `kernel::quorum::domain_rule(zones: &[Zone], f) -> bool` | `preserves_failure_domains` (writer side) | `r == ∀ z, count(zones, z) <= f` | `Quorum.DomainRule` |
| `keeper::rules::may_promise(promise, b) -> bool` | `may_seal` + `seal_matches` | `r == (promise.is_none() || promise.epoch < b.epoch || promise == b)` | `Acceptor.PromiseAdmitted` |
| `keeper::rules::bound(promise, synced, b) -> Admit` | `promised` + `may_append` | `Accept ⇒ promise == Some(b) && synced == Some(b)` | `Acceptor.MutationAdmitted` |
| `keeper::chain::{link_follows, may_replace_link, publication_cut, may_admit}` | same | unchanged plus `End`/`Move` cases | `Entry.Follows`, `CutOK`, `Admitted` |
| `keeper::acceptor::step(&Acceptor, &Msg) -> (Acceptor, Reply)` | `rules::decide` + `Stream::apply` (`state.rs:584–1700`) | P1–P6 as postconditions on the abstract view (`spec fn view(&self) -> AcceptorSpec`) | `Acceptor.step` |
| `proposer::seal::Seal::advance` | `Election::advance`, `Recovery::{choose, adopt, named, quorate}`, `SyncLane`, `writer/recovery.rs::choose` | `Complete(Sealed{..}) ⇒ quorate(named) && rank-max source && seal link follows adopted chain`; `decreases measure` | `Seal.advance` |
| `proposer::epoch::Epoch::{commit, classify, move_step, advance}` | `proposer/append.rs::State` + `writer/reconfigure.rs` + decision half of `writer/append.rs` | `commit` majority per entry, both for `Move`, prefix-closed, monotone; `classify` = L7/L8 shape; `move_step` emits no `Promise` | `Epoch.*` |
| `proposer::ticket::*` | same | unchanged | `StreamProposer.*` |

The kernel types use `Vec`/slices and `u64`; no `Arc`, `Mutex`, `Instant`, `tokio`, `BTreeMap`
iteration order assumptions in specs (Verus `Map`/`Seq` views). `Effects` becomes a `Vec<Send>`
instead of `Pair`/`Round` arity variants (generic `n`).

### 4.2 Verus areas (replace by restating)

- `kernel_quorum` (new): `majority`, `both`, `domain_rule`, plus the lemma
  `two_majorities_share_a_member(n)` over `Seq<bool>` (pigeonhole), replacing the 3-boolean
  `two_majorities_of_one_ensemble_share_a_member`.
- `stream_keeper` + `stream_chain` → `kernel_acceptor`: rule predicates and `step` over the
  abstract view. Keeps every existing control (they mutate the same functions) and adds:
  `promise-ignores-proposal`, `accept-on-epoch-only`, `move-breaks-domain-rule`,
  `record-after-end`.
- `stream_proposer` + the seal/fence parts of `stream_writer` → `kernel_seal` and `kernel_epoch`.
  `stream_writer`'s head-sampling laws go to the head boundary; `stream_append_batch`'s exact
  coverage laws become `classify` laws here (shared ownership noted in §6).

### 4.3 Link equivalences

The link today extracts "the single result postcondition" of scalar functions
(`verification/link/README.md`). Whole-function links need the translator to emit Verus
`struct`/`enum` specs and `Seq`/`Map` views as Lean structures (the README already maps `Seq` →
`List`, `Map` → option function). New equivalences:

| Link theorem | Verus spec | Lean definition |
| --- | --- | --- |
| `link_majority` | `majority` | `Quorum.Majority` (via `Bool` list count) |
| `link_both` | `both` | `Entry.MoveCommitted` |
| `link_domain_rule` | `domain_rule` | `Quorum.DomainRule` |
| `link_may_promise` | `may_promise` | `Acceptor.PromiseAdmitted` (**fixes §0.3 drift**: both take the full ballot) |
| `link_bound` | `bound` | `Acceptor.MutationAdmitted` |
| `link_acceptor_step` | `step` postcondition on `view()` | `Acceptor.step` |
| `link_rank` | `rank` | `Entry.rank` (and existing `link_outranks` as a corollary) |
| `link_commit` | `Epoch::commit` spec | `Epoch.commit` |
| `link_classify` | `Epoch::classify` spec | `Epoch.classify` |
| `link_seal_advance` | `Seal::advance` spec | `Seal.advance` |
| `link_epoch_advance` | `Epoch::advance` spec | `Epoch.advance` |

Retired as standalone links once their parents are linked: `link_may_seal`, `link_covers`,
`link_acknowledged` (corollaries of `link_commit`), `seal_matches`.

**The refinement theorem, end to end.** (i) Verus: Rust `advance`/`step` satisfy their specs.
(ii) Link: those specs are the Lean `advance`/`step`. (iii) Lean: `System.Next` uses exactly those
functions, and L1–L14 hold for every `Reachable` state. (iv) Trusted: the driver delivers each
`Effects` send at most once per ticket and feeds back only matching replies (proved for tickets in
`StreamProposer.schedule_effect`), the transport authenticates identity (A-writers), and storage
meets A-store. That is the proof that "driving the election/copy machines and
`Writer::reconfigure` as a whole refines a Lean step relation".

---

## 5. Evidence besides proofs

### 5.1 Differential trace replay

- Instrument the seeded simulator (`src/stream/keeper/simulation/{recovery,reconfigure,combined}.rs`)
  to record, per proposer machine, the sequence `(event, effects)` and, per keeper, `(msg, reply,
  durable delta)`.
- Extend `verification/lean/run_stream_traces.py` to replay both: the keeper rows through
  `Acceptor.step` (as today through Study 119 `Step`), and the proposer rows through the Lean
  `Seal.advance` / `Epoch.advance` as executable `#eval` definitions, requiring **identical
  effects**. This catches translator bugs the link cannot (the translator is in the trusted base,
  link README "Representations").
- On every replayed global state, check L1, L2, L10, L11 as decidable predicates.

### 5.2 Negative controls (each must fail at a named law)

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | `majority` counts `>= n/2` (one member of three) | `kernel_quorum` postcondition; Lean `L5`, `L12` |
| N2 | `both` returns `majority(old)` only (Study 119 `link-outgoing-only`) | `link_both`; Lean L1, L9 |
| N3 | `rank` ignores the chain length (tail only) | `link_rank`; Lean `rank_is_prefix_order` |
| N4 | unsynced view outranks synced | `link_rank`; L4 |
| N5 | `may_promise` admits `promise.epoch == b.epoch` with a different proposer | `link_may_promise`; L5 |
| N6 | `bound` compares epoch only (today's behaviour, §0.4) | `link_bound`; L6 |
| N7 | `Seal` skips the named-ensemble re-check (accept head ensemble majority only; Study 119 `seal-chain-head-only`) | `kernel_seal`; L12, L1 |
| N8 | `commit` commits a record after an uncommitted link (not prefix-closed) | `kernel_epoch`; L1, L2 |
| N9 | `classify` reports `Fenced` while a lane may hold an entry (`fenced-while-held`) | L7 |
| N10 | `classify` resolves the fence ensemble at the span's last position (revert of `0dfab407`) | L7 (needs a move inside the span: add a TLC/sim witness) |
| N11 | `classify` returns `Ok` when coverage misses one record (revert of `885c11f4`) | L8 |
| N12 | `move_step` links before the joiner holds the assigned tail | L9 (`admission_transfers_prefix_n`) |
| N13 | keeper accepts a `Move` that puts `f+1` members in one domain | P5 / L11 |
| N14 | keeper accepts a record after `End` | L10 |
| N15 | `move_step` emits `Promise` on abort (re-seal to recover) | L13 |
| N16 | shell maps `Unavailable` to `Fenced` when `current_fence` sees a higher promise | L7b |
| P1 (positive) | keeper never sends `Stale` | all safety laws still prove; only the TLC liveness witness for "follow" changes |
| P2 (positive) | delete the admission signature | L9 still proves |

The positive controls are as important as the negative ones: they are the evidence for the two
deletions (Stale as hint, admission signature).

### 5.3 TLC

Update `verification/119-stream-journal/StreamJournal.tla`: ballots with proposals, `End`,
domain labels, and drop the `replacement` scenario (GL §4 item 24). Add a 5-keeper `reconfigure`
scenario with 2-2-1 domains, small bounds, to test the generic-`n` rules. Keep `takeover`
(2.1M states) as the regression for L4/L12. Add fairness for G13.2 and L13.

---

## 6. Implementation steps (ordered, with file ownership and gates)

Each step is one agent's ownership unit. "Owns" means the only files the step may edit.

| # | Step | Owns | Acceptance gate |
| --- | --- | --- | --- |
| A1 | Lean quorum and entries, generic `n` | `verification/lean/Logkeeper/Kernel/{Quorum,Entry}.lean`, `lakefile` entry | `lake build`; `majorities_overlap`, `rank_is_prefix_order`, `link_takes_no_lsn`, `majority_after_domain_loss` proved for all `f`; axiom audit = `propext`, `Classical.choice`, `Quot.sound`. |
| A2 | Lean acceptor as a total `step` | `Kernel/Acceptor.lean` | P1–P6 lemmas; `step_refines_durable_acceptor`; Lean controls for N5, N6, N13, N14 fail at the named lemma. |
| A3 | Lean machines S and E | `Kernel/Seal.lean`, `Kernel/Epoch.lean` | Executable (`#eval` on a 3-keeper and a 5-keeper example); L13, L14 proved. |
| A4 | Lean system and safety laws | `Kernel/System.lean`, `Kernel/Committed.lean` | L1–L12 proved with no `sorry`; Lean controls N1–N4, N7–N12 fail; positive controls P1, P2 still prove. **Design gate: if L1 needs the admission signature or `Stale`, stop and report.** |
| R1 | Generic ensemble in Rust | `src/stream/proposer/{mod,driver,ticket}.rs`, new `src/stream/kernel/quorum.rs`, `src/stream/writer/decision.rs` (moved to `proposer/decision.rs`) | `Slot`/`[KeeperId;3]`/`QUORUM` gone from `proposer/`; `cargo test -p logkeeper stream::` passes; `kernel_quorum` Verus area green with its controls. |
| R2 | Full-ballot binding | `src/stream/wire.rs` (Append/Sync/Trim carry `proposal`), `src/stream/codec*`, `src/stream/keeper/rules.rs` (`may_promise`, `bound`) | Wire tables regenerated (`check_journal_wire.py`); `kernel_acceptor` controls N5, N6 fail; simulation green. |
| R3 | Link kinds `Seal`/`Move`/`End`; delete `Close`/`Delete`/`Enroll`/`Retire` links in authority paths | `src/stream/keeper/chain.rs`, `history/src/chain.rs` (link kinds only; verification is G10's boundary, coordinate), `src/stream/proposer/recovery.rs` (`adopt`, `epoch_of`), `src/stream/proposer/mod.rs` (`refusal`) | N14 fails at P3; `Ended` definite only from committed cut (unit test + L10 replay check). Depends on OD-4, OD-A2. |
| R4 | Machine S absorbs the seal | new `src/stream/proposer/seal.rs` (from `recovery.rs`), `src/stream/writer/recovery.rs` (reduced to `driver::run`), `src/stream/writer/mod.rs::seal_stream_as` | Shell grep gate (§2.5) passes for `writer/recovery.rs` and `seal_stream_as`; `CloseSelection` deleted; `kernel_seal` Verus area green with N3, N4, N7; existing `recovery.rs` unit tests (`a_seal_needs_a_majority_of_every_ensemble_the_winning_history_names`, `re_ranking_adopts_a_newly_promised_longer_history`) ported and green. |
| R5 | Machine E absorbs the move and the outcome decision | `src/stream/proposer/append.rs` → `proposer/epoch.rs`, `src/stream/proposer/reconfigure.rs` (catch-up), `src/stream/writer/reconfigure.rs` (reduced to `StartMove`/`MoveDone`), decision half of `src/stream/writer/append.rs`, `src/stream/writer/batch.rs` (coverage, shared with the append boundary) | No `tokio::time::sleep` polling in `writer/reconfigure.rs`; admission signature removed; P5 domain check in `keeper/chain.rs::valid_reconfigure`; `kernel_epoch` green with N8–N12, N15; simulation `reconfigure` and `combined` green. |
| R6 | Acceptor `step` extraction | `src/stream/keeper/state.rs` (split decide/apply into pure `acceptor::step` + persistence), new `src/stream/keeper/acceptor.rs` | `kernel_acceptor` proves P1–P6 on `step`; keeper tests and WAL replay tests green; no change to WAL bytes beyond R2/R3. |
| L1 | Translator for structs, enums, `Seq`/`Map` views | `verification/link/{translate.py,mappings.py,Bridge.lean,specs.json}` | Generates Lean for `Acceptor`, `Seal`, `Epoch` spec views; existing 38 equivalences still pass. |
| L2 | Equivalences | `verification/link/Equivalences.lean`, `controls.json`, `inventory.md` | All §4.3 theorems proved; each has a Verus-side and a Lean-side control that fails inside the named theorem. |
| E1 | Differential replay | `verification/lean/run_stream_traces.py`, `src/stream/keeper/simulation/*` (recording only), `src/stream/testing.rs` | Every seeded trace replays with identical effects; L1/L2/L10/L11 checked per state; the 45 existing mutation controls plus N1–N16 fail. |
| E2 | TLC update | `verification/119-stream-journal/*` | New baselines recorded in `EXPECTED.md`; 5-keeper scenario passes; `replacement` removed. |
| D1 | Retire and document | delete `Kernel.lean`, `StreamReplacement.lean`, retired theorems (§3.4); `verification/formal-inventory.md`; `verification/verus/README.md`; TJ §5, §16 | FI lists the new areas and counts (fixes "five areas" drift), and "Not covered" no longer lists `Writer::reconfigure`. |

Order and parallelism: A1 → A2 → A3 → A4 is the critical path and starts first (design gate in A4).
R1 and R2 can start with A1. R3 waits for OD-4/OD-A2. R4 needs R1. R5 needs R1 and R4 (the
`Epoch` is built from `Sealed`). R6 needs R2, R3. L1 can start with A2; L2 needs L1, R4–R6.
E1 needs R4, R5. D1 last.

---

## 7. Owner decisions

Decisions already in GL that this boundary depends on: **OD-2** (generic `n`: this design
assumes generic code and proofs now regardless of deployment), **OD-3** (domain rule enforced at
acceptance: rule P5), **OD-4** (`End`), **OD-6** (bookmark deleted), **OD-1** (timed entries out of
the seal). New ones:

**OD-A1. Bind every mutation to the full ballot (strengthens G2.3; wire change).**
- (a) Keep `(epoch, identity)` binding; G2.3 holds by quorum intersection only.
- (b) `Append`/`Sync`/`Trim` carry `(epoch, proposal)`; the keeper admits only the exact promised
  ballot.
Recommend **(b)**. L6 becomes local and the Lean/Rust seal predicates stop disagreeing (§0.3).
No contract change: the `Writer` holds its proposal. Cost: 16 bytes per mutation request.

**OD-A2. What may follow `End` (clarifies G8 "no epoch extends the stream").**
- (a) After `End{z}`, only `Seal` and `Move` links: no records, no second `End`. Repair of a
  retained ended stream works (G4, G14), and a new seal can still fence a stale writer.
- (b) Nothing follows `End`: an ended stream with retained records can never be repaired, so G4
  silently ends at `End`.
- (c) Only `Move` under the ballot that wrote `End`: repair is impossible once that writer is gone.
Recommend **(a)**. It is what GL G8 says about membership changes, made precise.

**OD-A3. `close_at` becomes seal then conditional `end` (changes the `close_at` contract, 1 RTDB
site: `server/src/multi/activation/recovery.rs:1275`).**
- (a) Keep "seal and close only if the election picks exactly `(head, floor)`" inside the seal
  (`CloseSelection::Exact`).
- (b) `seal(e)` returns `h`; RTDB checks `h` and the `View`'s floor; then `end(e, size = h)`,
  which commits only if the head is still `h` under the same ballot. A competing seal fences the
  `end` (definite, L7).
Recommend **(b)**. The seal has one job, the election has no mode, and the floor condition is the
consumer's check (W5). The atomicity RTDB needs ("certifies the final readable cut and rejects
every later append") is given by L4 + L10: nothing commits under `e` between the seal and `End`
except this writer's own entries, and the conditional `end` refuses if there are any.

**OD-A4. The `Seal` link keeps the proposer (GL §4 item 18).**
- (a) Delete identity and proposal from the `Seal` body.
- (b) Keep the full ballot.
Recommend **(b)**. With OD-A1, the link then names exactly which proposal won each epoch, so
L5/L6 are checkable on a verified cut by a third party at a cost of ~48 bytes per seal. This is an
audit property, not a product guarantee, so either choice is safe.

**Not owner decisions, recorded for the record:**
- `Stale` is demoted to a hint; the proofs must not use it (positive control P1).
- The admission signature is deleted; the Lean evidence is `admission_transfers_prefix`
  using only a durable vote (positive control P2).
- `current_fence` stays in the shell under L7b.
- Liveness (G13.1–2, G14) stays TLC-with-fairness; Lean proves only L13/L14.
