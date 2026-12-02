# Boundary 5: the contract as the top-level specification (proof-first draft)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d`, read-only at
`/Users/sachaichbiah/code/lk-kernel-design`. Inputs: `verification/kernel/00-guarantees.md`
(**GL**), `verification/target-journal.md` (**TJ**), `verification/formal-inventory.md`
(**FI**), and the RTDB doc `origin/main:dev/doc/rtdb-multi-writer-driven.md` (**RTDB**).
Sibling draft `drafts/1-authority-proof.md` (**D1**) owns the keeper and proposer kernel
(`Kernel/System.lean`, `Acceptor.step`, `Seal.advance`, `Epoch.advance`). This draft sits
**on top of** D1: it defines what the whole system must look like from outside, and the
refinement that connects D1's `System` to it.

The thesis: today the contract exists in **three disagreeing copies** and **zero Lean
copies**. Make one Lean model the source of truth. Derive the Rust sequential spec, the
reference journals and the conformance checker from it, and prove the writer refines it.

---

## 0. What is true today (grounded)

### 0.1 The contract has three executable copies and no formal one

| Copy | Where | Used by |
| --- | --- | --- |
| Reference state machine | `contract/src/state.rs` (`State::decide`, `State::apply`, `Live::decide_append`) | `MemoryJournal`, `FileJournal` (`contract/src/reference.rs`, `file.rs`) |
| Checker model | `contract/src/conformance/history.rs:226-455` (`Model::step`, `Model::matches`) | `conformance::run`, and the simulation at `src/stream/keeper/simulation/mod.rs:23,188` |
| Prose | TJ §6.1, §10.1; the trait docs in `contract/src/lib.rs:197-237` | humans |

Lean has **no** model of the seven verbs. `JournalRefinement.lean` refines
`Kernel.Step` (`JournalRefinement.lean:117-133`), and `Kernel.lean` is a pre-writer-driven
model of `Placement`, `Authority.{active,vacant,sealed,retired}`, replay reservations and
checkpoints (`Kernel.lean:9-140`), none of which is a contract verb. The five contract
properties of TJ §16 ("`StreamJournal` proves the five contract properties") are proved as
**protocol** facts (`StreamJournal.committed_contiguous_and_irrevocable`,
`seal_fences_and_covers_acknowledged_appends`, `late_lower_epoch_cannot_extend_after_seal`,
`append_is_conditional_and_idempotent` at `StreamJournal.lean:449-606`). Nothing states or
proves **linearizability against a sequential spec**, which is what the conformance checker
actually tests. The checker is therefore an unproved oracle.

### 0.2 Drift between the copies and the guarantees

- **F1. Lone-record byte limit.** TJ §6.1: "A batch of more than one record is at most
  `max_append_bytes` ... A lone record is bounded only by `max_record_bytes`". The writer
  does this (`src/stream/writer/mod.rs`, `append`: `records.len() > 1 && ... > MAX_APPEND_BYTES`).
  The reference (`state.rs`, `decide_append`: `if bytes > limits.max_append_bytes`) and the
  checker (`history.rs`, `Model::step`: `sum > limits.max_append_bytes`) apply it to every
  batch. Not exercised because `conformance::LIMITS` sets `max_record_bytes: 8`.
- **F2. Seal ownership is by `Identity`, not by session.** `state.rs` treats
  `Seal { epoch, identity }` with `current == epoch && owner == identity` as an idempotent
  retry, and the checker does the same (`history.rs`, `Op::Seal`). G2.4 and TJ §10.1 say a
  restarted process with the same identity is `Fenced`; the writer binds a `proposal: u128`
  (`writer/mod.rs`, `struct Io`). The reference and checker admit the forbidden behaviour,
  and no conformance check tests a restart.
- **F3. `Fenced.current` is checked exactly.** The checker builds
  `Fenced { current: <model's sealed epoch> }` and compares by equality. The writer reports
  "the fence the ensemble's promises show" (TJ §5.4). A promise from an incomplete higher
  seal is not a linearized seal, so a correct writer can fail the checker.
- **F4. Error precedence differs.** Reference order: fence, empty, `Trimmed`, gap,
  `TooLarge`, overlap, `Full` (`state.rs`). Writer order: fence, empty, `TooLarge` count,
  `TooLarge` bytes, then `append_batch` (`writer/mod.rs`). A stale-floor oversized batch gets
  `Trimmed` from one and `TooLarge` from the other.
- **F5. A reference artefact.** `state.rs` returns `Unavailable` for `trim` with
  `through == u64::MAX`. No guarantee asks for it; the checker does not model it.
- **F6. Observation verbs are outside the trait.** `confirm_writer_head`, `observed_head`
  and `published_prefix` are inherent `Writer` methods (TJ §10.3), so conformance cannot
  check G5's writer confirmation or the acknowledged mode. Only `head() -> Lsn` is checked.
- **F7. A linearization point the checker may reject (to settle in Lean, §3.5).** An observer
  `head` pins a tail from a quorum (TJ §6.2). Take this run:
  1. `x` is accepted at epoch `e-1` on `k1` only, and its append returns `Unavailable`.
  2. A seal at `e` gets promises from `{k1,k2}` and dies. The old writer's next append is
     `Fenced` (a majority promised `e`).
  3. An observer samples `{k2,k3}` and returns a linearizable head `h`.
  4. A seal at `e+1` with promises `{k1,k3}` adopts `x` and returns `h+1`.

  Under today's checker, `x` must be linearized before the fence (step 2) and after the
  observer's `h` (step 3), which is impossible. Either the protocol must exclude this run,
  or the spec must say that a **returning** seal may adopt pending appends (OD-C1). G2
  speaks only of a seal that *returns* `h`, so the adoption reading is consistent with GL.
- **F8. Delete.** The trait's `delete(stream)` has no epoch (`lib.rs:236`). The checker lets
  any caller delete (`history.rs`, `Op::Delete`). GL OD-4 replaces it with `end`.

---

## 1. Guarantees this boundary delivers, and assumptions

The contract is the **observable** projection of the kernel. It delivers the clauses of the
guarantees that a single client can observe through the verbs. It does not deliver the
clauses about keepers, domains or signatures.

| G | Clauses delivered at the contract | Clauses NOT here (owner) |
| --- | --- | --- |
| G1 | One committed sequence per stream. Records contiguous from 1. Never rewritten, rewound or reused. | Per-keeper prefix and links (D1 L1–L3). |
| G2 | G2.1 seal covers prior acks. G2.2 nothing commits after a returned seal except under `(e, session)`. G2.3 mutations only under the caller's sealed epoch and session. G2.4 same-epoch restart fenced. G2.5 `Fenced` definite. | Promise-majority mechanics (D1 L4–L7). |
| G3 | Whole. Conditional append, three outcome classes, prefix commit, identical retry returns the original `last`, `Conflict` on difference, empty batch `Conflict`. | — |
| G5 | `head(mode) -> View` semantics for both modes; `read` exactness and the `Trimmed` rule. | The read-index protocol (head boundary). |
| G6 | Floor monotone, only the sealed session moves it, never past `head + 1`, `trim` needs no space. Links and leaves survive (vacuous here: the contract has no links). | Leaf retention (history boundary). |
| G7 | `StreamId = H(genesis)`, computable with no I/O; `create` idempotent; an ID is never reused. | Collision resistance (A-crypto) is a premise. |
| G8 | `end` under a sealed epoch fixes `size`. After it no record commits, `create` returns `Ended`. Retention follows G6. | `End` link verification (history boundary). |
| G9 | Clients only observe. Enforced by the **type** (`Observer` versus `Journal`, OD-C5). | Transport identity (A-writers). |
| G13 | Only as **liveness probes** in conformance (long polls, no wedge after writer loss). Not derived from the Lean safety spec. | TLC fairness (D2 drafts). |

Not delivered here: G4 (durability is invisible to a sequential spec; it is a premise of
the refinement), G10–G12 (authentication and time), and G14.

**Assumptions.** The Lean contract spec and its laws use **none**: they are statements about
a pure sequential model. The refinement theorem (§3.5) uses A-crash, A-store and
A-writers. A-loss(f) is needed only for liveness, never for linearizability: a stream that
lost its majority produces only `Unavailable`, which every spec state permits.

---

## 2. The minimal kernel at this boundary

### 2.1 Abstract state (one stream; streams are independent)

```text
Session  = opaque (identity, proposal)     -- one per journal handle (process lifetime)
Entry    = { epoch : Epoch, bytes : Bytes }
Stream   = Absent
         | Live { log    : List Entry,      -- committed, positions 1..|log|, never shrinks
                  floor  : Nat,             -- first retained LSN, 1 ≤ floor ≤ |log| + 1
                  sealed : Option (Epoch × Session),
                  end    : Option Nat }     -- Some z ⇒ z = |log| forever
Limits   = { maxRecord, maxBatchRecords (4096), maxBatchBytes, quota }   -- per stream (OD-C6)
```

`head = |log|`. The `log` keeps records below `floor`, because a lagging keeper may still
serve them and reads must equal the committed bytes there (`history.rs`, `Model::matches`
already compares against `committed` rather than retained). Record epochs are spec state.
They are needed for the cross-epoch retry rule (`state.rs`: overlap must match
`record_epoch == epoch`), and they equal D1's derived `epochOf(history, lsn)`, so
`Leaf.writer_epoch` stays deleted (GL §4 item 17).

That is the whole state. There is no `checkpointEnd`, replay table, bookmark, placement,
generation or authority enum (all in `Kernel.lean`), no keyed opening, and no tombstone
separate from `end`.

### 2.2 The seven verbs (exact Rust signatures after cutover)

```rust
pub trait Observer: Send + Sync {
    fn read(&self, s: StreamId, from: Lsn, max: usize, wait: Duration) -> BoxFuture<'_, Result<Page>>;
    fn head(&self, s: StreamId, mode: HeadMode) -> BoxFuture<'_, Result<View>>;
}
pub trait Journal: Observer {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;
    fn seal(&self, s: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>>;
    fn append(&self, s: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>) -> BoxFuture<'_, Result<Lsn>>;
    fn trim(&self, s: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    fn end(&self, s: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>>;   // replaces delete
}
pub enum HeadMode { Linearizable, Acknowledged }
pub struct View { pub head: Lsn, pub floor: Lsn, pub sealed: Option<Epoch>, pub mine: bool,
                  pub end: Option<Lsn>, pub retained_bytes: Option<u64> /* non-normative */ }
pub struct Page { pub floor: Lsn, pub records: Vec<(Lsn, Bytes)>, pub head: Lsn }
pub enum JournalError { Fenced { current: Epoch }, Conflict { head: Lsn }, Trimmed { floor: Lsn },
                        TooLarge { max: usize }, Full { floor: Lsn }, Ended { size: Lsn },
                        NotFound, Unavailable, Corrupted }
```

`View.mine` replaces exposing the proposal (GL G5 lists `proposal`). It is
`sealed holder == caller's session` at the view's linearization point. That carries exactly
the bit `confirm_writer_head` gives today and keeps sessions opaque. `Genesis` becomes plain
bytes with `stream_id = H(bytes)`. `KeyedGenesis`, `StreamKey`, `from_opening`,
`from_namespace_opening` and `binding_bytes` (`contract/src/key.rs`, `lib.rs:87-130`) leave
with OD-7.

### 2.3 Sequential semantics: one deterministic core plus one permission relation

The proof-first shape splits the spec into three pure functions. Each one is computable,
which the checker needs, and each one is small enough to link.

1. `decide : Limits → Stream → Session → Mut → Decision`, where
   `Mut = Create | Seal e | Append e at rs | Trim e t | End e`, and
   `Decision = Commit (Stream') (Value) | Refuse (Set Error)`. It is deterministic in the
   state change. A refusal is a **set** of permitted errors (OD-C3) with `Fenced` exclusive.
   Rules, in order:
   - **Absent.** `Create` returns `Commit (Live [] 1 none none) id`, and everything else
     returns `Refuse {NotFound}`.
   - **Ended.** `Append` returns `Refuse {Ended z}`. `Create` returns `Refuse {Ended z}`.
     `Seal` and `Trim` behave as below. `End` by the holder returns `Commit s z`
     (idempotent).
   - **Seal e by p.** If `sealed = (e', p')` and (`e < e'` or (`e = e'` and `p ≠ p'`)),
     refuse `{Fenced}`. Otherwise commit `sealed := (e, p)` and return `head`. Same
     `(e, p)` is the idempotent retry.
   - **Fence first.** `Append`, `Trim` and `End` with `sealed ≠ (e, p)` return
     `Refuse {Fenced}`, whatever else is wrong (OD-C3).
   - **Append e at rs.** The candidate refusals are collected as a set:
     - `rs = []` gives `Conflict`;
     - `at < floor` gives `Trimmed`;
     - `at > head + 1` gives `Conflict`;
     - a limit breach gives `TooLarge`, where the byte limit applies only when `|rs| > 1`
       (TJ §6.1, F1);
     - an overlap `log[at..head]` that differs from `(e, rs[..])` gives `Conflict`;
     - the added bytes over `quota − bytes(log[floor..])` give `Full`.

     If the set is non-empty, refuse with it. Otherwise commit
     `log := log ++ map (e, ·) (rs.drop overlap)` and return `at + |rs| − 1`.
   - **Trim e t.** `t > head` gives `Refuse {Conflict}`. Otherwise commit
     `floor := max floor (t + 1)`.
   - **End e.** If `end = none`, commit `end := head` and return `head`.
2. `permits : Stream → Session → Obs → Response → Prop` (decidable) for the observations:
   - `Head Linearizable` permits `Ok v` iff `v.head = head`, `v.floor = floor`,
     `v.sealed = sealed.map fst`, `v.mine = (sealed.map snd = some caller)` and
     `v.end = end`.
   - `Head Acknowledged` permits `Ok v` iff `v.head ≤ head`, `v.floor ≤ floor`,
     `v.floor ≤ v.head + 1`, `v.sealed ≤ sealed`, and `v.mine → v.sealed = sealed`. The
     lower bound is a history-level side condition (§3.4 H3).
   - `Read from max` permits `Ok page` iff:
     - `page.head ≤ head`;
     - `1 ≤ page.floor ≤ min floor (page.head + 1)`;
     - `page.floor ≤ from`;
     - `page.records = [(i, log[i].bytes) | from ≤ i ≤ min(page.head, from + max − 1)]`.

     It permits `Err (Trimmed f)` iff `from < f ≤ floor`.

   Every observation also permits `Unavailable` and `Corrupted`.
3. `effects : Stream → Session → Mut → List Stream`: the states an `Unavailable` or
   `Corrupted` mutation may leave. For `Append` these are the per-record prefixes
   `0..|rs|` that `decide` would admit one record at a time. For the other verbs they are
   `[s, s']`.

`Fenced { current }` becomes a **hint** (OD-C3): the spec permits any `current` with
`fencing epoch ≤ current ≤ max epoch of any seal invoked before the response`. `Conflict.head`,
`Full.floor` and `Ended.size` are exact (the sealed holder knows them).

### 2.4 Deleted, merged, moved out (at this boundary)

| Item | Verdict | Why |
| --- | --- | --- |
| `contract/src/state.rs` (`State`, `Live`, `Mutation`, `Decision`) | **Delete**, replaced by `contract/src/spec.rs` | Second copy of the spec (F1, F2, F5). |
| `Model::step` / `Model::matches` in `conformance/history.rs` | **Delete**, the checker calls `spec.rs` | Third copy. |
| `Kernel.lean` | **Retire** (GL §4 item 25) | Models no verb of the contract. |
| `JournalRefinement.lean` lines 104–236 (`Journal`, `Step`, `CompleteCut`, `trace_refines_and_preserves_cut`) | **Retire.** The quorum lemmas move to D1's `Kernel/Quorum.lean`. | Refines `Kernel.Step`, not the contract. `CompleteCut` is G4's admission, owned by D1 L9. |
| `delete(stream)`, `JournalError::Deleted`, tombstones, `Mutation::Delete` | **Fold** into `end` and `Ended { size }` (OD-4) | G8. |
| `head(stream) -> Lsn`, `Writer::{confirm_writer_head, observed_head, published_prefix}` | **Fold** into `head(mode) -> View` (OD-5) | F6. |
| `trim_with_bookmark`, `ObservedHead.{bookmark, replay}` | **Delete** (OD-6) | Not a contract concern. |
| `KeyedGenesis`, `StreamKey`, `contract/src/key.rs` | **Move out** (OD-7) | Second ID rule. |
| `SealPolicy` (`writer/mod.rs:66`) | **Delete** (GL §4 item 12) | No policy ships; contradicts "the consumer owns takeover". |
| The `through == u64::MAX` branch (`state.rs`) | **Delete** | F5. |
| `Identity` as the seal owner | **Replace** with `Session` (handle = session) | F2, G2.4. |
| Long-poll checks in conformance (`POLL_*`, `long_polls`) | **Keep**, relabelled as G13 liveness probes | They test time, which no safety spec states. |

---

## 3. Core laws and the Lean model

### 3.1 Lean structure (new namespace `Logkeeper.Contract`)

```text
verification/lean/Logkeeper/Contract/
  Types.lean        Session, Epoch, Lsn (Nat), Entry, Op, Mut, Obs, Error, View, Page, Response, Limits
  Spec.lean         Stream, decide, permits, effects (computable; `Decidable` instances)
  Laws.lean         CL1–CL14 over `decide`/`permits` (pure, no axioms beyond the standard three)
  History.lean      Call, History, Linearizable (per-record split, completion of Unavailable, adoption, H1–H4)
  Guarantees.lean   G-corollaries: each contract clause of §1 proved FROM `Linearizable`
  Check.lean        executable Wing–Gong search with memoization; `check_iff_linearizable`
  Refinement.lean   abs/LP construction from D1 `Kernel.System`; `system_refines_contract`
  Main.lean         `lake exe contract-check`: JSON-lines history → verdict (CI oracle)
```

`Guarantees.lean` is the point of the design. The G-list becomes **theorems about the spec**.
If a spec edit breaks a guarantee, `lake build` fails. The prose in TJ §10.1 is then
generated from, or checked against, these statement names.

### 3.2 Sequential laws (`Laws.lean`): ready to become theorems

Notation: `s ⟶[p, m] (s', v)` means `decide L s p m = Commit s' v`.

- **CL1 `log_grows`** (G1). `s ⟶[p,m] (s',_) → s.log <+: s'.log`. Also, for every `s'` in
  `effects s p m`, `s.log <+: s'.log`.
- **CL2 `positions_exact`** (G1). For a reachable `s`, record `i` is at LSN `i+1`, so
  positions are contiguous from 1. "One record per LSN" holds by construction, and the
  theorem states it for the per-record split used by `History`.
- **CL3 `refusal_is_definite`** (G3, G2.5). `decide L s p m = Refuse E → E ≠ ∅` and the
  state is unchanged. With CL1 this gives that a refused append's records are never
  committed *by this call*.
- **CL4 `append_conditional`** (G3). If an append commits new records, then
  `sealed = (e,p)`, `floor ≤ at ≤ head+1`, and the new records sit at `head+1 ..= at+|rs|−1`.
- **CL5 `retry_returns_original`** (G3, R-G4). Suppose `s ⟶[p, Append e at rs] (s₁, last)`
  and `s₁ ⟶* s₂` by any steps keeping `sealed = (e,p)` and `floor ≤ at`. Then
  `s₂ ⟶[p, Append e at rs] (s₂, last)`.
- **CL6 `different_bytes_conflict`** (G3). For an overlap that differs at some position,
  `Conflict ∈ E`, and no new record is committed.
- **CL7 `fence_is_first_and_exclusive`** (G2.3). If `sealed ≠ (e,p)`, then for
  `m ∈ {Append, Trim, End}` the result is `Refuse {Fenced}`.
- **CL8 `seal_order`** (G2.2, G2.4). `sealed` is lexicographically monotone in the epoch.
  At an equal epoch the session never changes: `Seal e` by `p ≠ p'` at `(e,p')` is refused.
- **CL9 `seal_returns_head`** (G2.1). `s ⟶[p, Seal e] (s', h) → h = |s.log| ∧ s'.log = s.log`.
- **CL10 `floor_rules`** (G6). The floor is monotone. Only `Trim` under `(e,p) = sealed`
  changes it, and `floor ≤ head + 1` always. `Trim` never returns `Full`.
- **CL11 `create_idempotent`** (G7). `Create` on `Live` returns the same `id` and the same
  state. `Create` on an ended stream returns `Ended`. `id = H(genesis)` is a parameter of
  the spec, so no I/O enters it.
- **CL12 `end_terminal`** (G8). Once `end = some z`, every later state has
  `end = some z ∧ |log| = z`, and every `Append` returns `Ended`.
- **CL13 `views_sound`** (G5). A `Linearizable` view is exactly the projection of `s`. An
  `Acknowledged` view is bounded by it. `mine = true` implies the caller holds
  `sealed` (in the linearizable mode, at the linearization point).
- **CL14 `read_exact`** (G5, R-G3). A permitted page equals the slice of `log` it names,
  whatever its lag. `Trimmed f` implies `from < f ≤ floor`.

### 3.3 History-level definitions (`History.lean`)

- A `Call` has a session, an operation, an invocation, a response time and a response.
  `Ok` appends of more than one record, and `Unavailable` or `Corrupted` appends, are
  **split per record**: record `k` depends on record `k−1` and shares the call's interval
  (the same split as `history.rs`, `per_record`).
- A **linearization** is a total order of a subset of the split calls. It must satisfy
  these rules:
  1. **Real time.** A call with a definite response (`Ok` or a refusal) that responded
     before another call's invocation precedes it. `Unavailable` and `Corrupted` calls
     have no response bound, because they may take effect after their reply.
  2. **Inclusion.** Every definite call is included. An `Unavailable` mutation is included
     with any element of `effects`, or omitted.
  3. **Permission.** Each included step is `decide` or `permits`-consistent with the
     response.
- **H1 Adoption** (OD-C1). An omitted-or-pending `Unavailable` append record of epoch
  `e' < e` may be placed **immediately before** a seal step `Seal e` that returned `Ok`,
  even if an intervening `Seal` (also `Unavailable` or fenced-only) raised `sealed` above
  `e'`. That is the formal content of "a successor's seal may adopt the accepted tail"
  (TJ §5.4).
- **H2 Fenced hint.** `Fenced { current }` is permitted when
  `fencing ≤ current ≤ max{ e | Seal e invoked before the response }`.
- **H3 Acknowledged lower bound.** An `Acknowledged` view or a page has
  `head ≥ max{ last | Ok(last) append responded before the call's invocation }`. For a
  page this applies only to its own reported head and is stated so that a lagging page
  (A2) is still legal.
- **H4 Independence.** Linearizability is per stream. Streams compose by Herlihy–Wing
  locality, a Lean theorem over the disjoint-union history.

`Linearizable L h := ∃ order satisfying 1–3 and H1–H4`.

### 3.4 Guarantees as corollaries (`Guarantees.lean`)

Each theorem has the shape `Linearizable L h → <clause>`:

- **GC1 `acked_records_are_read_back`** (G1, R-G3). A page or linearizable view issued
  after `Ok(last)` reports the exact submitted bytes at every position up to `last`, unless
  they are below its floor.
- **GC2 `seal_covers_prior_acks`** (G2.1). `Seal` returning `Ok h`, invoked after
  `Ok(last)` responded, gives `last ≤ h`.
- **GC3 `nothing_after_returned_seal`** (G2.2). After `Seal e` by `p` returns, any `Ok` of
  an `Append`, `Trim` or `End` by `(e', p') ≠ (e, p)` that responds later linearizes
  before the seal. Adoption is allowed only before a returning seal, by H1.
- **GC4 `fenced_never_commits`** (G2.5). If an append gets `Fenced`, no linearization
  includes its records at the positions it named.
- **GC5 `unavailable_is_a_prefix`** (G3). The committed part of an `Unavailable` batch is a
  prefix of it.
- **GC6 `linearizable_views_monotone`** (G5). Linearizable views ordered in real time have
  non-decreasing `(head, floor, sealed)`.
- **GC7 `trimmed_only_below_observed_floor`** (G5, G6).
- **GC8 `ended_is_forever`** (G8, G7).

Proving these against `Linearizable` is cheap: each is a few lines over CL-laws plus the
order. They pin down the spec: any future change to `decide` or `permits` that weakens a G
clause fails a named theorem.

### 3.5 The refinement (`Refinement.lean`)

**Statement.** `system_refines_contract`: for every finite execution of D1's
`Kernel.System`, composed with the shell mapping `Outcome → Response` (D1 L7b), the induced
contract history is `Linearizable`.

**Witness construction.** The order is built backwards from the execution's final
committed sequence `C_end` (D1 L2). This handles F7 without prophecy variables, because
linearizability of a finite history is a property of the whole history.

| Call | Linearization point |
| --- | --- |
| Append record at position `i` | The step where `C` first reaches length `i`, ordered by position. An unavailable record not in `C_end` is omitted. |
| `Seal e` returning `Ok h` | The step where machine `S` installs its adopted history at ballot `b` on a majority (`Chosen b h`). Adopted records of earlier epochs are placed immediately before it (H1). |
| `Seal e` returning `Unavailable` | The step where its promise majority completes, as a fence-only step. Omitted if no promise majority ever formed. |
| `Trim` / `End` | The step their entry or floor becomes chosen. |
| `Head Linearizable` | D1's read-index confirmation step (`StreamHead.head_linearizable` restated over `System`). |
| `Head Acknowledged`, `Read` | Any step in the interval. Only bounds are required, from D1 L2 and `StreamJournal.read_returns_exact_committed_records` restated. |
| Refusals | The step at which the deciding majority's replies were all received. |

**Obligations.** Each one names the D1 law it uses:

- **R1.** Records: D1 L1, L2 and L8 (`ok_is_exact`).
- **R2.** Fence and seal: D1 L4 and L5. For F7 the proof needs H1 and D1 L4. If instead the
  owner rejects OD-C1, the obligation becomes **R2′**: the observer protocol never returns
  `h` while a record accepted at `h+1` can still be adopted. That means changing the read
  index to sample a promise-majority-intersecting quorum. R2′ is stronger and costs latency.
- **R3.** `Fenced` is definite, and the shell never strengthens an outcome: D1 L7 and L7b.
- **R4.** The `Acknowledged` lower bound H3: the observer's fresh quorum intersects every
  acknowledging majority (`JournalRefinement.majorities_overlap`, restated in
  `Kernel/Quorum`).
- **R5.** `end` and `create`: D1 L10, and G7 by construction (`id = H(genesis)`).
- **R6.** `Full` and `TooLarge` (OD-C6): the writer decides them from its sealed view. A
  keeper-side `Full` is a lane condition that maps to waiting or `Unavailable`, never to a
  contract `Full`, unless the writer's committed view satisfies the guard.

**Keep / restate / retire (Lean, contract-relevant files).**

| File | Verdict |
| --- | --- |
| `Kernel.lean` | **Retire.** Nothing in it is a contract verb. |
| `JournalRefinement.lean` | **Retire** lines 104–236. Quorum lemmas move to D1 `Kernel/Quorum.lean`. `exact_image_preserves_projection` is not needed by this boundary. |
| `StreamJournal.lean` `appendAt`, `append_is_conditional_and_idempotent` | **Restate** as CL4, CL5 and CL6 over `Contract.Spec.decide`. The Verus link `stream_keeper` retry link becomes a lemma: the keeper's per-record rule refines `decide`'s overlap clause. |
| `StreamJournal.lean` `committed_contiguous_and_irrevocable`, `seal_fences_and_covers_acknowledged_appends`, `late_lower_epoch_cannot_extend_after_seal`, `read_returns_exact_committed_records` | **Keep** as lemmas feeding R1, R2 and R4, after D1 restates them over `System`. Their contract form is GC1–GC3. |
| `StreamHead.lean` `head_linearizable`, `published_cut` | **Keep** as the LP lemmas for the two head modes. |
| `StreamWriter.lean` `delete_quorum_blocks_live_quorum`; `StreamRpc.lean` delete theorems | **Retire** (OD-4). |
| `StreamTrace.lean` | **Keep** for keeper traces (D1). Contract histories use `Contract/Main.lean`. |

---

## 4. Rust shape, Verus, and the Verus-to-Lean link

### 4.1 The verified kernel of this boundary is `contract/src/spec.rs`

```rust
// contract/src/spec.rs: pure, no I/O, no async, no HashMap iteration in specs
pub struct Stream { /* Absent | Live { log: Vec<(Epoch, Bytes)>, floor, sealed: Option<(Epoch, Session)>, end: Option<Lsn>, bytes } */ }
pub enum Mut { Create, Seal(Epoch), Append(Epoch, Lsn, Vec<Bytes>), Trim(Epoch, Lsn), End(Epoch) }
pub enum Decision { Commit(Value), Refuse(ErrorSet) }      // Commit applies in place
pub fn decide(limits: &Limits, s: &Stream, caller: &Session, m: &Mut) -> Decision;
pub fn apply(s: &mut Stream, caller: &Session, m: Mut);    // only after Commit
pub fn permits(s: &Stream, caller: &Session, o: &Obs, r: &Response) -> bool;
pub fn effects(limits: &Limits, s: &Stream, caller: &Session, m: &Mut) -> Vec<Stream>;
pub fn project(error_set: &ErrorSet) -> JournalError;      // reference picks the canonical member
```

Users:
- **The reference journals.** `reference.rs` `Engine::mutate` becomes
  `lock → spec::decide → persist (FileJournal) → spec::apply → wake`. That is the entire
  shell: about 40 lines that are not spec. Persist-before-apply is the only shell
  obligation, and it is tested by `FileJournal` crash tests, not proved.
- **The checker.** `conformance/history.rs` keeps `linearizable()`, the per-record split
  and the memoized search. Its model step becomes `spec::decide`/`permits`/`effects`.
- **The writer** does not call `spec.rs` on its hot path. It refines it (§3.5). The shell
  mapping `Outcome → JournalError` lives in D1's `proposer::mutation` and is verified there
  (D1 L7b).

### 4.2 Verus area `contract_spec` (new; `verification/verus/contract_spec/`)

`proof.rs` includes `contract/src/spec.rs` as `production`. `laws.rs` defines
`spec fn spec_decide`, `spec_permits` and `spec_effects` over `Seq<(u64, Seq<u8>)>` views,
then proves:

- `decide` and `apply` agree with `spec_decide` (the functional correctness postcondition);
- `permits` equals `spec_permits`, and `effects` equals `spec_effects`, as sets;
- **CL1, CL3, CL4, CL7, CL8, CL10, CL12** as Verus lemmas on the spec fns. These are cheap
  and give a second, independent check. The Lean versions remain the source of truth.

Planned controls, each mutating `contract/src/spec.rs` and named to the law it breaks:

| Control | Law broken |
| --- | --- |
| `fence-checked-after-trimmed` | CL7 |
| `restart-same-identity-reseals` | CL8 (F2) |
| `lone-record-byte-limit` | the F1 rule |
| `floor-may-decrease` | CL10 |
| `trim-past-head` | CL10 |
| `append-after-end` | CL12 |
| `retry-ignores-epoch` | CL6 |
| `refusal-mutates` | CL3 |
| `effects-allows-non-prefix` | CL1 |
| `seal-returns-tail-not-head` | CL9 |

### 4.3 Link equivalences (`verification/link/specs.json`, `Equivalences.lean`)

| Link theorem | Verus spec | Lean definition |
| --- | --- | --- |
| `link_contract_decide` | `spec_decide` | `Contract.Spec.decide` |
| `link_contract_permits` | `spec_permits` | `Contract.Spec.permits` |
| `link_contract_effects` | `spec_effects` | `Contract.Spec.effects` |
| `link_contract_error_order` | `project` | `Contract.Spec.canonical` (reference choice inside the permitted set) |

**Translator work** (shared with D1 §4.3). The README says the generator extracts "the
single result postcondition" of scalar functions (`verification/link/README.md`). The
contract needs `enum` and `struct` emission (`Mut`, `Decision`, `Stream`) and `Seq` of
pairs. `Seq` is already mapped to `List`, and `Map` to option functions. Bytes map to
`List UInt8`, which the README already supports. Add translator controls: one flipped
comparison in `spec_decide` and one dropped `effects` prefix, each failing its named link.

**The end-to-end chain** for "the reference journal and the checker implement the Lean
contract":
1. Verus proves that Rust `decide`, `permits` and `effects` meet their `spec_` fns.
2. The link proves those `spec_` fns equal the Lean `Spec` definitions.
3. Lean proves CL and GC over `Spec`, and `check_iff_linearizable` for the Lean checker.
4. The Rust search in `history.rs` is **not** Verus-verified (backtracking over a `HashSet`).
   It is held to the Lean checker by differential replay (§5.1).

The trusted base is the Rust search loop and the translator.

---

## 5. Evidence besides proofs

### 5.1 Trace replay: one oracle for every history

- **Export.** `history::Call` gains `serde` (the crate already has a `serde` feature,
  `lib.rs:29`). The simulation (`src/stream/keeper/simulation/mod.rs:188`) and
  `conformance::run` append every checked per-stream history as one JSON line to
  `$LOGKEEPER_CONTRACT_HISTORIES`.
- **Replay.** `verification/lean/run_contract_histories.py` (new, modelled on
  `run_stream_traces.py`) feeds each line to `lake exe contract-check` and requires its
  verdict to equal the Rust verdict recorded with the line. A disagreement in either
  direction fails CI and prints the minimal history.
- **Corpus.** `verification/contract/golden/{good,bad}/*.jsonl` (new) hold hand-written
  histories with expected verdicts. Each `bad` file names the GC theorem it violates. The
  required entries are:
  - the F7 run (good under OD-C1, bad under R2′);
  - an F3 run with `Fenced{current = e+2}` from an incomplete seal (good under OD-C3);
  - a restart at the same epoch (bad if the restart's seal succeeds);
  - a lone 5 MiB record (good);
  - a stale-floor oversized batch answered with `Trimmed` or `TooLarge` (both good).
- **Seeds.** The CI range (`LOGKEEPER_SIM_SEEDS=10000`, simulation README) is replayed
  through the Lean oracle on the build host, not on this disk.

### 5.2 Negative controls

1. **Implementation controls.** The 31 `Broken` faults in
   `contract/src/conformance/tests.rs` are kept. Each one is remapped to the GC or CL law
   it violates, in a table in `contract/README.md`. They are rewritten for the new verbs as
   follows:
   - `ForgetTombstone` becomes `ForgetEnd`;
   - `ReuseStream` stays;
   - new faults: `RestartReseal` (G2.4), `FencedAfterCommit` (G2.5: report `Fenced` for a
     committed append), `SealBelowAck` (G2.1), `AcknowledgedBelowAck` (H3),
     `LinearizableStale` (GC6), `MineWithoutHold` (CL13), `AppendAfterEnd` (CL12),
     `CreateAfterEnd` (GC8), `TrimByOtherSession` (CL10), `NonPrefixUnavailable` (GC5:
     commit record 2 without record 1).

   Each must fail at its named check, as `rejects()` does today.
2. **Checker controls** (new, in `conformance/history.rs` tests). These mutate the
   **checker**, not the journal:
   - dropping the real-time predecessor mask must make a known-bad corpus history pass;
   - removing the `Unavailable` effect branch must make a known-good corpus history fail;
   - removing H1 must reject the F7 history.

   Each control must change the verdict on its named corpus file.
3. **Spec controls** (Lean side, `verification/link/controls.json` style). A mutation of
   `Contract.Spec.decide` must break the named theorem. For example, letting `Trim` lower
   the floor breaks CL10 and GC7, and letting `Seal` at an equal epoch switch sessions
   breaks CL8 and GC3. This proves that the G-corollaries are not vacuous.
4. **Refinement controls** (after step 7). Weaken D1's `Epoch.classify` to report `Fenced`
   when one keeper refuses. `system_refines_contract` must fail at R3. The same mutation in
   Rust must fail the `FencedAfterCommit` corpus replay.

---

## 6. Implementation steps (ordered; file ownership; acceptance gate)

Each step owns its files exclusively. No step builds on this disk: gates run on the
qualification host (memory `M1 qualification host`) or in CI.

| # | Step | Files owned | Gate |
| --- | --- | --- | --- |
| 0 | Owner decisions OD-C1–OD-C8 (and GL OD-4, OD-5, OD-6, OD-7, OD-9). | this draft | Recorded in `verification/kernel/`. |
| 1 | Lean contract spec and sequential laws. | `verification/lean/Logkeeper/Contract/{Types,Spec,Laws}.lean`, `Logkeeper.lean` imports | `lake build` with `warningAsError`. `#print axioms` shows only `propext`, `Classical.choice` and `Quot.sound`. Every spec control in §5.2.3 fails at its theorem. |
| 2 | Lean histories, guarantees and the checker. | `Contract/{History,Guarantees,Check,Main}.lean`, `lakefile.toml` exe target | `check_iff_linearizable` and GC1–GC8 proved. `lake exe contract-check` returns the expected verdict on every corpus file. |
| 3 | Golden corpus and replay runner. | `verification/contract/golden/**`, `verification/lean/run_contract_histories.py` | The runner passes. Each `bad` file fails with its named GC. |
| 4 | Rust contract cutover: `Observer`/`Journal`, `head(mode) -> View`, `end`, `Ended`, `Session`, plain `Genesis`; add `spec.rs`; delete `state.rs` and `key.rs`; `reference.rs` and `file.rs` call `spec`; WAL record for `End`. | `contract/src/{lib,spec,reference,file}.rs`, delete `contract/src/{state,key}.rs`, `contract/README.md` | `cargo test -p journal-contract --all-features` on the build host. The reference journals pass the new conformance suite. |
| 5 | Conformance suite rebuilt on `spec.rs`. JSON export, new checks (restart, modes, `end`), implementation and checker controls. | `contract/src/conformance/{mod,history,tests}.rs` | Every control fails at its named check. Rust and Lean verdicts agree on the corpus and on 24 seeded histories × 2 references. |
| 6 | Verus area `contract_spec` and its link. | `verification/verus/contract_spec/**`, `verification/link/{specs.json,Equivalences.lean,controls.json,translate.py,inventory.md}` (`translate.py` edits shared with D1 step 4, which lands first) | `verus/run.py contract_spec` passes with all 10 controls. `link/run.py` passes with the new links and their controls. |
| 7 | Writer cutover to the new trait (after D1 lands `Seal`/`Epoch` machines). | `src/stream/writer/{mod,head,read}.rs` trait impl and `end`; removing the `pub` observation methods; `src/stream/testing/fault_journal.rs` | Conformance passes against `Cluster::in_memory` and `Cluster::start`. The simulation passes at 10,000 seeds with every history replayed by the Lean oracle. |
| 8 | Lean refinement proof. | `Contract/Refinement.lean` (imports D1 `Kernel/System`, `Committed`) | `system_refines_contract` holds with no `sorry`. The refinement control of §5.2.4 fails at R3. |
| 9 | Retire and re-document. | `Kernel.lean`, `JournalRefinement.lean` (lines 104–236), delete theorems in `StreamWriter`/`StreamRpc`, `verification/formal-inventory.md` contract rows, TJ §10.1 table | FI maps each G1–G9 contract clause to a `Contract.*` theorem. `lake build` is green after the deletions. |
| 10 | RTDB adapter (RTDB repo, not this one): `head(mode)`, `end`, no bookmark, `Ended`. | RTDB `crates/journal-logkeeper` | RTDB's own gates. Listed only to sequence step 7's API removal. |

Steps 1–3 depend on no code and can start at once. Steps 4–6 depend on step 1. Step 7
depends on D1. Step 8 depends on D1's `System` and on step 2.

---

## 7. Owner decisions

**OD-C1. Seal adoption in the contract spec (clarifies G2, settles F7).**

Options:
- (a) Strict spec: an `Unavailable` append may take effect only while its epoch is sealed.
  This needs R2′, a read index that cannot return `h` while an adoptable `h+1` exists, at
  a latency cost.
- (b) H1: a seal that **returns** may adopt pending appends of earlier epochs immediately
  before its linearization point.

**Recommend (b).** It is what TJ §5.4 already says ("anything a successor may adopt
reports `Unavailable`"). G2 constrains only seals that return. RTDB already treats
`Unavailable` as "any prefix may have committed" (RTDB §4.2), so RTDB is unaffected.

**OD-C2. Sessions, not identities, own seals (G2.4).**

Options:
- (a) Keep identity ownership in the reference and checker.
- (b) A journal handle is a session `(identity, proposal)`. The reference gives each
  `handle()` a fresh proposal, and a restarted handle at the same epoch is `Fenced`.

**Recommend (b).** The writer already does this. It closes F2 and makes conformance test
G2.4.

**OD-C3. Refusal precision.**

Options:
- (a) A fixed total precedence of errors and an exact `Fenced.current`.
- (b) `Fenced` is first and exclusive, the other definite refusals form a permitted set,
  and `Fenced.current` is a hint bounded by H2.

**Recommend (b).** Exactness beyond this cannot be implemented by a quorum writer (F3, F4).
RTDB uses `current` only to pick `max(...) + 1` (RTDB §4.2 takeover step 3), which a lower
bound serves.

**OD-C4. Adopt GL OD-4 and OD-5 in the contract.** `delete` becomes `end(s, e) -> Lsn`,
`Deleted` becomes `Ended { size }`, and `head(s) -> Lsn` becomes `head(s, mode) -> View`
with `mine` instead of a raw proposal. **Recommend yes.** The hard cutover permits it.

**OD-C5. Access by type.**

Options:
- (a) Add `JournalError::Unauthorized`.
- (b) Split the trait into `Observer` and `Journal: Observer`. Client credentials yield
  only an `Observer`.

**Recommend (b).** It adds no error, and the G9 property holds by typing. The transport
still enforces it (A-writers).

**OD-C6. `Full` is decided by the writer against a per-stream quota** (depends on GL
OD-9(b)).

Options:
- (a) Keep per-keeper quotas and let keeper `Full` surface. The spec must then make `Full`
  nondeterministic.
- (b) The quota lives in the genesis, and the writer returns `Full` only when its committed
  view breaks the guard. A keeper `Full` is a lane condition.

**Recommend (b).** `decide` stays deterministic in the state change and R6 is provable.

**OD-C7. Lone-record byte limit (F1).**

Options:
- (a) Every batch is at most `max_append_bytes`.
- (b) TJ §6.1: a lone record is bounded only by `max_record_bytes`.

**Recommend (b).** It is the shipped writer behaviour and the documented contract. Fix the
reference and the checker.

**OD-C8. `Corrupted`.**

Options:
- (a) A distinct definite error.
- (b) Same effects as `Unavailable` (the outcome of a mutation is unknown, and an
  observation returned nothing). It stays a distinct value only for fault classification
  (RTDB maps it to a fault, RTDB §2.1).

**Recommend (b).** It adds no spec state. The writer returns `Corrupted` from verification
paths (`writer/opening.rs:25,39,94`) whose mutation outcome is unknown.

**Not owner decisions, but proof obligations this draft adds:**
- `check_iff_linearizable` for the Lean checker.
- Rust/Lean checker agreement on every CI history.
- R1–R6, with D1 L7b as a hard dependency.
