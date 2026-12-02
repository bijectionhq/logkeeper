# Boundary 5: the contract as the top-level specification (minimalist draft)

2026-12-02. Snapshot `origin/main` `521ad12d`. Guarantee IDs are those of
`verification/kernel/00-guarantees.md` (**GL**). `TJ §n` is `verification/target-journal.md`,
**FI** is `verification/formal-inventory.md`, **RTDB §n** is
`origin/main:dev/doc/rtdb-multi-writer-driven.md` in the RTDB repository.

## 0. Summary

`journal-contract` is the only interface RTDB Multi programs against (RTDB §2.1). It is also
the only boundary where "what the journal promises" can be stated without keepers, quorums or
keys. So the contract should be the top of the proof stack: every other boundary proves its
part of a `KernelLaws` bundle, and this boundary proves that those laws imply the contract.

Today there is **no formal object for the contract**. The sequential semantics exist three
times, by hand, and none of them is linked to Lean:

1. `contract/src/state.rs` (`State::decide`, `Live::decide_append`): the reference journals.
2. `contract/src/conformance/history.rs:224-460` (`Model::step`, `Model::matches`): the
   linearizability checker. It is the de facto spec, used by the conformance suite and by the
   seeded simulator (`src/stream/keeper/simulation/mod.rs:23,188`).
3. `verification/lean/Logkeeper/Kernel.lean` and `JournalRefinement.lean:104-236`: a
   pre-writer-driven model (`Placement`, `generation`, `ReplayStatus`, `freeze`/`activate`)
   that matches neither the shipped contract nor the writer.

TJ §16 says "`StreamJournal` proves the five contract properties". It proves keeper-protocol
properties (J1–J5) over `Execution`, not the contract's call/response semantics. No theorem
says that the Rust checker accepts exactly the histories the contract allows.

The minimal design:
- **One** sequential spec, written in Lean (`Logkeeper/Contract/Spec.lean`).
- **One** Rust copy of it, `contract/src/spec.rs`. Its decision functions are Verus-verified
  and linked to the Lean definitions through `verification/link`. The reference journals and
  the conformance checker both call it, so `state.rs` and `Model` are deleted.
- **One** linearizability definition in Lean, with an executable checker proved sound and
  complete. The Rust checker is cross-checked against it on every recorded history.
- **One** refinement theorem: `KernelLaws ⇒ Linearizable`, stated over writer-observable
  call/response events, independent of keeper internals.

The verbs stay seven, but two change shape (`head(mode) -> View`, `end` replaces `delete`),
one error is renamed (`Deleted` → `Ended`), the keyed-genesis code leaves the crate, and the
caller fence becomes the handle (proposal) rather than the identity.

### Drift found in this boundary

- **D-C1. The reference journals violate G2.4.** `state.rs:107-113` and
  `history.rs:376-393` key the seal on `Identity`. A restarted process with the same identity
  and a new handle re-seals the same epoch successfully. TJ §10.1 says "A new proposer at the
  same epoch is fenced, including a restarted writer with the same identity", and the Writer
  does fence it (`Io::proposal`, `src/stream/writer/mod.rs:104`). Conformance only checks
  `SAME_SEAL` on the same handle (`conformance/mod.rs:300`), so the divergence is invisible.
- **D-C2. Lone-record limit.** TJ §6.1: "A batch of more than one record is at most
  `max_append_bytes` … A lone record is bounded only by `max_record_bytes`". The Writer does
  this (`writer/mod.rs:853-854`). The reference and the checker apply `max_append_bytes` to
  every batch (`state.rs:208-213`, `history.rs:410`). With `Limits::default()` (32 MiB
  record, 4 MiB batch) a lone 5 MiB record is `Ok` on Logkeeper and `TooLarge` on
  `MemoryJournal`, which RTDB uses in its unit tests (`rust/crates/db/src/multi/tests.rs:9`).
- **D-C3. Refusal precedence differs.** The reference checks `Fenced`, empty, `Trimmed`, gap,
  `TooLarge`, overlap, `Full` in that order (`state.rs:180-222`). The Writer checks `Fenced`,
  empty, `TooLarge` locally, then the keeper decides gap/`Trimmed`/overlap
  (`writer/mod.rs:843-858`, `proposer/mod.rs:223-242`). A batch that is both `TooLarge` and
  below the floor gets different refusals. The checker's deterministic `step` would reject the
  Writer; conformance never combines two refusals, so it does not notice.
- **D-C4. The keyed-genesis rule lives in the contract crate.** `contract/src/key.rs` and
  `Genesis::{from_opening, from_namespace_opening, keyed, binding_bytes}` (`lib.rs:90-128`)
  give a second `StreamId` derivation and make `Genesis` equality ignore part of its bytes.
  This contradicts G7 ("`StreamId = H(genesis)`. One ID names at most one history") inside the
  very crate that states it.
- **D-C5. The simulator never appends batches.** `simulation/mod.rs:126-129`:
  "the simulation appends one record per call". The G3 prefix rule is checked only against
  the reference journals and in `history.rs` unit tests, never against the Writer under faults.
- **D-C6. The trim `u64::MAX` branch.** `state.rs:118-120` returns `Unavailable` for
  `through == u64::MAX`. This is an overflow guard leaking into the semantics. Under the spec
  bound `through ≤ head < 2^64 - 1` it is unreachable.

---

## 1. Guarantees delivered, and assumptions

This boundary delivers the **client-visible** form of the following guarantees. "Client
visible" means stated over call/response histories of `Journal` handles, with no keeper,
quorum, key or clock in the statement.

| G | What the contract states | How |
| --- | --- | --- |
| G1 | One committed log per stream; every page and view is a slice of it; positions never change | Linearizability against a spec whose state is one append-only log |
| G2 | Seal returns a head covering prior acks; only the current `(epoch, proposal)` mutates; a new handle at the same epoch is fenced; `Fenced` is definite | Spec `seal` and the mutation guard; definite refusals have no step |
| G3 | Conditional append; `Ok` / definite refusal / `Unavailable` with prefix commit; identical retry; `Conflict` on divergence | Per-record steps inside an append call; the batch reply predicate |
| G5 | `head(Linearizable)` is linearizable and confirms the caller's seal; `head(Acknowledged)` covers acks and is a committed past view; `read` returns committed slices; `Trimmed` only below an observed floor | Strong ops are linearized; weak ops are "monotone-shadow" observations with an ack lower bound |
| G6 | Floor monotone, only by the sealed handle, at most `head + 1`; `trim` never returns `Full` | Spec `trim` |
| G7 | `StreamId = H(genesis)`, computed before I/O; `create` idempotent | Pure `Genesis::stream_id`; spec `create` |
| G8 | One `end` under a sealed epoch fixes the size; no record after it; `create` returns `Ended` | Spec `end` |
| G9 | Clients only observe | Type-level: `Reader` vs `Journal` traits (OD-C5); a non-writer mutation has no step |
| G13.3 | `head(Acknowledged)` completes after writer loss | Directed liveness check in conformance (not a safety law) |

Not delivered here: G4 (durability is not observable in a call history; the contract's
safety does not need it, see below), G10–G12 (the `History` trait and `stamp`, boundaries
1/3), G11 (salvage), G14.

**Assumptions.** The contract's safety laws (linearizability) need only **A-crash, A-store
and A-writers**. They need no A-loss: when a majority is lost, every call returns
`Unavailable`, which the spec allows (fail closed, G11.1). A-loss(f) and A-domain buy
availability, not linearizability. G7's uniqueness adds A-crypto. G13.3 adds A-sync. No law
of this boundary uses A-keys or A-clock.

The refinement theorem (section 3.5) takes the kernel laws G1, G2, G3, G5, G6 and G8 of
boundary 1 as hypotheses. It does not reopen the protocol.

---

## 2. The minimal kernel

### 2.1 Abstract state (per stream)

```text
State := { created : Bool
         , log     : List (Epoch × Payload)   -- C(s) records; LSN i+1 is index i; never shrinks
         , floor   : Lsn                      -- first retained LSN, ≥ 1
         , seal    : Option (Epoch × Proposal)
         , ended   : Option Lsn }             -- the End size z
head σ := σ.log.length
```

Trimmed records stay in `log`: trim moves `floor`, it does not rewrite history (G1, G6).
This also gives `read` its semantics for free (section 2.3). Links are not in the contract
state: they take no LSN (G1, RTDB A1), and reconfiguration is invisible to callers.

`Proposal` is an opaque per-handle token. The handle is the proposer: a handle created after
a restart is a new proposal even with the same identity (G2.4). `Identity` is a fixture and
transport concept only.

`Limits` is a spec parameter: `max_record_bytes`, `max_append_bytes`, `quota_bytes`,
`MAX_APPEND_RECORDS = 4096`. Under GL OD-9(b) it comes from the genesis.

### 2.2 The seven verbs (exact signatures)

```rust
/// G9: what a reader-only credential can hold (the RTDB attester, RTDB §4.4).
pub trait Reader: Send + Sync {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>>;
    fn read(&self, stream: StreamId, from: Lsn, max: usize, wait: Duration)
        -> BoxFuture<'_, Result<Page>>;
}

/// The writer's surface. One handle is one proposal.
pub trait Journal: Reader {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;
    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>>;
    fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>)
        -> BoxFuture<'_, Result<Lsn>>;
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>>;
}

pub enum Mode { Linearizable, Acknowledged }

pub struct View {
    pub head: Lsn,
    pub floor: Lsn,
    pub epoch: Epoch,      // the sealed epoch at the observation, 0 if none
    pub mine: bool,        // Linearizable only: this handle held `epoch` at the linearization point
    pub ended: bool,
}

pub struct Page { pub floor: Lsn, pub records: Vec<(Lsn, Bytes)>, pub head: Lsn } // unchanged

pub enum JournalError {
    Fenced { current: Epoch }, Conflict { head: Lsn }, Trimmed { floor: Lsn },
    TooLarge { max: usize }, Full { floor: Lsn }, NotFound,
    Ended { size: Lsn },   // replaces Deleted
    Unavailable,
    Corrupted,             // outside the spec: an assumption was violated (A-keys, A-store)
}
```

Changes against `contract/src/lib.rs:213-238`, each tied to a guarantee:

| Change | Forced by | Note |
| --- | --- | --- |
| `head(stream)` → `head(stream, mode) -> View` | G5, GL OD-5 | Folds `head`, `confirm_writer_head` (`mine`), `observed_head`, `published_head`, `published_prefix` (`writer/mod.rs:441-466`) |
| `delete(stream)` → `end(stream, epoch, size)` | G8, GL OD-4 | Conditional on `size == head`, like `append`'s `at`. Folds `close`, `close_at` (`writer/mod.rs:391-399`) and `delete`. Deletion is `end` then `trim(size)` |
| `Deleted` → `Ended { size }` | G8 | `create` of an ended genesis and `append` after `End` return it |
| Seal keyed on the handle's proposal | G2.4, D-C1 | Reference journals mint a proposal per `handle()` |
| `Reader` / `Journal` split | G9 | OD-C5 |
| `View` has no `retained_bytes`, `bookmark`, `replay` | G6 excludes the bookmark (GL OD-6); `retained_bytes` is advisory (GL row 28) | OD-C4 |
| `Genesis` is plain bytes; equality is byte equality | G7, D-C4 | `key.rs` leaves with keyed opening (GL OD-7) |

`wait` stays in `read`'s signature. It has no safety meaning: the spec ignores it, and
a page returned after the deadline is just an older observation.

### 2.3 Spec transitions

Mutations are deterministic **given** the refusal choice. Where several refusals apply, the
spec allows any of them (OD-C2, D-C3). `ok(c, e) := σ.seal = some (e, c.proposal)`.

| Action | Refusals that may apply (any one may be returned) | Effect when none applies | Value |
| --- | --- | --- | --- |
| `create g` | `Ended{z}` if `σ.ended = some z` | `created := true` if not yet | `H(g)` |
| `seal e` | `Fenced{e'}` if `σ.seal = some (e', p')` and (`e < e'` or `e = e' ∧ p' ≠ c.proposal`) | `seal := (e, c.proposal)` | `head σ` |
| `put e at r` (one record of an append) | `Fenced` if `¬ ok(c,e)`; `Ended{z}` if ended and `at > z`; `Trimmed{floor}` if `at < floor`; `Conflict{head}` if `at > head+1`, or `at ≤ head ∧ log[at] ≠ (e, r)`; `Full{floor}` if `at = head+1` and retained bytes + `|r|` > quota | if `at = head+1`, `log := log ++ [(e, r)]`; else nothing (retained identical) | — |
| `trim e t` | `Fenced` if `¬ ok(c,e)`; `Conflict{head}` if `t > head` | `floor := max floor (t+1)` | `()` |
| `end e z` | `Fenced` if `¬ ok(c,e)`; `Conflict{head}` if `z ≠ head`, or ended at `z' ≠ z` | `ended := some z` (idempotent if already `z`) | `()` |

Every action on an absent stream except `create` returns `NotFound`. `seal` on an ended
stream is allowed and returns `z` (OD-C11): G8 lets a new epoch trim and repair an ended
stream, never add a record (TJ §10.1: "A later seal can maintain placement or delete the
stream, and cannot grant permission to add records").

**Append** is not one action. A call `append(e, at, rs)` with `n = |rs|` is:
- a batch-level admission `batchOk limits rs := n ≥ 1 ∧ n ≤ 4096 ∧ ∀ r, |r| ≤ max_record ∧
  (n = 1 ∨ Σ|r| ≤ max_append)` (D-C2: the TJ rule). Failing it allows `Conflict` (empty) or
  `TooLarge{max}`, with no step;
- then `k` steps `put e (at+i) rs[i]` for `i < k`, in order, each at its own point inside the
  call interval;
- reply `Ok(at+n-1)` requires `k = n`; a definite refusal requires `k = 0`; `Unavailable`
  allows any `k ≤ n`, and its steps may also fall after the reply.

This is exactly what `per_record` already encodes (`history.rs:198-236`); the Lean model makes
it the definition.

**Observations** have no effect:
- `head Linearizable` at the linearization point returns
  `{head σ, σ.floor, epoch σ.seal, mine := ok(c, epoch), ended := σ.ended.isSome}`.
- `head Acknowledged` and `read` are **shadow observations**. Because `log` only grows and
  `floor`, `seal` and `ended` only grow, every past state is determined by a tuple
  `(h', f', e', ended') ≤ (head σ, σ.floor, epoch σ, ended σ)` with `f' ≤ h' + 1`. A shadow
  observation is legal iff such a tuple exists with:
  - `head Acknowledged`: `View{h', f', e', false, ended'}` and `h' ≥ ackLower(call)`, where
    `ackLower` is the largest `last` of an `Ok` append that responded before this call was
    invoked (G5: "covers every append acknowledged before the call");
  - `read from max`: either `Trimmed{f'}` with `from < f'`, or
    `Page{f', records, h'}` with `f' ≤ from` and
    `records = [(l, log[l].payload) | from ≤ l ≤ min(h', from + max - 1)]`.

  Shadow observations never see an uncommitted record: `h' ≤ head σ`.

### 2.4 Deleted, merged, moved out

| Mechanism (where) | Guarantee that would force it | Verdict |
| --- | --- | --- |
| `contract/src/state.rs` (277 lines) | none: it duplicates the spec | **Merge** into `contract/src/spec.rs` |
| `conformance/history.rs` `Model` (`:224-460`) | none: a third copy | **Delete**; the search calls `spec` |
| `Kernel.lean` (361 lines) | none (GL row 25) | **Delete** |
| `JournalRefinement.lean:104-236` (`Journal`, `Step`, `Trace`, `CompleteCut`, refinement to `Kernel.Step`) | none: the old top-level target | **Retire.** `Majority`, `majorities_overlap`, `durable_fence_excludes_stale_majority`, `distinct_zone_configuration_has_majority_after_loss` move to `Kernel/Quorum.lean` (boundary 1). `any_recovery_quorum_can_read_exact_entry` goes to boundary 4 (G4) |
| `contract/src/key.rs`, `Genesis::{from_opening, from_namespace_opening, keyed, binding_bytes}`, custom `PartialEq`/`Hash` for `Genesis` | none (G7 forbids a second ID rule) | **Move out** with keyed opening (GL OD-7) |
| `delete`, `Mutation::Delete`, `Deleted`, the `TOMBSTONE` check | G8 needs one terminal link | **Fold** into `end` / `Ended` |
| Writer `confirm_writer_head`, `observed_head`, `published_head`, `published_prefix`, `ObservedHead` | G5 needs one view, two modes | **Fold** into `Reader::head` |
| Writer `close`, `close_at`, `CloseSelection` | G8 | **Fold** into `Journal::end` (the `Exact { head }` form; the floor pin is dropped with `Close`, GL OD-4) |
| Writer `trim_with_bookmark`, `ReplayBookmark` in the contract surface | none (GL OD-6) | **Delete** |
| `SealPolicy` (`writer/mod.rs:65`) | none (GL row 12) | **Delete** |
| `retained_bytes` | advisory only | **Move out** of the contract: a Writer-specific advisory accessor (OD-C4) |
| `through == u64::MAX` branch (`state.rs:118`) | none (D-C6) | **Delete**; the spec bounds LSNs below `2^64 - 1`: `append` returns `Conflict` when `at + n - 1` would reach it |
| `MemoryJournal`, `FileJournal`, `timer.rs` | not guarantees; RTDB unit tests use both | **Keep** as thin shells over `spec` |

Nothing is added except `Mode`, `View`, `Ended`, the `Reader` trait and the per-handle
proposal. All replace something larger.

---

## 3. Core laws and the Lean model

### 3.1 Lean files

| File | Contents | Status |
| --- | --- | --- |
| `Logkeeper/Contract/Spec.lean` | `Epoch`, `Lsn`, `Proposal`, `Limits`, `State`, `Action`, `Refusal`, `Value`; `refusals : Limits → State → Caller → Action → List Refusal`; `apply : State → Caller → Action → State × Value`; `batchOk`; the decision functions `decideSeal`, `decidePut`, `decideTrim`, `decideEnd`, `decideCreate` that the link targets | **New** |
| `Logkeeper/Contract/Observe.lean` | `View`, `Page`, `Shadow σ (h', f', e', ended')`, `ViewOk`, `PageOk` | **New** |
| `Logkeeper/Contract/History.lean` | `Call`, `Op`, `Result`, real-time order, `split` (per-record), `ackLower`, `Linearizable limits H` | **New** |
| `Logkeeper/Contract/Laws.lean` | S1–S16 and H1–H8 below | **New** |
| `Logkeeper/Contract/Check.lean` | executable `check : Limits → List Call → Bool` (the memoized DFS of `history.rs:243-290`, restated), `check_sound`, `check_complete` | **New** |
| `Logkeeper/Contract/FromKernel.lean` | `Observed` (writer-visible events of an execution), `KernelLaws`, `kernel_refines_contract` | **New** |
| `verification/lean/check_contract_history.lean` | `main`: reads JSONL histories, runs `check`, prints verdicts | **New**, mirrors `check_stream_trace.lean` |
| `Kernel.lean` | | **Delete** |
| `JournalRefinement.lean` | | **Retire** lines 104-236; the quorum lemmas move (section 2.4) |
| `StreamJournal.lean` `deleteKeeper`, `tombstone_is_terminal` | | **Retire** with `Delete` (boundary 1 restates the keeper model) |
| `StreamJournal`, `StreamHead`, `StreamRead`, `PrefixAgreement`, `DurableAcceptor` | | **Keep**; they discharge `KernelLaws` fields (section 3.5) |

`Contract/*` imports only `Std`. Nothing in the contract model depends on the protocol model;
the dependency runs the other way through `FromKernel.lean`. That keeps the contract the
single top-level object.

### 3.2 Sequential laws (over `apply`/`refusals`)

Notation: `σ ⟶[c, a, o] σ'` is one spec step by caller `c`, action `a`, outcome `o`.

- **S1 `log_grows`**: `σ ⟶ σ' → σ.log <+: σ'.log`. (G1)
- **S2 `position_immutable`**: `σ ⟶* σ' → l < head σ → σ'.log[l]? = σ.log[l]?`. (G1)
- **S3 `floor_monotone_bounded`**: `σ ⟶ σ' → σ.floor ≤ σ'.floor ∧ σ'.floor ≤ head σ' + 1`. (G6)
- **S4 `seal_monotone`**: `σ ⟶ σ' → epoch σ.seal ≤ epoch σ'.seal ∧
  (epoch σ.seal = epoch σ'.seal → σ.seal = σ'.seal ∨ σ.seal = none)`. (G2)
- **S5 `mutation_requires_current_seal`**: for `a ∈ {put, trim, end}` at epoch `e`,
  `σ ⟶[c, a, o] σ' ∧ σ' ≠ σ → σ.seal = some (e, c.proposal)`. (G2.3, G2.4)
- **S6 `seal_returns_head`**: `σ ⟶[c, seal e, Ok h] σ' → h = head σ ∧ σ'.log = σ.log`. (G2.1)
- **S7 `refusal_no_effect`**: `σ ⟶[c, a, Err r] σ' → σ' = σ`. (G2.5, G3)
- **S8 `put_exact`**: `σ ⟶[c, put e at r, ok] σ' → σ'.log[at - 1]? = some (e, r)`. (G3)
- **S9 `identical_retry`**: `ok(c,e) ∧ at ≥ σ.floor ∧ (∀ i < n, σ.log[at - 1 + i]? = some (e, rs[i]))
  → appendSeq σ c e at rs = (Ok (at + n - 1), σ)`. (G3, R-G4)
- **S10 `divergence_conflicts`**: `at ≤ head σ ∧ σ.log[at - 1]? ≠ some (e, r) →
  Conflict ∈ refusals σ c (put e at r) ∧ ¬ (σ ⟶[c, put e at r, ok] _)`. (G3)
- **S11 `conditional`**: `at > head σ + 1 → ¬ (σ ⟶[c, put e at r, ok] _)`. (G3)
- **S12 `trim_never_full`**: `Full ∉ refusals σ c (trim e t)`. (G6 "trim needs no space")
- **S13 `end_final`**: `σ.ended = some z → σ ⟶* σ' → head σ' = z ∧ σ'.ended = some z`. (G8)
- **S14 `end_exact`**: `σ ⟶[c, end e z, ok] σ' → z = head σ`. (G8)
- **S15 `create_idempotent`**: `σ.created ∧ σ.ended = none → σ ⟶[c, create g, Ok id] σ ∧ id = H g`;
  `σ.ended = some z → refusals σ c (create g) = [Ended z]`. (G7, G8)
- **S16 `absent_not_found`**: `¬ σ.created → a ≠ create → refusals σ c a = [NotFound]`.

All are pure statements over a total function; most are `simp`/`omega`/`decide`.

### 3.3 History laws (over `Linearizable limits H`)

`H` is one stream's call history. `Linearizable limits H` means: there is an order of the
steps of `split H` (one per record for `Ok`/`Unavailable` appends, one per other mutation,
none for definite refusals) that respects real time (a step of a non-`Unavailable` call that
responded before another call's invocation comes first) and per-call order, such that each
strong call's result equals the spec's output at its point, and each shadow call's result
satisfies `ViewOk` / `PageOk` against the state at some point inside its interval.

- **H1 `one_history`**: any two pages or views in `H` agree on every LSN they both cover. (G1)
- **H2 `acked_visible`**: `Ok(last)` append responds before a `head` call (either mode) is
  invoked → `view.head ≥ last`. (G5)
- **H3 `linearizable_head_monotone`**: two `Linearizable` heads ordered in real time have
  non-decreasing `(head, floor, epoch)`. (G5)
- **H4 `fenced_is_definite`**: a definitely refused append contributes no step, so if some
  later page shows a record at a position it targeted, that record came from another call's
  step. (G2.5)
- **H5 `seal_covers_and_fences`**: `seal e` responds `Ok h` → `h ≥ last` of every `Ok` append
  that responded before its invocation, and no `put` at epoch `< e` is placed after it. (G2.1, G2.2)
- **H6 `trimmed_below_observed_floor`**: `Trimmed{f}` for `read from` → `from < f` and some
  `trim` with `t + 1 ≥ f` is placed before. (G5)
- **H7 `mine_confirms_writer`**: `head Linearizable` returns `mine = true` → the caller's
  `(epoch, proposal)` is `σ.seal` at its point. (G5, RTDB §4.5)
- **H8 `locality`**: per-stream linearizability of every stream implies linearizability of
  the whole multi-stream history (Herlihy–Wing locality; stated for our op set and proved).

### 3.4 Checker laws

- **K1 `check_sound`**: `check limits H = true → Linearizable limits H`.
- **K2 `check_complete`**: `|split H| < 64 → Linearizable limits H → check limits H = true`.
- **K3 `memo_sound`**: a `(placed, state)` pair rejected once is rejected for every order that
  reaches it (justifies the memo of `history.rs:243-290`).

K1 is what makes a passing conformance run evidence. K2 is what makes a failing run a real bug
and not a checker artefact.

### 3.5 Refinement from writer-observable behaviour

`FromKernel.lean` defines the observation of an execution: the sequence of `invoke(c, op)` and
`respond(c, result)` events that `Writer`'s `Journal` methods emit. It then states the kernel
laws as **hypotheses** over a timeline, not as protocol definitions:

```lean
structure KernelLaws (x : Observed) where
  committed  : Time → List (Epoch × Payload)          -- C(s) at each time (G1)
  grows      : t ≤ t' → committed t <+: committed t'
  floorAt    : Time → Lsn          ; floor_mono : ...  -- G6
  sealAt     : Time → Option (Epoch × Proposal) ; seal_mono : ...   -- G2
  endAt      : Time → Option Lsn    ; end_final : ...  -- G8
  onlyHolder : committed grows at t by (e, r) → sealAt t = some (e, p) ∧ p issued that put   -- G2.3
  okWithin   : respond c (Ok v) → ∃ t ∈ interval, v = specValue (α t) op                    -- G3, G5
  definite   : respond c (Err r) → r ≠ Unavailable → no step of that call ever enters committed -- G2.5
  shadow     : respond c (Acknowledged view / page) → ∃ t ∈ interval, ShadowOk (α t) ...       -- G5
```

with `α t := {created, committed t, floorAt t, sealAt t, endAt t}`.

- **R1 `kernel_refines_contract`**: `KernelLaws x → Linearizable limits (calls x)`.
  Proof: linearization points are the times `committed`, `floorAt`, `sealAt`, `endAt` change
  (one step each, since `grows` adds one record at a time); strong calls take their `okWithin`
  witness; shadow calls their `shadow` witness. Real-time order follows from the witnesses
  being inside the intervals.
- **R2 `definite_refusal_classification`**: the Writer's aggregation `refusal`
  (`src/stream/proposer/mod.rs:244-284`) returns a definite error only from a quorum of equal
  refusals, or one `Ended` from a keeper whose **committed** prefix holds `End`. This
  discharges `KernelLaws.definite` from keeper replies. (Today's comment at `:245-247` makes
  the same argument for `Deleted`; with `End` the keeper must refuse only on a committed, not
  an accepted, `End`.)

Boundary 1 instantiates `KernelLaws` from `StreamJournal.committed_contiguous_and_irrevocable`,
`seal_fences_and_covers_acknowledged_appends`, `late_lower_epoch_cannot_extend_after_seal` and
`StreamHead`/`StreamRead`'s `sampled_copy_covers`, `cut_in_window`, `selected_page_origin`
(or their restatements in `Kernel/Committed.lean`). This boundary proves R1 once, against the
interface, so the protocol can change without touching the contract proof.

---

## 4. Rust shape

### 4.1 The verified kernel: `contract/src/spec.rs` (new, pure, no I/O, no async)

```rust
pub struct Limits { pub max_record_bytes: usize, pub max_append_bytes: usize, pub quota_bytes: u64 }
pub struct Proposal(pub u128);
pub struct State { created: bool, log: Vec<(Epoch, Bytes)>, floor: Lsn,
                   seal: Option<(Epoch, Proposal)>, ended: Option<Lsn>, retained_bytes: u64 }

// Scalar decisions: Verus-verified, linked to Lean.
pub fn decide_create(created: bool, ended: Option<u64>) -> CreateDecision;            // Install | Same | Ended(z)
pub fn decide_seal(current: Option<(u64, u128)>, epoch: u64, proposal: u128) -> SealDecision; // Install | Same | Fenced(e')
pub fn holds(current: Option<(u64, u128)>, epoch: u64, proposal: u128) -> bool;
pub fn batch_ok(n: usize, max_record: usize, total: u64, lens_ok: bool, limits: &Limits) -> BatchDecision;
pub fn decide_put(holds: bool, ended: Option<u64>, at: u64, floor: u64, head: u64,
                  identical: bool, room: bool) -> PutRefusals;                          // bit set; empty = admit
pub fn decide_trim(holds: bool, through: u64, floor: u64, head: u64) -> TrimDecision;  // Advance(f) | Same | refusals
pub fn decide_end(holds: bool, ended: Option<u64>, size: u64, head: u64) -> EndDecision;
pub fn view_ok(mode: Mode, v: &View, head: u64, floor: u64, epoch: u64, ended: bool, ack_lower: u64) -> bool;
pub fn page_ok(from: u64, max: usize, page_floor: u64, page_head: u64, floor: u64, head: u64) -> bool;

// Data path: thin, covered by differential replay against Lean (section 5).
impl State {
    pub fn step(&mut self, caller: Proposal, action: &Action, limits: &Limits) -> Outcome;      // one spec step
    pub fn allowed(&self, caller: Proposal, action: &Action, limits: &Limits) -> Allowed;     // refusal set + Ok effect
    pub fn page(&self, from: Lsn, max: usize) -> Page;
}
```

Users of `spec.rs`:
- `reference.rs` / `file.rs`: `Engine::mutate` calls `State::allowed`, picks the first
  refusal in a fixed order (any order is legal), persists, then `step`. About 150 lines of
  shell: a mutex, wakers, the file. `state.rs` is deleted.
- `conformance/history.rs`: the search keeps its shape; `Model` becomes `spec::State`;
  `matches` uses `allowed` (refusal sets, D-C3), `view_ok` and `page_ok`. It gains
  `fn export(calls: &[Call]) -> String` (JSONL for the Lean checker).
- The Writer does **not** call `spec.rs`. It is checked against it (sections 3.5 and 5).

### 4.2 The writer shell

`impl Journal for Writer` (`src/stream/writer/mod.rs:778-908`) stays a dispatcher: each verb
runs one sans-IO proposer machine through `driver::run_detached` and maps its terminal
outcome. After this boundary its public surface is `Reader + Journal + History` plus
administration (`reconfigure*`, `enroll`, `retire`, `stats`). Every caller-visible result
then passes through two pure functions, both already in the `stream_proposer` area:
`map_refusal` and `refusal` (`proposer/mod.rs:223-284`). R2 is their law.

### 4.3 Verus area and links

New area `verification/verus/contract_spec/` (`area.json`, `laws.rs`, `proof.rs`,
`README.md`) over `contract/src/spec.rs`. Laws, as Verus `ensures` on the decision functions:

| Verus law | Lean target (link equivalence) |
| --- | --- |
| `decide_seal` installs iff `current = None ∨ e > e' ∨ (e = e' ∧ p = p')` | `link_decide_seal` ↔ `Contract.Spec.decideSeal` |
| `holds` iff `current = Some((epoch, proposal))` | `link_holds` ↔ `Contract.Spec.Holds` |
| `batch_ok` refuses iff empty, `n > 4096`, a record too large, or `n > 1 ∧ total > max_append` | `link_batch_ok` ↔ `Contract.Spec.batchOk` |
| `decide_put` admits iff `holds ∧ ¬ended-above ∧ floor ≤ at ≤ head+1 ∧ (at ≤ head → identical) ∧ (at = head+1 → room)`; each refusal bit iff its condition | `link_decide_put` ↔ `Contract.Spec.decidePut` |
| `decide_trim`: `Advance(max(floor, t+1))` iff `holds ∧ t ≤ head`; never `Full` | `link_decide_trim` ↔ `Contract.Spec.decideTrim` |
| `decide_end` admits iff `holds ∧ size = head ∧ (ended = None ∨ ended = Some(size))` | `link_decide_end` ↔ `Contract.Spec.decideEnd` |
| `decide_create` | `link_decide_create` ↔ `Contract.Spec.decideCreate` |
| `view_ok`, `page_ok` | `link_view_ok` ↔ `Contract.Observe.ViewOk`, `link_page_ok` ↔ `Contract.Observe.PageOk` |
| `refusal` definite ⇒ quorum (extends `stream_proposer`) | `link_definite` ↔ `Contract.FromKernel.Definite` |

`verification/link/specs.json` gains a `contract_spec` entry for `contract/src/spec.rs`;
`Equivalences.lean` gains the ten `link_*` theorems; `controls.json` gains one Verus-side and
one Lean-side control per link (section 5.3). All types are `bool`, `u64`, `u128` and
`Option`, which the translator already supports (`link/README.md` "Representations").

---

## 5. Evidence besides proofs

### 5.1 One history format, two checkers

`conformance::history::export` writes each recorded history as JSONL
(`{proposal, op, invocation, response, result}`; payloads hex). Producers:
- the conformance suite on `MemoryJournal`, `FileJournal`, `Cluster::in_memory` and
  `Cluster::start` (`src/stream/testing/cluster.rs:698`, `src/stream/keeper/tests.rs:2603`);
- the seeded simulator (`src/stream/keeper/simulation/mod.rs`), all seeds of
  `LOGKEEPER_SIM_SEEDS`;
- RTDB's `stream_journal_conforms_to_the_contract` (RTDB `journal-logkeeper/src/tests.rs`),
  without any RTDB change beyond the new trait.

`verification/lean/run_contract_histories.py` replays the corpus through
`check_contract_history.lean` and requires the Lean verdict to equal the Rust verdict on
every history (differential). By K1, a Lean `true` is a proof of linearizability for that run.

### 5.2 Simulator additions

- Batch appends of 1–4 records, with `crash_during` and reply loss (closes D-C5).
- A restarted writer with the **same identity** and a new proposal (closes D-C1 for the
  Writer).
- `end` racing an append and a seal; `create` after `end`.
- `head(Acknowledged)` after the writer's handle is dropped and its keepers' replies to it are
  lost (G13.3 liveness, with a deadline).
- The repairer's seal is recorded under its own proposal, not an identity
  (`simulation/mod.rs:151-170`).

### 5.3 Negative controls (each must fail at a named law)

**Lean-side model mutations** (must break the named theorem; run by `link/run.py` controls
and a new `Contract` control list):

| Mutation of `Spec.lean` | Must fail |
| --- | --- |
| `decideSeal` accepts `e = e' ∧ p ≠ p'` | S5, H5 |
| `decidePut` drops `at ≤ head + 1` | S11, S2 |
| `decideTrim` sets `floor := t + 1` unconditionally | S3 |
| `decidePut` ignores `ended` | S13 |
| `decideCreate` returns `Ok` when ended | S15 |
| `identical` compares bytes but not epoch | S9/S10 (OD-C7) |
| `ViewOk Acknowledged` drops `h' ≥ ackLower` | H2 |
| `split` lets a definite refusal place a step | H4, R2 |

**History mutations** (`run_contract_histories.py --controls`): take real recorded
histories and mutate one row; both checkers must reject:
1. flip one byte of one page record (H1);
2. rewrite an `Unavailable` append as `Fenced` when a later page shows its record and no
   other call wrote it (H4);
3. make two equal-epoch seals both `Ok` from different proposals (S5);
4. lower a `Linearizable` head below an earlier acknowledged `last` (H2);
5. set `page.floor > from` without `Trimmed` (PageOk);
6. add an `Ok` append after an `Ok` `end` (S13);
7. turn a divergent retry's `Conflict` into `Ok` (S10);
8. set `mine = true` on a head by a fenced handle (H7).

**Rust source mutations** (Verus `contract_spec` controls, `area.json`): `<` for `<=` in
`decide_seal`; drop the epoch from `identical`; drop `n > 1` from `batch_ok`; allow
`through > head` in `decide_trim`; drop the `ended` check in `decide_put`. Each must fail its
`ensures`, and the same mutation applied to the reference journal must fail conformance.

**Writer mutations** (simulator controls): in `proposer::refusal`, return `Fenced` on one
fenced reply instead of a quorum; in `head`, return the local tail instead of the confirmed
index. Each must make at least one seed's history fail both checkers.

---

## 6. Implementation steps

Ordered. Each step names the files it owns; nothing outside them changes in that step.

| # | Files owned | Work | Acceptance gate |
| --- | --- | --- | --- |
| C0 | `verification/lean/Logkeeper/Kernel.lean` (delete), `JournalRefinement.lean` (remove `import Logkeeper.Kernel`, `open Kernel`, lines 104-236), `Logkeeper.lean` (imports) | Remove the old top-level model. Coordinate with boundary 1, which moves the quorum lemmas to `Kernel/Quorum.lean` | `lake build` green; `#print axioms` shows only `propext`, `Classical.choice`, `Quot.sound` |
| C1 | `Logkeeper/Contract/{Spec,Observe,Laws}.lean` | State, actions, decisions, S1–S16 | Build green; the eight Lean-side controls each fail at the named law |
| C2 | `Logkeeper/Contract/{History,Check}.lean`, `verification/lean/check_contract_history.lean`, `verification/lean/run_contract_histories.py` | `Linearizable`, H1–H8, executable `check`, K1–K3, JSONL reader | K1–K3 proved; the exe accepts the unit histories of `history.rs:466-632` and rejects their mutated forms |
| C3 | `contract/src/{lib.rs, spec.rs (new), reference.rs, file.rs, conformance/mod.rs, conformance/history.rs, conformance/tests.rs, file/tests.rs}`; delete `contract/src/{state.rs, key.rs}`; `contract/README.md` | New trait shape (section 2.2), proposal per handle, `spec.rs`, `Ended`, lone-record rule, refusal sets, `export`, directed checks whose expectations are computed by `spec` | `cargo test -p journal-contract --features conformance` green on `MemoryJournal` and `FileJournal`; a new `RESTART_SEAL` check (new handle, same identity, same epoch → `Fenced`) passes |
| C4 | `verification/verus/contract_spec/*`, `verification/verus/run.py` (area list), `verification/link/{specs.json, Equivalences.lean, controls.json, inventory.md, README.md}` | Verus laws and ten links | `verus/run.py contract_spec` green with every control failing at its function; `link/run.py` green with every new control failing inside its equivalence |
| C5 | `src/stream/writer/{mod.rs (Journal/Reader impls and the removed methods), head.rs}`, `src/stream/proposer/mod.rs` (`refusal` for `Ended`) | Writer implements the new traits; folds the four head reads and `close`/`close_at`/`delete`; deletes `SealPolicy`, `trim_with_bookmark` from the public surface; `retained_bytes` as an advisory accessor (OD-C4). Boundaries 1–2 own the proposer machines and the `End` link itself | `conformance::run` green on `Cluster::in_memory` and `Cluster::start`; R2's Verus law and its control in `stream_proposer` |
| C6 | `src/stream/keeper/simulation/{mod.rs, combined.rs, recovery.rs, repair.rs}` | Proposal-keyed recording, batch appends, restart, `end`, Acknowledged-after-loss, JSONL export | All seeds pass both checkers with identical verdicts; the eight history controls and two Writer controls are rejected by both |
| C7 | `Logkeeper/Contract/FromKernel.lean` | `KernelLaws`, R1, R2 statement | R1 proved with no `sorry`; boundary 1's instantiation is tracked as an open obligation until `Kernel/Committed.lean` lands, then closed |
| C8 | `verification/target-journal.md` §10.1, §10.3, §16; `verification/formal-inventory.md` | Contract text = Lean spec; FI rows: "Contract spec — shipped-linked (`contract_spec`)", "Conformance checker — sound and complete (K1, K2)", "Writer refines contract — modeled (R1), replayed (C6)" | Docs name only existing theorems and areas (a grep for each cited name succeeds) |
| C9 | RTDB `rust/crates/journal-logkeeper` (RTDB's repository, not this one) | Adapter migration: `head(mode)`, `end`, `Ended`, `Reader` for the attester | RTDB's `stream_journal_conforms_to_the_contract` green against the pinned `main` SHA |

C1–C2 and C3 can run in parallel. C4 needs C1 and C3. C5 needs C3 and boundary 1's `End`.
C6 needs C2 and C5. C7 needs C2.

---

## 7. Owner decisions

**OD-C1. The Lean contract model is the single source of truth** (changes TJ §10.1 from
prose to "the text summarizes `Contract/Spec.lean`"; deletes `state.rs` and `Model`).
Options: (a) keep prose plus the Rust checker; (b) the Lean model, a Verus-linked Rust
`spec.rs`, and a proved checker. **Recommend (b).**

**OD-C2. Refusal precedence** (changes the reference journals' observable error choice).
Options: (a) one fixed order in the spec, which today the Writer violates (D-C3); (b) the spec
allows any applicable definite refusal. **Recommend (b).** Every definite refusal commits
nothing, so the consumer's safety does not depend on which one it sees. A fixed order would
force the Writer to collect every refusal before replying.

**OD-C3. `end(stream, epoch, size)` is conditional on the exact size** (part of GL OD-4;
changes `delete` and `close`). Options: (a) `end(stream, epoch)` ending at whatever head the
quorum holds; (b) `end` with `size`, `Conflict{head}` if different, idempotent on retry.
**Recommend (b).** It is what `close_at` already does for RTDB's lossless source cut
(`server/src/multi/activation/recovery.rs:1275` via `close_at`), and it gives `end` the same
exact-outcome shape as `append` (G3).

**OD-C4. `retained_bytes` leaves the contract.** Options: (a) a non-normative `View` field
(GL row 28); (b) a Writer-only advisory accessor, outside `Reader`. **Recommend (b).** The
spec cannot state anything about it, and RTDB's single use (residence budget,
`db/src/multi.rs:321-330`) is a Writer-specific concern. Under GL OD-9(b) RTDB also knows the
quota from the genesis.

**OD-C5. Split `Reader` from `Journal`** (G9 at type level; changes the trait).
Options: (a) one trait, with a reader's mutation returning `Unavailable` (today's
`map_refusal` maps `Unauthorized` to `Unavailable`, `proposer/mod.rs:236-241`); (b) two
traits. **Recommend (b).** The RTDB attester then cannot compile a mutation. No `Denied`
error is added: a mis-provisioned writer credential is an operations fault.

**OD-C6. The fence is the handle's proposal, not the identity** (changes reference-journal
semantics, D-C1). Options: (a) keep identity (reference stays weaker than the Writer and TJ
§10.1); (b) per-handle proposal everywhere. **Recommend (b).** RTDB unit tests that create two
handles with the same identity and expect the second to reuse the first's seal would change;
the risk is a test-only migration.

**OD-C7. An identical retry matches payload and epoch.** Options: (a) bytes and epoch
(today: `state.rs:221`, keeper `same_record(at, epoch, …)`, `keeper/state.rs:1259`); (b) bytes
only. **Recommend (a)**: it is implemented, it is stronger, and with `Leaf.writer_epoch`
deleted the epoch is still derived from the chain (G10.2). A successor that resends its
predecessor's batch gets `Conflict`, which is correct: its seal already returned those records.

**OD-C8. The lone-record limit** (D-C2). Options: (a) the TJ §6.1 rule, `n = 1 ∨ Σ ≤
max_append`, in the spec and both references; (b) one uniform batch limit, with
`max_record_bytes ≤ max_append_bytes`. **Recommend (a)**, since (b) would lower RTDB's
largest record from 32 MiB to 4 MiB. (b) is one rule smaller; choose it only if RTDB has no
record above 4 MiB.

**OD-C9. `Corrupted` stays outside the spec.** It signals a broken assumption (A-keys,
A-store). The checker treats any `Corrupted` in a healthy-fixture history as a failure.
**Recommend yes.**

**OD-C10. Seal after `End` is allowed and returns `z`; records are refused.** Options:
(a) allowed, so a new epoch can trim and repair an ended stream (G8 last bullet, G6); (b)
refused with `Ended`, so an ended stream whose writer died before trimming is retained forever.
**Recommend (a).**

**OD-C11. Keep `FileJournal`.** It guarantees nothing that `MemoryJournal` does not, but RTDB
tests use it (`db/src/multi/tests.rs:9`). **Recommend keep**, as a shell over `spec.rs`.
