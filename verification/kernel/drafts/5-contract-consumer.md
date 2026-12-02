# Boundary 5: the contract as the top-level specification (consumer-first draft)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`),
RTDB `origin/main` (read with `git show` / `git grep`, read-only). Guarantee IDs G1–G14 and OD-1…OD-10
are those of `verification/kernel/00-guarantees.md` (**GL**). TJ = `verification/target-journal.md`,
FI = `verification/formal-inventory.md`, RTDB §n = `dev/doc/rtdb-multi-writer-driven.md`.
Sibling drafts referenced: `1-authority-proof.md` (OD-A1…A4), `2-takeover-proof.md`.

Lens: start from how RTDB Multi actually calls the journal, derive the contract from that, and make
the contract (one Lean model) the single specification that the reference journals, the
conformance checker and the Logkeeper `Writer` all answer to.

---

## 0. Findings that drive the design (all grounded)

**F1. The reference journal is RTDB's test oracle, so it must be the spec, exactly.**
RTDB's engine holds the journal as `Arc<dyn Journal>` (`rust/crates/db/src/journal.rs:127`,
`db/src/multi.rs:242`) and runs its database tests on `MemoryJournal`/`FileJournal`
(`db/src/multi/tests.rs:9`, 83 handles minted with `NODE_1_IDENTITY` alone). Whatever the
reference permits, RTDB's tests accept. Any gap between the reference and the shipped `Writer` is a
consumer bug that only shows in production.

**F2. The contract is not the whole interface RTDB uses, and the missing parts are exactly the
untested ones.** `journal-contract` says it is "the whole interface a consumer … sees"
(`contract/src/lib.rs:1`), but RTDB's adapter adds `confirm_writer_head`, `retained_prefix`,
`published_prefix`, `mark_replay`, `trim_with_checkpoint`, `verified_failure_domains`, `close_at`,
`open_keyed`, `sample_clock`, timed originals (`rust/crates/journal-logkeeper/src/lib.rs`; GL §0
counts the sites). On a reference journal these paths silently change shape:
- `Stream::confirm_writer_head` falls back to `seal(epoch)` when there is no Logkeeper history
  (`db/src/journal.rs:365-370`): writer confirmation is emulated by an idempotent reseal.
- `retained_prefix` / `published_prefix` return `Ok(None)` without Logkeeper
  (`db/src/journal.rs` `retained_prefix`, `published_prefix`).
- `with_residence_journal_limit` fails closed when `retained_bytes` is `None`
  (`db/src/multi.rs:321-330`), so the residence-budget path cannot run on the reference.
- Checkpoint base selection has two implementations: `find_base` (forward search, used when no
  bookmark exists) and `read_bookmarked_base` (Logkeeper only) (`db/src/replay.rs:1799-1820`,
  `find_base` at ~1846). The Logkeeper path is never exercised by reference-backed tests.
- The cold-writer takeover falls back from `head()` to `published_prefix` on `Unavailable`
  (`multi/src/application.rs:298-303`; `db/src/multi.rs:324-327`).

So the consumer-visible observation primitive (G5) lives outside the contract, and RTDB tests a
different program than it ships.

**F3. Seal identity drift (G2.4).** The reference and the conformance model fence by
`Identity`: `State::decide` accepts `Seal` when `current == epoch && owner == identity`
(`contract/src/state.rs`, `Mutation::Seal` arm), and `Model::step` does the same
(`contract/src/conformance/history.rs`, `Op::Seal`). The `Writer` fences by a per-instance
`proposal: u128` (`src/stream/writer/mod.rs:107,153`), TJ §10.1 says "A new proposer at the same
epoch is fenced, including a restarted writer with the same identity", and RTDB relies on it
(RTDB §4.2 Failures: "Restarted process at the same epoch: `Fenced`"; the commissioning race in
`db/src/journal.rs` `commission` seals epoch 1 and expects the loser fenced). The conformance
check `SAME_SEAL` reseals through the *same* handle, so the drift is invisible
(`contract/src/conformance/mod.rs`, `fencing`).

**F4. Batch byte limit drift (G3).** The reference and the model refuse any batch over
`max_append_bytes`, including a lone record (`state.rs` `decide_append`; `history.rs`
`Op::Append`). The `Writer` applies that limit only when `records.len() > 1`
(`src/stream/writer/mod.rs`, `append`), which is what TJ §6.1 specifies ("A lone record is bounded
only by `max_record_bytes`"). Conformance `LIMITS` (`max_record_bytes: 8`) cannot see it.

**F5. Unauthorized is reported as "unknown outcome" (G9 vs G3).** The keeper refuses a client's
mutation with `Refusal::Unauthorized` (`src/stream/keeper/rules.rs:394,613`) and the proposer maps it
to `JournalError::Unavailable` (`src/stream/proposer/mod.rs:237-241`). `Unavailable` means "some
prefix may have committed". RTDB's reader-only attester (RTDB §4.4 step 2) therefore cannot tell a
credential mistake from an outage, and the contract has no definite refusal for G9.

**F6. `delete` is epoch-free and any writer identity may end a live stream.** `Journal::delete`
takes no epoch (`contract/src/lib.rs`); `Writer::delete_stream` seals at `promised + 1`
(`src/stream/writer/mod.rs:913-940`). RTDB's three production callers are operator flows that then
confirm by `head() == Err(Deleted)`: `multi/src/application/disposal.rs:428`,
`server/src/multi.rs:952`, `server/src/multi/activation/destination.rs:110`. The terminal cut RTDB
actually needs for lossless transfer is `close_at(stream, head, floor)` outside the contract
(`server/src/multi/activation/recovery.rs:1275`; `journal-logkeeper/src/history.rs:376`).

**F7. There is no Lean model of the contract.** The sequential contract exists twice in Rust
(`state.rs` `State::decide/apply`; `history.rs` `Model::step/matches`) and once in prose (TJ §10.1).
The nearest Lean, `Kernel.lean`, models RTDB-era concepts (`checkpointEnd`, `replays`,
`Placement.generation`, `Authority.sealed/retired`), and `JournalRefinement.lean:133-194` refines
*that*. `StreamHead.head_linearizable` and `StreamRead.selected_page_origin` prove properties of the
protocol, but not against a contract specification.

**F8. Error payloads RTDB reads** (`git grep` outside `crates/journal-logkeeper`):
`Fenced { current }` 14 sites (competing-seal bookkeeping), `Trimmed { floor }` 10 (re-base),
`Conflict { head }` 3 (commissioning), `Full { floor }` 0, `TooLarge { max }` 0 (only the kind:
`db/src/journal.rs:719-730`). `NotFound` and `Deleted` share one RTDB code
(`db/src/journal.rs:723`) but `activation/destination.rs:98-106` distinguishes them (create versus
done).

**F9. The checker is already the right shape, but bounded and duplicated.** `linearizable`
(`history.rs`) splits batches per record, treats `Unavailable` mutations as optional and
unbounded, matches reads against a lagging committed snapshot, and memoizes. It asserts fewer than
64 per-record calls (`u64` masks). The shipped simulation already records contract histories
against the real `Writer` and checks them (`src/stream/keeper/simulation/mod.rs:126-191`), and
`conformance/tests.rs` has 31 negative controls (`controls!`).

**F10. Guarantees the contract gives that RTDB never relies on** (kept only where they are free):
- identical retry *across* epochs (the model returns `Conflict`: committed `(epoch, bytes)` must
  match). RTDB never re-sends after takeover: "A retry after takeover is answered from the
  idempotency index, never re-sent" (RTDB §4.2, G4 row). Keep; costs nothing.
- `Conflict` on an empty batch: RTDB never sends one. Keep (totality).
- `Full { floor }` payload, `TooLarge { max }` payload: never read (F8).
- `History::consistency`: 0 sites (GL §4 #13). Not a contract item.

**F11. RTDB needs the contract under-specifies:** writer confirmation (F2), cold-writer head after
writer loss (F2), floor + head + retained bytes in one view (F2), the per-stream quota (RTDB carries
a guessed `stream_quota_bytes` in its binding, `journal-logkeeper/src/lib.rs` `with_quota`), an exact
final cut (F6), terminal detection while tailing (W5 replay of a closed predecessor), definite
`Unauthorized` (F5), and restart fencing (F3).

---

## 1. Guarantees this boundary delivers, and assumptions

The contract is the **consumer-observable projection** of the kernel. It is stated over
*histories of calls* by *sessions* against a *sequential specification*, with no keepers,
quorums, keys or clocks.

| G | What the contract states | Notes |
| --- | --- | --- |
| G1 | One committed record sequence per stream; positions never rewritten, rewound or reused; links invisible (A1). | As the sequential `log`, which only grows. |
| G2 | Seal by session `(identity, proposal)`; fence lower epochs and other sessions at the same epoch; `Fenced` definite; same-session reseal idempotent. | F3 fixed: the session, not the identity. |
| G3 | Conditional append; `Ok(last)` / definite refusal / `Unavailable` = any prefix; identical retry; `Conflict` on divergence. | F4 fixed. |
| G5 | `head(mode) -> View`, both modes; `read` returns committed slices only; `Trimmed` only below an observed floor. | F2 fixed: in the trait. |
| G6 | Floor monotone; only the sealed session trims; `through <= head`; trim never `Full`. | |
| G7 | `StreamId = H(genesis)`; idempotent `create`; IDs never reused. | Keyed IDs leave (OD-7). |
| G8 | `end(stream, epoch, size)` conditional on `size == head`; after it no record; `create` → `Ended`. | Replaces `delete` (OD-4, OD-A2, OD-A3). |
| G9 | A session without write authority changes nothing and gets the definite `Unauthorized`. | F5 fixed. |
| G13 (part) | `Unavailable` is always a permitted reply; `read` long-poll: waits only while `from > head` and the stream is not ended, wakes on commit, never returns before `wait`. `head(Acknowledged)` never requires the writer. | Liveness itself stays in TLC (GL §3). |

**Not delivered here** (stated in the contract docs as premises that other boundaries prove):
G4 (durability; boundary 4), G10–G11 (`journal-history`), G12 (stamp service), G14 (repair).

**Assumptions.** Only A-writers (identity comes from the authenticated transport, one session per
handle) and A-crypto for G7's hash. Safety laws use no timing. The refinement theorem (§3.4) adds
the kernel's A-crash, A-store, A-loss(f) through the kernel's G1/G2/G4 lemmas, which it imports.

---

## 2. The minimal kernel at this boundary

### 2.1 Values

```rust
pub struct StreamId(pub u128);           // u128(SHA-256(genesis)[0..16])
pub struct Lsn(pub u64);                 // first record 1; empty head 0
pub struct Epoch(pub u64);
pub struct Genesis(Bytes);               // opaque; equality is byte equality (keyed forms leave, OD-7)
pub struct Identity(Bytes);              // transport-authenticated URI SAN
pub enum Freshness { Linearizable, Acknowledged }

/// One linearization point's view of a stream (OD-5, OD-C1).
pub struct View {
    pub head: Lsn,                       // last committed LSN
    pub floor: Lsn,                      // first retained LSN, 1 ..= head + 1
    pub end: Option<Lsn>,                // Some(size) once End committed
    pub epoch: Epoch,                    // highest sealed epoch (0 if none)
    pub writer: bool,                    // this handle's session holds `epoch` (exact in Linearizable)
    pub retained_bytes: u64,             // Σ payload bytes of committed records in floor..=head (OD-C6)
    pub quota: u64,                      // the stream's byte quota (OD-9 b, OD-C6)
}

pub struct Page { pub floor: Lsn, pub head: Lsn, pub end: Option<Lsn>, pub records: Vec<(Lsn, Bytes)> }

pub enum JournalError {
    Fenced { current: Epoch },           // definite
    Conflict { head: Lsn },              // definite: wrong position, divergent bytes, empty batch, end size ≠ head
    Trimmed { floor: Lsn },              // definite
    TooLarge { max: usize },             // definite
    Full,                                // definite (payload dropped: 0 readers, F8; OD-C7)
    Unauthorized,                        // definite (new, F5, OD-C3)
    NotFound,                            // definite
    Ended { size: Lsn },                 // definite (replaces Deleted, OD-C4)
    Unavailable,                         // outcome unknown: any prefix of a mutation may commit, later
    Corrupted,                           // served data failed verification
}
```

### 2.2 Primitives (the trait: still seven verbs)

```rust
pub trait Journal: Send + Sync {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;
    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<View>>;          // was Lsn (OD-C8)
    fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>) -> BoxFuture<'_, Result<Lsn>>;
    fn read(&self, stream: StreamId, from: Lsn, max: usize, wait: Duration) -> BoxFuture<'_, Result<Page>>;
    fn head(&self, stream: StreamId, mode: Freshness) -> BoxFuture<'_, Result<View>>;      // was Lsn (OD-5)
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>>; // replaces delete (OD-4)
}
```

A **handle is a session**. `MemoryJournal::handle(identity)` and `FileJournal::handle(identity)` mint
a fresh proposal per handle; `Writer::new` already does (`uuid` per instance). A second handle with
the same identity is a restarted process (OD-C2). `MemoryJournal::reader(identity)` mints a session
without write authority (G9 testable in the reference).

The consumer patterns, all expressed with these verbs (these become directed conformance checks,
§5.3):
- **Takeover** (RTDB §4.2): `head(Lin)`, `seal(e)` → `View{head: h}`, apply through `h`, `append(e, h+1, [Lease])`.
- **Writer confirmation** (`confirm_writer_head`): `head(Lin)` with `view.writer && view.epoch == e`.
- **Cold takeover after writer loss** (`published_prefix` fallback): `head(Acknowledged)`.
- **Activation compare-and-append** (RTDB §4.6): `seal(e)` → `h` unchanged → `append(e, h+1, …)`.
- **Commissioning race** (`db/src/journal.rs` `commission`): two sessions `seal(1)`; the loser is `Fenced`.
- **Lossless source cut** (`close_at`, OD-A3): `seal(e)` → check `View{head, floor}` → `end(e, head)`;
  an exact retry is `Ok`, a mismatch is `Conflict`/`Ended{size}`.
- **Abandon / retire** (F6 callers): `create` (or `NotFound`), `seal(current+1)` learned from
  `Fenced{current}`, `head(Lin)` → `end(e, head)` → `trim(e, head)`. "Deleted" is observed as
  `View{end: Some(z), floor: z+1}`; `create` of that genesis returns `Ended`.
- **Checkpoint install** (RTDB §4.3, OD-6): `trim(e, T)`; a cold reader takes `View{floor}` and
  reads forward from `floor` (`find_base`, already in RTDB).

### 2.3 Sequential specification (one state machine, total)

Per stream:

```
State  = Absent | Live { sealed: Option<(Epoch, Session)>, log: Vec<(Epoch, Bytes)>, floor: Lsn, end: Option<Lsn>, quota: u64 }
Session = { identity, proposal, may_write: bool }
```

`log` keeps every committed record forever (index `i` is LSN `i+1`); trimming only moves
`floor`. Positions are never rewritten by construction. Implementations may drop bytes below the
floor; the abstraction does not.

Each call `(session, op)` on state `s` has a set `refusals(s, session, op)` of permitted definite
errors and, when that set is empty, exactly one success `(value, s')`. **No precedence among
refusals** (OD-C5): any member of the set is a correct reply. This lets the `Writer` refuse
`TooLarge` locally before touching keepers, and lets keepers check in any order, while every
definite refusal still means `s' = s`.

| Op | Refusal conditions (each independently permitted) | Success |
| --- | --- | --- |
| `create(g)` | `Ended{z}` if ended | `Absent → Live{floor 1, quota}`; returns `H(g)`; idempotent |
| `seal(e)` | `NotFound`; `Unauthorized` if `!may_write`; `Fenced{cur}` if `sealed = (cur, p)` with `e < cur` or `e = cur ∧ p ≠ session` | `sealed := (e, session)`; returns `view(s')` (allowed after `end`, OD-A2) |
| `append(e, at, rs)` | `NotFound`; `Unauthorized`; `Fenced{cur}` unless `sealed = (e, session)`; `Ended{z}`; `Conflict{head}` if `rs = []`, `at > head+1`, or retained overlap ≠ `(e, rs[i])`; `Trimmed{floor}` if `at < floor`; `TooLarge{max}` if a record > `record_max`, or `len > 4096`, or `len > 1 ∧ Σ > batch_bytes` (F4); `Full` if `retained_bytes + added > quota` | append the non-overlapping suffix; returns `at + len - 1` |
| `trim(e, t)` | `NotFound`; `Unauthorized`; `Fenced`; `Conflict{head}` if `t > head` | `floor := max(floor, t+1)`; never `Full` |
| `end(e, z)` | `NotFound`; `Unauthorized`; `Fenced`; `Ended{z'}` if ended at `z' ≠ z`; `Conflict{head}` if not ended and `z ≠ head` | `end := Some(z)` (idempotent if already `Some(z)`) |
| `head(mode)` | `NotFound` | returns `view(s)` (concurrent relation in §3.2 for `Acknowledged`) |
| `read(from, max, wait)` | `NotFound`; `Trimmed{f}` with `from < f ≤ floor` (f an observed floor) | a committed snapshot page (§3.2) |

`Unavailable` is permitted for every op at every state; for a mutation it may take effect on any
prefix, at any later point (history level, §3.2). `Corrupted` is permitted only where served
bytes failed verification and is excluded from the spec's success paths (it is a `journal-history`
concern; the contract states it as "never returned on verified data").

### 2.4 Deleted, merged, moved out (contract boundary)

| What | Where | Verdict |
| --- | --- | --- |
| `delete(stream)` without epoch; `Mutation::Delete`; `Stream::Deleted`; `JournalError::Deleted` | `contract/src/lib.rs`, `state.rs`, `file.rs` opcode 4, `history.rs` `Op::Delete` | **Fold into `end`** + `trim` (OD-4, OD-C4). `Deleted` → `Ended{size}`. |
| `KeyedGenesis`, `StreamKey`, `Genesis::{from_opening, from_namespace_opening, keyed, binding_bytes}`, `key.rs` (124 lines) | `contract/src/key.rs`, `lib.rs` | **Move out** (OD-7). `Genesis` equality and hash become byte equality. |
| Sequential logic duplicated in `State::decide/apply` and `Model::step/matches` | `contract/src/state.rs`, `conformance/history.rs` | **Merge** into one `contract/src/spec.rs`, Verus-linked to the Lean spec (§4). |
| `trim` with `through == u64::MAX` → `Unavailable` | `state.rs` `Mutation::Trim` | **Delete** (artifact; the spec domain is `t <= head`). |
| `Writer::{confirm_writer_head, observed_head, published_prefix}`, `ObservedHead` | `src/stream/writer/mod.rs:56-62`, `head.rs` | **Fold** into `head(mode) -> View` (OD-5). |
| `Writer::{trim_with_bookmark, mark_replay}`, `ReplayBookmark`, bookmark in `ObservedHead` | `writer/mod.rs:469`, `wire.rs` | **Delete** (OD-6): RTDB already has `find_base` (`db/src/replay.rs`). |
| `Writer::close_at`, `CloseSelection` | `writer/mod.rs:85-101`, `journal-history` | **Fold** into `seal` + conditional `end` (OD-A3). |
| `SealPolicy`, `with_seal_policy` | `writer/mod.rs:65-68`, `keeper/mod.rs:70` | **Delete** (GL §4 #12). |
| RTDB binding `stream_quota_bytes` | `journal-logkeeper/src/lib.rs` `with_quota`; RTDB §4.3 | **Move** into `View.quota` (OD-9 b). RTDB change. |
| RTDB adapter extras `retained_prefix`, `published_prefix`, `confirm_writer_head`, `mark_replay`, `trim_with_checkpoint`, `verified_failure_domains`, `RetainedPrefix` | `journal-logkeeper/src/lib.rs` | **Fold** into contract verbs (RTDB change, not in this repo). |
| `Kernel.lean`; the `Kernel.Step` part of `JournalRefinement.lean` | `verification/lean/Logkeeper/` | **Retire** (GL §4 #25). `Majority` lemmas move to the kernel quorum file. |
| Verus laws `delete_is_terminal`, `create_cannot_reuse_a_stream_id` | `verification/verus/stream_keeper/laws.rs` | **Restate** as `end_is_terminal_for_records`, `ended_genesis_refuses_create` (boundary 1/3 own the keeper side). |

---

## 3. Core laws (Lean-ready) and the Lean model

### 3.1 Lean model structure

New namespace `Logkeeper.Contract`, under `verification/lean/Logkeeper/Contract/`:

| File | Contents |
| --- | --- |
| `Spec.lean` | `Lsn`, `Epoch`, `Session`, `Op`, `Value`, `Error`, `Limits`, `Live`, `State`, `refusals`, `success`, `view`, `Allowed` (relational step), `pageOK`, `ackHeadOK`. All `def`s computable (`Bytes := List UInt8`). |
| `Laws.lean` | §3.3 sequential laws S1–S14, each with a `#guard`/`example` witness of a non-vacuous hypothesis. |
| `History.lean` | `Call`, `History`, per-record split, `Linearizable` (§3.2), lemmas H1–H5. |
| `Check.lean` | Executable `check : Limits → List Call → Bool` (port of `history.rs` search with memo), `check_sound`, `check_complete`; `lake exe contract-check` reads JSON histories. |
| `Refinement.lean` | α from the kernel's committed state; `writer_refines_contract` (§3.4). Imports the kernel model owned by boundary 1, not `Kernel.lean`. |
| `Witness.lean` | The three unit histories in `history.rs` `mod tests` and the 31+ control histories as `#guard` positives/negatives. |

Existing Lean, by verdict:
- **Keep, feed the refinement:** `StreamHead.lean` (`head_linearizable`, `cut_in_window`: the
  head LP), `StreamRead.lean` (`selected_page_origin`, `read_continuation`: the read snapshot),
  `StreamWriter.lean` (`Origins`, `issued_origins`: no invented record), `StreamAsync.lean`
  (publication steps), `PrefixAgreement.lean`, `DurableAcceptor.lean`.
- **Restate generic in `n`:** `StreamJournal.lean` (`abbrev KeeperId := Fin 3` at line 10) —
  owned by boundaries 1/4; this boundary only consumes its committed-prefix definition.
- **Retire:** `Kernel.lean` (whole file), `JournalRefinement.lean` lines 133–236 (`Journal`,
  `Step`, `Trace` over `Kernel.State`); keep lines 1–131 (`Majority`, `majorities_overlap`,
  `durable_fence_excludes_stale_majority`, `distinct_zone_configuration_has_majority_after_loss`)
  as `Logkeeper/Kernel/Quorum.lean`, generic `n`. `StreamReplacement.lean` and the
  `StreamTrace.lean` import (GL §4 #24).

### 3.2 Definitions the laws use

```lean
namespace Logkeeper.Contract
abbrev Lsn := Nat
abbrev Epoch := Nat
abbrev Bytes := List UInt8
structure Session where identity : Nat; proposal : Nat; mayWrite : Bool deriving DecidableEq
inductive Freshness | linearizable | acknowledged
inductive Op
  | create (g : Bytes) | seal (e : Epoch) | append (e : Epoch) (at : Lsn) (rs : List Bytes)
  | read (fr : Lsn) (max : Nat) | head (m : Freshness) | trim (e : Epoch) (t : Lsn) | «end» (e : Epoch) (z : Lsn)
structure Live where
  sealed : Option (Epoch × Session)
  log    : List (Epoch × Bytes)        -- LSN i+1 at index i
  floor  : Lsn                         -- invariant 1 ≤ floor ≤ log.length + 1
  ended  : Option Lsn
  quota  : Nat
inductive State | absent | live (l : Live)
structure Limits where recordMax : Nat; batchRecords : Nat := 4096; batchBytes : Nat
def Live.head (l : Live) : Lsn := l.log.length
def Live.retained (l : Live) : Nat := ((l.log.drop (l.floor - 1)).map (·.2.length)).sum
def view (l : Live) (σ : Session) : View := ⟨l.head, l.floor, l.ended, (l.sealed.map (·.1)).getD 0,
  l.sealed.any (·.2 == σ), l.retained, l.quota⟩
def refusals (L : Limits) (σ : Session) : Op → State → List Error
def success  (L : Limits) (σ : Session) : Op → State → Option (Value × State)  -- some iff refusals = []
inductive Allowed (L) (σ) (op) : State → Reply → State → Prop
  | ok   : refusals L σ op s = [] → success L σ op s = some (v, s') → Allowed .. s (.ok v) s'
  | err  : x ∈ refusals L σ op s → Allowed .. s (.err x) s
```

**History level** (`History.lean`), generalizing `history.rs::linearizable`:
- A `Call` has `session`, `op`, `inv`, `res : Option Nat` (none = crashed/`Unavailable`), `reply`.
- A batch append with reply `Ok` or `Unavailable` splits into one call per record, chained in
  order (`per_record`); a refused batch stays whole.
- `Linearizable L h` iff there is a sequence of states and a total order of a *subset* of the
  split calls such that:
  1. every call with a non-`Unavailable` reply is placed; an `Unavailable` mutation call may be
     placed (its effect) or omitted, and its placement is not bounded by its response;
  2. if `c₁.res < c₂.inv` and `c₁` is not `Unavailable`, `c₁` precedes `c₂`;
  3. each placed mutation satisfies `Allowed` with its reply (an `Unavailable` placement uses the
     success branch);
  4. reads and heads are matched, not stepped:
     - `pageOK s fr max page`: `page.head ≤ head s`, `page.floor ≤ s.floor`, `page.floor ≤ fr`,
       `1 ≤ page.floor ≤ page.head + 1`, `page.end ∈ {none, s.ended}` with `page.end = some z →
       z = page.head`, and `page.records = slice s.log fr (min (fr+max-1) page.head)`;
       `Trimmed{f}` iff `fr < f ≤ s.floor`;
     - `head linearizable`: the reply equals `view s σ` at its point (so `writer` is exact);
     - `head acknowledged` (`ackHeadOK`): `ackedBefore h c ≤ v.head ≤ head s`, `v.floor ≤ s.floor`,
       `v.end` as for pages, `retained_bytes`/`quota` exact for `v.floor..=v.head`; `writer` and
       `epoch` advisory. `ackedBefore h c` is the greatest `last` of an `Ok` append whose response
       precedes `c.inv`.

### 3.3 Laws

Sequential (`Laws.lean`), each over `Allowed L σ op s r s'` with `Reachable s`:

- **S1 `log_extends`**: `s.log <+: s'.log` (prefix). Positions are never rewritten. (G1)
- **S2 `floor_monotone`**: `s.floor ≤ s'.floor ∧ s'.floor ≤ s'.head + 1`. (G6)
- **S3 `refusal_is_definite`**: `r = .err x → x ≠ .unavailable → s' = s`. (G3, G2.5)
- **S4 `append_ok_exact`**: `op = append e at rs → r = .ok (.pos last) →
  last = at + rs.length - 1 ∧ ∀ i < rs.length, s'.log[at - 1 + i]? = some (e, rs[i])`. (G3)
- **S5 `append_retry_idempotent`**: if `Allowed σ (append e at rs) s (.ok v) s'` then
  `Allowed σ (append e at rs) s' (.ok v) s'`; and from any `s₀ →append-prefix→ s₁`, the identical call
  completes to the same `last`. (G3, A3)
- **S6 `divergence_conflicts`**: a committed `(e', b') ≠ (e, rs[i])` at an overlapped position ⇒
  `Conflict ∈ refusals` and no success. (G3)
- **S7 `conditional_append`**: success only if `at ≤ head + 1` and the overlap matches; new records
  start at `head + 1`. (G3)
- **S8 `mutations_need_the_seal`**: `success` of `append/trim/end` ⇒ `s.sealed = some (e, σ)`. (G2.3)
- **S9 `seal_fences`**: after `Allowed σ (seal e) s (.ok _) s'`, for every `σ' ≠ σ`, `e' ≤ e`:
  `Fenced e ∈ refusals σ' (seal e') s'`, and for every `(e', σ') ≠ (e, σ)` every mutation of `σ'`
  under `e'` is refused. (G2.2, G2.4 — the session, not the identity)
- **S10 `reseal_idempotent`**: `s.sealed = some (e, σ) → Allowed σ (seal e) s (.ok (view s σ)) s`. (G2)
- **S11 `trim_bounded_and_spaceless`**: success of `trim e t` ⇒ `t ≤ head`; `Full ∉ refusals (trim …)`. (G6)
- **S12 `end_terminal`**: `s.ended = some z →` for every append, `success = none` and
  `Ended z ∈ refusals`; `create g` returns `Ended z`; `end e z` is idempotent; `seal` and `trim`
  remain permitted (OD-A2). Also `end e z` succeeds only if `z = head`. (G8)
- **S13 `unauthorized_changes_nothing`**: `σ.mayWrite = false →` every success of a mutation is
  `none`, and `Unauthorized ∈ refusals`. (G9)
- **S14 `identity_is_content`**: `create g` returns `H g`; `create g` twice is the same state. (G7)
- **S15 `quota_exact`**: `Full ∈ refusals (append …) ↔ s.retained + added > s.quota`, and
  `(view s σ).retained_bytes = s.retained`. (OD-9 b)

History level (`History.lean`):
- **H1 `unavailable_batch_commits_a_prefix`**: in every linearization, the placed records of one
  `Unavailable` batch are a prefix of it. (G3)
- **H2 `acked_records_are_read_exactly`**: if an append replied `Ok(last)` before a read's
  invocation and the read returned a page covering `x ≤ last`, the page's record at `x` is the
  appended one. (G1, R-G3; RTDB §4.5 "Exactness")
- **H3 `seal_covers_acks`**: a `seal` that replies `View{head: h}` has `h ≥ last` of every `Ok`
  append that replied before the seal's invocation. (G2.1)
- **H4 `linearizable_head_monotone`**: two `head(Linearizable)` calls ordered in real time return
  non-decreasing `(head, floor, epoch)`. (G5)
- **H5 `fenced_is_forever`**: a call replying `Fenced` is never placed (contrast `Unavailable`). (G2.5)
- **C1 `check_sound`**: `check L h = true → Linearizable L h`.
- **C2 `check_complete`**: `Linearizable L h → check L h = true`. (Completeness is what makes every
  negative control meaningful.)

### 3.4 The refinement plan: writer-observable behaviour ⊆ contract

Statement (`Refinement.lean`):

```lean
theorem writer_refines_contract {run : Kernel.Run} (reached : Kernel.Reachable run) :
    Contract.Linearizable run.limits (observe run)
```

where `observe` projects a kernel run (keepers, proposer machines, `Writer` sessions, network) onto
the invocation/response events of `Writer` calls, and `Kernel` is the boundary-1 model (generic
`n`). Plan:

1. **Abstraction α : Kernel.State → Contract.State (per stream).** `log` := the records of the
   committed entry sequence `C(s)` (G1), links stripped (A1); each record's epoch derived from the
   committed `Seal` intervals (TJ §3.1, GL §4 #17); `floor` := highest committed trim + 1;
   `sealed` := the `(epoch, proposal)` holding a majority promise of the governing ensemble;
   `ended` := the committed `End` link's size; `quota` := the genesis quota.
2. **Linearization points**, each a kernel transition:
   - `seal`: the step at which the `(f+1)`-th promise for `(e, p)` becomes durable (boundary 1 L4).
   - `append`, record `x`: the step at which `x` becomes durable on a majority of its governing
     ensemble with `x-1` already committed (G1, G4). This is per record: the history's batch
     split is exactly this.
   - `trim`, `end`: the majority-durable step of the trim / `End` link.
   - `head(Linearizable)`: the quorum sample instant (`StreamHead.cut_in_window`,
     `head_linearizable`) plus the promise check (`confirm_writer_head`'s sampling).
   - `head(Acknowledged)`, `read`: no LP; matched by `ackHeadOK` / `pageOK` against α at the
     response, using `StreamRead.selected_page_origin` (page is a committed prefix of one keeper)
     and G1 (that prefix is a prefix of `C(s)`).
3. **Obligations.**
   - **R1 α-step**: every kernel transition is a stutter of α or exactly one `Contract.success`
     step of a pending or crashed call (no invented record: `StreamWriter.issued_origins`).
   - **R2 reply soundness**: each reply the `Writer` returns is `Allowed` at its LP. The decision
     functions that produce replies are already Verus-proved and linked (`covers`,
     `acknowledged`, `head_quorum` in `verification/link/specs.json`); add the reply-mapping
     function (§4.2 `contract_outcome`).
   - **R3 definiteness**: a definite refusal leaves no keeper able to commit the call
     (`stream_proposer` `Fenced` report, FI C6; and the new `Unauthorized`, `Ended`).
   - **R4 `Unavailable`**: whatever later commits is a prefix of the call
     (`stream_append_batch` laws `complete_batch_agrees_at_every_submitted_position`).
4. **Proof form.** Forward simulation with LPs inside the call window for every non-`Unavailable`
   reply, and an unbounded LP for `Unavailable` (the history definition already allows it). No
   prophecy variables are needed because `Unavailable` calls are never constrained after the fact.

Until step 4 lands, the same statement is **checked** on every simulation history (§5.1).

---

## 4. Rust shape, Verus, and the link

### 4.1 The verified kernel (pure) and the thin shell

`contract/src/spec.rs` (new, `no_std`-shaped, no async, no I/O):

```rust
pub struct Session { pub identity: Identity, pub proposal: u128, pub may_write: bool }
pub enum Op { Create(Genesis), Seal(Epoch), Append(Epoch, Lsn, Vec<Bytes>), Read(Lsn, usize),
              Head(Freshness), Trim(Epoch, Lsn), End(Epoch, Lsn) }
pub struct Live { sealed: Option<(Epoch, Session)>, records: VecDeque<(Epoch, Bytes)>,
                  floor: Lsn, head: Lsn, end: Option<Lsn>, retained_bytes: u64, quota: u64 }
pub enum Spec { Absent, Live(Live) }

/// Every permitted definite refusal (unordered) and, iff there is none, the success.
pub fn decide(spec: &Spec, limits: &Limits, session: &Session, op: &Op) -> Decision;
pub struct Decision { pub refusals: RefusalSet, pub success: Option<(Value, Delta)> }
pub fn apply(spec: &mut Spec, delta: Delta);
pub fn view(spec: &Spec, session: &Session) -> Option<View>;
pub fn page_ok(spec: &Spec, from: Lsn, max: usize, page: &Page) -> bool;          // §3.2 pageOK
pub fn ack_head_ok(spec: &Spec, acked_before: Lsn, view: &View) -> bool;           // §3.2 ackHeadOK
```

`Delta` is the minimal change (`Created`, `Sealed`, `Appended { from, records }`, `Floor(Lsn)`,
`Ended(Lsn)`), so the file journal persists `Delta`, not the request.

Users of `spec.rs`:
- **Reference journals** (`reference.rs`, `file.rs`): the shell is a mutex, optional storage
  `persist(delta)`, reader wakers, and deterministic refusal choice (`refusals.first()`). No
  contract logic remains in `state.rs`; it shrinks to the per-stream map and limits.
- **Checker** (`conformance/history.rs`): `Model` is deleted; `Search` calls `decide`/`apply`,
  `page_ok`, `ack_head_ok`. The mask becomes `u128` or a bitset (F9).
- **Writer** (`src/stream/writer`): does not run `spec.rs`; it refines it (§3.4). Its contract
  boundary logic becomes one pure function:

```rust
// src/stream/proposer/outcome.rs (new; today map_refusal/refusal in proposer/mod.rs:223-260)
pub fn contract_outcome(replies: &[KeeperReply], quorum: usize) -> Result<Value, JournalError>;
```

  with `Unauthorized` and `Ended` definite (F5) and `Fenced` only when no keeper may hold the call.

### 4.2 Verus laws

New area `verification/verus/contract_spec/` (`laws.rs`, `proof.rs`, `area.json`, `README.md`),
including `contract/src/spec.rs` as `production`:

| Verus law (on `decide`/`apply`) | Lean law |
| --- | --- |
| `apply_extends_records`, `apply_floor_monotone` | S1, S2 |
| `refused_has_no_success`, `success_iff_no_refusal` | S3 |
| `append_success_positions`, `append_retry_idempotent`, `overlap_divergence_refused` | S4, S5, S6 |
| `mutation_requires_exact_session`, `seal_fences_other_sessions`, `reseal_same_session_is_identity` | S8, S9, S10 |
| `trim_never_full`, `trim_bounded_by_head` | S11 |
| `end_conditional_on_head`, `ended_refuses_records`, `ended_refuses_create` | S12 |
| `reader_session_never_succeeds` | S13 |
| `retained_bytes_is_sum`, `full_iff_over_quota`, `lone_record_ignores_batch_bytes` | S15, F4 |

Extend `stream_proposer` with `contract_outcome`: `unauthorized_is_definite`,
`ended_requires_a_committed_end`, `fenced_only_when_no_keeper_may_hold` (restating FI C6 at the
contract boundary).

### 4.3 Verus-to-Lean link

Add to `verification/link/specs.json` a `contract_spec` area for `contract/src/spec.rs`:

| Rust spec fn | Lean definition |
| --- | --- |
| `spec_refusals` | `Logkeeper.Contract.refusals` |
| `spec_success` | `Logkeeper.Contract.success` |
| `spec_view` | `Logkeeper.Contract.view` |
| `spec_page_ok` | `Logkeeper.Contract.pageOK` |
| `spec_ack_head_ok` | `Logkeeper.Contract.ackHeadOK` |
| `spec_retained` | `Logkeeper.Contract.Live.retained` |
| `contract_outcome` (proposer) | `Logkeeper.Contract.Refinement.outcome` |

Each needs `link_<name>` in `Equivalences.lean` and, in `controls.json`, one Verus-side flip
(e.g. `owner == identity` instead of `session == session`) and one Lean-side change (e.g. drop
the `len > 1` guard) that must fail at the named equivalence. Representation: `Session` projects
to `(Nat, Nat, Bool)` in `mappings.py`/`Bridge.lean`; `Bytes` as `List UInt8` (existing rule).

Result: Lean `Contract.Spec` is the single source. The Rust `spec.rs` is proved equal to it; the
reference journals and the checker run `spec.rs`; the Lean checker independently re-checks traces;
the `Writer` is proved (step 4) and checked (always) against it.

---

## 5. Evidence besides proofs

### 5.1 Trace replay through the Lean checker
- Every `History::check` (conformance seeds) and every simulation `check(seed)`
  (`keeper/simulation/mod.rs:186`) writes its calls as JSON when `LK_CONTRACT_TRACES=dir` is set.
- `verification/lean/run_contract_traces.py` runs `lake exe contract-check` on each and requires
  the same verdict as Rust's `linearizable`. Disagreement in either direction fails CI.
- The simulation's `external_seal` (repairer seals recorded as `Unavailable`) becomes a seal by the
  repairer's own session, so G2.4 is checked with real proposals.

### 5.2 Trace mutation controls (must be rejected by the Lean checker on every trace where they apply)
1. change one byte of one page record; 2. raise a page or `head` above any committed head;
3. turn a stale append's `Fenced` into `Ok`; 4. turn a fresh session's reseal `Fenced` into `Ok`
(G2.4); 5. swap two non-overlapping `Ok` appends' responses so real-time order breaks;
6. drop the middle record of a placed `Unavailable` batch (H1); 7. make a reader session's append
`Ok` (G9); 8. append `Ok` after `end`; 9. `Trimmed{f}` with `f` above every floor;
10. `head(Acknowledged)` below an earlier ack (H2/G5); 11. `View.writer = true` for a fenced
session in `Linearizable`; 12. `retained_bytes` off by one.

### 5.3 Conformance suite (consumer-first)
Keep the 31 controls (`conformance/tests.rs`). Add directed checks and a `Fault` for each:

| New check | Fault that must fail it | G / RTDB source |
| --- | --- | --- |
| `restarted session is fenced` (two handles, same identity) | `ResealByIdentity` | G2.4; RTDB §4.2 Failures |
| `commissioning race` | `BothSealersWin` | G2; `db/src/journal.rs` `commission` |
| `reader cannot mutate` (`reader(identity)`) | `ReaderMutates`, `UnauthorizedAsUnavailable` | G9; RTDB §4.4 |
| `writer confirmation` (`head(Lin).writer`) | `StaleWriterConfirmed` | G5; `read_fence.rs:30` |
| `cold head after writer loss` (`head(Ack)`) | `AckHeadBelowAck` | G5; `application.rs:302` |
| `lossless close` (`seal`→`end(h)`; retry; mismatch) | `EndIgnoresHead`, `AppendAfterEnd` | G8; `recovery.rs:1275` |
| `abandon` (`create`→`seal`→`end(0)`; `create`→`Ended`) | `RecreateEnded` | G7/G8; RTDB §4.4 Abandon |
| `retained view` (`floor`, `retained_bytes`, `quota`) | `WrongRetainedBytes` | OD-9; `multi.rs:321` |
| `ended read does not wait` | `PollPastEnd` | G8/G13; W5 |
| `lone record above batch bytes` | `LoneRecordByteLimit` | F4; TJ §6.1 |

Fixtures: conformance `LIMITS` get `max_append_bytes < max_record_bytes` so F4 is observable, and a
fourth handle (same identity as client 1).

### 5.4 Lean witnesses
`Witness.lean` replays the three hand histories in `history.rs` `mod tests` and one positive and
one negative history per §5.3 row with `#guard (check L h)` / `#guard !(check L h)`, so a vacuous
`check` cannot pass.

---

## 6. Implementation steps (ordered; file ownership; acceptance gate)

| # | Step | Files (owner = this boundary unless noted) | Gate |
| --- | --- | --- | --- |
| 1 | Lean contract spec and sequential laws | new `verification/lean/Logkeeper/Contract/{Spec,Laws}.lean`; `verification/lean/Logkeeper.lean` (import) | `lake build`; S1–S15 proved; `#print axioms` standard only; one witness per law |
| 2 | Lean histories, checker, soundness and completeness | new `Contract/{History,Check,Witness}.lean`; `verification/lean/lakefile.toml` (`contract-check` exe) | C1, C2, H1–H5 proved; `Witness.lean` guards pass; the 3 `history.rs` unit histories give the same verdicts |
| 3 | One Rust spec | new `contract/src/spec.rs`; shrink `contract/src/state.rs`; replace `Model` in `contract/src/conformance/history.rs`; widen the mask | `cargo test -p journal-contract` green; all 31 existing controls still fail at their checks |
| 4 | Contract API cutover | `contract/src/lib.rs` (`View`, `Freshness`, `end`, `Ended`, `Unauthorized`, `Full` without payload, session handles, `reader`); delete `contract/src/key.rs`; `contract/src/reference.rs`; `contract/src/file.rs` (persist `Delta`; no compatibility, hard cutover); `contract/README.md` | conformance green on both references; every §5.3 fault fails exactly its named check |
| 5 | Verus area and link | new `verification/verus/contract_spec/*`; `verification/link/{specs.json,Equivalences.lean,controls.json,mappings.py,Bridge.lean,inventory.md}` | `verus/run.py contract_spec` green with all controls; `link/run.py` green; each new control fails at its named equivalence |
| 6 | Writer conforms | `src/stream/writer/{mod.rs,head.rs,read.rs}` (`head(mode)`, `seal -> View`, `end`); new `src/stream/proposer/outcome.rs` (from `proposer/mod.rs:223-260`); delete `ObservedHead`, `confirm_writer_head`, `published_prefix`, `observed_head`, `trim_with_bookmark`, `mark_replay`, `SealPolicy`, `CloseSelection`. Wire `End` link and keeper rules are owned by boundaries 1/3 (coordinate). | Logkeeper conformance test over a cluster green, including the 4-handle fixture; `stream_proposer` Verus area green with the new `contract_outcome` laws |
| 7 | Trace export and Lean replay | `src/stream/keeper/simulation/mod.rs` (JSON export, repairer session); `contract/src/conformance/history.rs` (export); new `verification/lean/run_contract_traces.py`; CI `proofs` job (TJ §12.5) | every seed accepted by Lean and Rust identically; each §5.2 mutator rejected on every trace where it applies |
| 8 | Refinement proof | new `Contract/Refinement.lean` over boundary 1's kernel model | `writer_refines_contract` with no `sorry`; FI gains rows K-contract-1…3 |
| 9 | Retire and document | delete `verification/lean/Logkeeper/Kernel.lean`; split `JournalRefinement.lean` (keep quorum lemmas as `Kernel/Quorum.lean`); update `verification/formal-inventory.md` (contract rows; 8 Verus areas → 9); rewrite TJ §10.1 and §6.1 | `lake build` green; FI and TJ cite the Lean names |
| 10 | RTDB handoff (RTDB repo, separate task, not this boundary's files) | `rust/crates/journal-logkeeper/src/lib.rs`, `db/src/journal.rs`, `db/src/replay.rs`, callers in F2/F6 | RTDB uses only the seven verbs + `journal-history`; `read_bookmarked_base` deleted; 83 `NODE_1_IDENTITY` handles audited for restart-at-same-epoch assumptions (F3) |

Order rationale: 1–2 make Lean the source before any Rust changes; 3 removes the duplicate spec
without changing behaviour; 4 is the consumer-visible cutover; 5 closes the Rust-Lean loop; 6–7
bring the shipped writer under the same oracle; 8 turns the check into a theorem.

---

## 7. Owner decisions

**OD-C1. The contract trait carries observation: `head(mode) -> View` (OD-5 at the contract level,
not only on `Writer`).**
- (a) Keep `head -> Lsn` in the contract; `View` only on `Writer`/RTDB adapter (today's split).
- (b) `head(stream, Freshness) -> View` in the trait; every reference journal serves it.
Recommend **(b)**. F2: otherwise RTDB's confirmation, cold-takeover, residence and checkpoint-base
paths never run against the reference it tests with.

**OD-C2. A handle is a session (strengthens the reference to G2.4; changes reference behaviour).**
- (a) Fence by identity (today's reference and model).
- (b) Fence by `(identity, proposal)`; each handle mints a proposal.
Recommend **(b)**. It is what TJ §10.1, the `Writer` and RTDB §4.2 already say. Risk: RTDB tests
that mint a second same-identity handle and expect a reseal to succeed will now get `Fenced`;
those tests encode behaviour production never had (F1, F3).

**OD-C3. `Unauthorized` becomes a definite contract error (changes the `JournalError` enum).**
- (a) Keep mapping to `Unavailable` (`proposer/mod.rs:238`).
- (b) Add `Unauthorized`, definite.
Recommend **(b)** (G9 + G3 definiteness; RTDB's reader-only attester).

**OD-C4. `end(stream, epoch, size)` replaces `delete`; `Deleted` becomes `Ended { size }`**
(OD-4 + OD-A2 + OD-A3 applied to the contract).
- (a) Keep epoch-free `delete`.
- (b) `end` conditional on `size == head`, under the caller's sealed session; deletion = `end` then
  `trim(size)`; `seal`/`trim` permitted after `end`; `create` of an ended genesis returns `Ended`.
Recommend **(b)**. It removes the "any writer identity ends a live stream" path (RTDB §4.4 "Trust
change"), and gives `close_at` its exact-cut retry semantics inside the contract. RTDB's three
operator callers become seal-then-end loops (F6).

**OD-C5. Refusals are a set, not a precedence order.**
- (a) Specify one precedence (today: implicit and different between `state.rs` and `Writer::append`).
- (b) Any applicable definite refusal is correct.
Recommend **(b)**. Every definite refusal commits nothing (S3), RTDB's handlers do not depend on
which one wins, and it frees local checks.

**OD-C6. `retained_bytes` and `quota` are normative `View` fields (OD-9 b at the contract).**
- (a) Advisory `retained_bytes`, quota in RTDB's binding (today).
- (b) Exact `Σ` of committed payload bytes in `floor..=head`, and the stream quota, in `View`.
Recommend **(b)**. Both are pure functions of contract state; RTDB's residence check
(`multi.rs:321-330`) and binding field go away.

**OD-C7. Drop unread error payloads.** `Full { floor }` → `Full` (0 readers). Keep
`TooLarge { max }` (diagnostic, cheap). Recommend yes; trivial either way.

**OD-C8. `seal` returns `View` instead of `Lsn`.** Activation and the lossless cut need the
sealed head *and* floor from the same point (RTDB §4.2, §4.6; OD-A3). Recommend yes.

**OD-C9. `Page` carries `end`, and a read on an ended stream never long-polls past the end.**
Recommend yes (W5 replay of a closed predecessor must know it is terminal).

**OD-C10. Where the executable spec lives.**
- (a) Hand-written Rust `spec.rs`, Verus-verified and linked to Lean (the repository's method).
- (b) Lean-compiled checker as the only oracle.
- (c) Both: `spec.rs` (linked) for reference journals and the in-process checker, and the Lean
  checker (`check_sound`/`check_complete`) as an independent trace oracle.
Recommend **(c)**.

**OD-C11. Lone-record byte limit.** Align the reference and model on TJ §6.1 (a lone record is
bounded only by `max_record_bytes`) rather than changing the `Writer`. Recommend yes (F4).

Decisions from GL this boundary depends on: OD-4, OD-5, OD-6, OD-7, OD-9; from boundary 1: OD-A2,
OD-A3.
