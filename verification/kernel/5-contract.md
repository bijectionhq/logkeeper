# Boundary 5: the contract as the top-level specification (converged)

2026-12-02. This file merges three independent drafts:
- `drafts/5-contract-minimal.md` (**M**);
- `drafts/5-contract-consumer.md` (**C**);
- `drafts/5-contract-proof.md` (**P**).

> **Revision note (2026-12-02).** Superseded in part by README revision 2: `View` drops `quota`, and `retained_bytes` is exact only for the holding session (U6(d)); `TooLarge`, `Conflict`, `Trimmed` and `Full` are decided by the `Holder` (X25); the eighth link lives in `kernel_outcome`. The §6 ownership column is superseded by README G.2/G.2b.

Snapshot: Logkeeper `origin/main` `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`).
Guarantee IDs G1–G14 and decisions OD-1…OD-10 are those of `verification/kernel/00-guarantees.md`
(**GL**). Takeover decisions OD-T* are those of `verification/kernel/2-takeover.md` (**B2**).
**TJ §n** is `verification/target-journal.md`, **FI** is `verification/formal-inventory.md`, and
**RTDB §n** is `origin/main:dev/doc/rtdb-multi-writer-driven.md` in the RTDB repository, which is
read-only. Every claim below was re-checked against those files. Section 0.3 lists the
corrections made to the drafts.

---

## 0. Summary

### 0.1 The design in one paragraph

`journal-contract` is the only interface that RTDB Multi programs against. It is also the only
place where "what the journal promises" can be stated without keepers, quorums, keys or clocks.
So the contract becomes the **top of the proof stack**. It has:
- **one** sequential specification, in Lean: `Logkeeper/Contract/Spec.lean`;
- **one** Rust copy, `contract/src/spec.rs`, whose decision functions Verus verifies and
  `verification/link` proves equal to the Lean definitions. Both reference journals and the
  conformance checker run it, so `state.rs` and the checker's `Model` are deleted;
- **one** linearizability definition, with an executable Lean checker that is proved sound and
  complete. The Rust checker must return the same verdict as the Lean checker on every recorded
  history;
- **one** refinement theorem. It states that the kernel laws (G1, G2, G3, G5, G6, G8, given as
  an interface by boundary 1) imply linearizability of every history the `Writer` can produce.

There are still seven verbs. Two change shape: `head(mode) -> View`, and `end` replaces
`delete`. Two errors change: `Deleted` becomes `Ended { size }`, and `Unauthorized` is added as
a definite refusal. The trait is split into `Reader` and `Journal: Reader`. A **handle is a
session**: each handle is one proposal, so a restarted process is fenced. Keyed geneses leave
the crate.

### 0.2 Drift found at this boundary (all verified at `521ad12d`)

| # | Finding | Evidence | Guarantee broken |
| --- | --- | --- | --- |
| D1 | **The reference journals and the checker fence by `Identity`, not by session.** A new handle with the same identity re-seals the same epoch with `Ok`. The `Writer` fences it, because it binds a per-instance `proposal: u128`. Conformance only re-seals through the *same* handle, so the gap is never tested. | `contract/src/state.rs:107-113`; `conformance/history.rs:376-383`; `src/stream/writer/mod.rs:104-107` (`Io::proposal`); `conformance/mod.rs:41,300` (`SAME_SEAL`) | G2.4, TJ §10.1 "including a restarted writer with the same identity", RTDB §4.2 Failures |
| D2 | **Lone-record byte limit.** TJ §6.1 says "A lone record is bounded only by `max_record_bytes`", and the `Writer` does this. The reference and the checker apply `max_append_bytes` to every batch. Conformance `LIMITS` has `max_record_bytes: 8`, so the difference is never visible. | `writer/mod.rs:853-858`; `state.rs` `decide_append` (`bytes > limits.max_append_bytes`); `history.rs:410`; `conformance/mod.rs:32-35` | G3 (the reference journal, which RTDB's unit tests use, rejects what Logkeeper accepts) |
| D3 | **`Fenced.current` is not exact, but the checker compares it exactly.** The `Writer` reports `max(known, promised)`, the highest epoch a quorum has *promised*. That can belong to an incomplete seal. The checker builds `Fenced { current: <model's sealed epoch> }` and requires equality. | `writer/mod.rs:954-963` (`current_fence`); `proposer/mod.rs:225,276-281`; `history.rs:366-369` | Checker artefact: it can reject a correct `Writer` |
| D4 | **Refusal precedence differs.** The reference checks fence, empty, `Trimmed`, gap, `TooLarge`, overlap, `Full`, in that order. The `Writer` checks its local fence, then empty and `TooLarge` locally, then lets the keepers decide gap, `Trimmed` and overlap. It also re-derives a keeper `Conflict` or `Trimmed` through `authority()`. A stale-floor batch that is also oversized gets a different error from each. | `state.rs:180-222`; `writer/mod.rs:836-864`, `:627-660` | Checker artefact |
| D5 | **A history the protocol produces that the checker rejects (seal adoption).** Record `x` at epoch `e-1` is accepted on `k1` only, and its append returns `Unavailable`. A seal at `e` gathers promises `{k1,k2}` and dies. The old writer's next append is `Fenced`. An observer samples `{k2,k3}` and returns `h` (TJ §6.2: it waits only for publication through the sampled tail). A seal at `e+1` with promises `{k1,k3}` adopts `x` and returns `h+1`. The checker must place `x` while `(e-1, old)` holds the seal, so before the step that fences the old writer, which precedes the observer. But the observer saw `h`. No order exists. | TJ §5.4 ("anything a successor may adopt reports `Unavailable`"), TJ §6.2; `history.rs:243-265` (an `Unavailable` mutation must pass `step` under the then-current seal) | The checker is stricter than G2 (G2 constrains only seals that *return*) |
| D6 | **`Unauthorized` is reported as an unknown outcome.** The keeper refuses a client's mutation with `Refusal::Unauthorized`, and the proposer maps it to `Unavailable`, which means "some prefix may have committed". | `keeper/rules.rs:394`; `proposer/mod.rs:236-241` | G3 exactness, G9 (RTDB's reader-only attester, RTDB §4.4 step 2) |
| D7 | **`delete` has no epoch, and any caller may delete.** The trait takes no epoch, and the checker lets any caller delete. `Writer::delete_stream` seals at `promised + 1`, so any writer identity can end a live stream. `close` and `close_at` also seal at `promised + 1` by themselves. | `contract/src/lib.rs:236`; `history.rs:372-375`; `writer/mod.rs:913-940`, `:391-437` | G2.3 and G8 (GL OD-4); RTDB §4.4 "Trust change" |
| D8 | **The observation verbs are outside the trait.** `confirm_writer_head`, `observed_head`, `published_head` and `published_prefix` are inherent `Writer` methods. RTDB emulates them on reference journals (`confirm_writer_head` falls back to an idempotent re-seal). So G5's writer confirmation and the acknowledged mode are never conformance-checked. | `writer/mod.rs:220-236`, `:443-466`; TJ §10.3; RTDB `rust/crates/db/src/journal.rs` (`confirm_writer_head` fallback), `multi/src/application.rs:298-303` | G5 untested against the oracle RTDB tests with |
| D9 | **The keyed-genesis rule lives in the contract crate.** `Genesis` equality and hash use `binding_bytes`, not the bytes. `stream_id` takes a second derivation for keyed geneses. | `contract/src/lib.rs:47-108`; `contract/src/key.rs` (124 lines) | G7 ("`StreamId = H(genesis)`; one ID names at most one history") |
| D10 | **Overflow guard in the semantics.** `trim` returns `Unavailable` when `through == u64::MAX`. | `state.rs:124` | None; unreachable under `through ≤ head < 2^64 − 1` |
| D11 | **The simulator never appends a batch.** | `src/stream/keeper/simulation/mod.rs:126-128` ("the simulation appends one record per call") | The G3 prefix rule is never checked against the `Writer` under faults |
| D12 | **The checker is bounded.** It asserts fewer than 64 per-record calls (`u64` masks). | `history.rs:171` | Limits the corpus |
| D13 | **No Lean model of the contract.** TJ §16 says "`StreamJournal` proves the five contract properties". It proves protocol facts over `Execution` (`StreamJournal.lean`), not linearizability against a sequential specification. `JournalRefinement.lean` refines `Kernel.Step`, a pre-writer-driven model (`import Logkeeper.Kernel`, line 1). `PrefixAgreement.lean` imports `JournalRefinement`. | `verification/lean/Logkeeper/{JournalRefinement,Kernel,PrefixAgreement}.lean`; `Logkeeper.lean:1,4` | The checker is an unproved oracle |

### 0.3 Disagreements between the drafts, and the decision

| # | Topic | M | C | P | Decision | Reason |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Who owns a seal | Handle's proposal | Session `(identity, proposal, may_write)` | Session `(identity, proposal)` | **Session = one handle = one proposal.** `may_write` is a property of the transport identity, carried by the session. | All three agree. `may_write` is needed only because of row 4. |
| 2 | Refusal choice | Any applicable refusal | Unordered set | `Fenced` first and exclusive; the rest a set | **Unordered set, each refusal evaluated at the call's linearization point (LP). Argument refusals (`Conflict` for an empty batch, `TooLarge`) are permitted in every state.** | P's "`Fenced` exclusive" is broken by the shipped `Writer`. A writer that does not yet know it is fenced refuses an oversized batch locally with `TooLarge` (`writer/mod.rs:843-858`). Every definite refusal commits nothing (S3), so the consumer's safety never depends on which one it sees. |
| 3 | `Fenced.current` | Exact | Exact | Hint (D3) | **Hint, with stated bounds (H6).** It is extended with B2's `tenure`. | Verified D3: the `Writer` reports promises. RTDB uses `current` only to pick `max(…) + 1` (RTDB §4.2 step 3), so a lower bound is enough. |
| 4 | Access (G9) | Trait split; no new error | Add `Unauthorized`, definite | Trait split; no new error | **Both.** `Reader` and `Journal: Reader`, and `Unauthorized` becomes a definite error, decided only from a quorum of equal refusals. | The split makes the attester unable to *compile* a mutation. That does not cover a `Journal` handle built with a credential that cannot write. Today that handle gets `Unavailable`, which wrongly says "some prefix may have committed" (D6). B2 also makes `Unauthorized` a keeper refusal for role mismatch (B2 §2.3, `decide_seal`). |
| 5 | Seal adoption (D5) | Not seen | Not seen | Adoption before a returning seal | **Adoption, in its general form (H5):** a pending `Unavailable` mutation of epoch `e_r` may take effect immediately before any placed seal of a higher epoch, provided no seal of a higher epoch has *returned* before it. | D5 is real (re-derived from TJ §6.2 and the checker's search). P's "only before a returning seal" is too strict: a seal whose reply was lost (`Unavailable`) can install and publish the adopted record, and a later page shows it. Bounding adoption by the first *returned* higher seal is exactly G2.2. |
| 6 | `end` signature | `end(s, e, size) -> ()` | `end(s, e, size) -> ()` | `end(s, e) -> Lsn` (as GL OD-4) | **`end(s, e, size) -> ()`, conditional on `size == head`.** | It is the stronger, exact form, the same shape as `append`'s `at` (G3). It is what RTDB's lossless cut needs ("An exact retry adopts a recorded cut and a mismatch fails", RTDB §4.2), which today is `close_at(head, floor)`. This refines GL OD-4's signature (OD-C6). |
| 7 | `seal` result | `Lsn` | `View` | `Lsn` | **`Lsn`.** | The floor and epoch after a seal are stable until the caller itself trims, so `head(Linearizable)` gives them. RTDB's takeover and activation use only the head (RTDB §4.2 steps 4–5, §4.6). The lossless-cut floor pin goes away with `Close` (GL OD-4). |
| 8 | `View` fields | `{head, floor, epoch, mine, ended}` | Adds `retained_bytes`, `quota` (normative) | `retained_bytes: Option` (non-normative) | **`{head, floor, epoch, tenure, mine, ended, retained_bytes, quota}`, all normative.** `mine` replaces the raw proposal in GL G5. | Under GL OD-9(b), `Full` is decided against `quota` using exactly `Σ` of the retained payload bytes. So `retained_bytes` is spec state, and exposing it costs nothing. RTDB predicts `Full` from it and its binding's quota (`db/src/multi.rs:321-330`, `:1133`), and fails closed when it is `None`. `tenure` is B2 OD-T4. If the owner rejects OD-9(b), `retained_bytes` and `quota` fall back to advisory (OD-C5). |
| 9 | `Page.ended` | — | Yes; no long-poll past the end | — | **Yes.** | RTDB W5 replays a closed predecessor and must know it is terminal while tailing. It costs one bit with the invariant `ended ⇒ page.head = size`. |
| 10 | `Corrupted` | Outside the spec; any `Corrupted` fails a healthy fixture | Only where verification failed | Same effect as `Unavailable` | **In the spec, same as `Unavailable`. In conformance and simulation with healthy keepers, any `Corrupted` fails the run.** | Both statements are true and they compose. A-store and A-keys exclude it in healthy runs. |
| 11 | Unused error payloads | — | Drop `Full.floor` | — | **Drop `Full.floor`; keep `TooLarge.max`.** | `JournalError::Full { floor` has 0 RTDB readers (`git grep`, outside `crates/journal-logkeeper`). RTDB constructs `TooLarge { max }` itself (`db/src/journal.rs:600,658`). |
| 12 | Checker shape in Lean | Bounded completeness (`< 64`) | Unbounded | `check_iff_linearizable` | **Unbounded `check_sound` and `check_complete` in Lean; the Rust masks become a bitset.** | The bound is only an artefact of `u64` masks (D12). |
| 13 | Refinement form | Abstract `KernelLaws` hypotheses | Over a `Kernel.Run` | Over boundary 1's `System`, built backwards from the final committed sequence | **M's interface form, made adoption-aware (§3.5), with P's backward witness construction.** Boundary 1 instantiates the interface. | The interface keeps the contract proof independent of protocol churn. M's `onlyHolder` field is false under adoption (D5), so it is restated as `holderOrAdopted`. |
| 14 | Guarantees as theorems | H-laws | H-laws | `Guarantees.lean` | **`Guarantees.lean` (GC1–GC9), merged with the H-laws.** | Any edit to the spec that weakens a G clause then fails a named theorem. |
| 15 | Link granularity | Scalar decision functions | Whole `decide`/`view` | Whole `decide`/`permits`/`effects` with translator work | **Both layers.** Scalar decisions are linked first, with today's translator types. `spec_decide` is composed from them and linked as a whole once the translator emits enums and structs (shared work with B2 §4.3). | Scalar links need no translator change. The composed link is the ideal target, and its timing is only scheduling. |
| 16 | Identical retry across epochs | Bytes and epoch | Bytes and epoch | Bytes and epoch | **Bytes and epoch** (adopted). An adopted record keeps its original epoch. | Agreed. `state.rs` and the keeper already do this. RTDB never re-sends after a takeover (RTDB §4.2, G4 row). |
| 17 | Lone-record limit | TJ rule, with uniform as an alternative | TJ rule | TJ rule | **TJ §6.1 rule.** This is not an owner decision: it is the documented contract, and only the reference is wrong (D2). | Agreed. |

---

## 1. Guarantees delivered, and assumptions

The contract is the **client-observable projection** of the kernel. It is stated over histories
of calls made by sessions, checked against a sequential specification. Keepers, quorums, keys
and clocks do not appear.

| G | What the contract states | Where |
| --- | --- | --- |
| G1 | One committed record sequence per stream. Positions are contiguous from 1 and are never rewritten, rewound or reused. Links are invisible (RTDB A1). | S1, S2, GC1 |
| G2 | (1) `seal` returns a head covering every prior ack. (2) After a seal at `e` returns, nothing commits under a lower epoch or under another session at `e`. (3) Mutations commit only under the caller's own sealed `(epoch, session)`. (4) A new session at the same epoch is fenced. (5) `Fenced` is definite. | S5–S7, H5, GC2–GC4 |
| G3 | Conditional append. `Ok(last)`, a definite refusal, or `Unavailable` (any admissible prefix). An identical retry returns the original `last`. Divergence returns `Conflict`. An empty batch returns `Conflict`. The lone-record limit follows TJ §6.1. | S8–S12, GC5 |
| G5 | `head(Linearizable)` is linearizable and confirms the caller's seal (`mine`). `head(Acknowledged)` covers every prior ack, is a committed past view, and never needs the writer. `read` returns committed slices. `Trimmed` is returned only below an observed floor. | S16, H4, GC6–GC8 |
| G6 | The floor is monotone, moved only by the sealed session, never past `head + 1`. `trim` never returns `Full`. | S4, S13 |
| G7 | `StreamId = H(genesis)`, computed with no I/O. `create` is idempotent. An ID is never reused. | S15 |
| G8 | `end` under the caller's sealed epoch fixes `size = head`. After it, no record is added and `create` returns `Ended`. `seal` and `trim` remain allowed. | S14, GC9 |
| G9 | Only sessions with write authority mutate. The trait type enforces it, and a mis-provisioned writer gets the definite `Unauthorized`. | S17 |
| G13.3–4 | Liveness *probes* only: `head(Acknowledged)` completes after writer loss, and `read` returns without waiting when `from > head` on an ended stream. | §5.3 (not a safety law) |

**Not delivered here.** G4 (durability is not observable in a call history; it is a premise of
the refinement, owned by boundary 4), G10–G11 (`journal-history`), G12 (`stamp`) and G14
(repair). B2 owns the meaning of `Tenure`; this boundary only carries it.

**Assumptions.**
- The Lean contract specification, its sequential laws, the history definition, the checker
  and `Guarantees.lean` use **no** assumption. They are statements about pure definitions.
  G7's "never reused" is relative to `H`, which is a parameter, so A-crypto enters only where
  `H` is instantiated with SHA-256 truncated to 128 bits.
- The refinement (§3.5) uses A-crash, A-store and A-writers, through boundary 1's kernel laws.
- A-loss(f) and A-domain buy availability, not linearizability. When a majority is lost every
  call returns `Unavailable`, and every spec state permits that (G11.1).
- The liveness probes use A-sync.
- No law at this boundary uses A-keys or A-clock.

---

## 2. The minimal kernel at this boundary

### 2.1 Abstract state (one stream; streams are independent)

```text
Session := { proposal : Nat, mayWrite : Bool }     -- one per handle; identity is a fixture label
Holder  := session (p : Nat) | custody (p : Nat)   -- custody seals come from outside the contract (B2)
Tenure  := writer | custody                        -- tenureOf (session _) = writer
Limits  := { maxRecord, maxBatchBytes, maxBatchRecords := 4096, quota }   -- per stream (GL OD-9(b))
Live    := { log    : List (Epoch × Bytes)         -- C(s) records; LSN i+1 is index i; never shrinks
           , floor  : Nat                          -- 1 ≤ floor ≤ |log| + 1
           , sealed : Option (Epoch × Holder)
           , ended  : Option Nat }                 -- some z → z = |log| forever
Stream  := absent | live Live
head l      := |l.log|
retained l f h := Σ { |l.log[i].2| : f ≤ i ≤ h }   -- payload bytes of LSNs f..=h
```

- Trimmed records stay in `log`. A trim moves `floor` and rewrites nothing (G1, G6). This is
  also why a lagging page may legally show records another keeper already trimmed (TJ §10.1,
  `history.rs:310-322`).
- Each record's epoch is spec state. It is needed for the cross-epoch retry rule (row 16), and
  it equals the epoch derived from the chain's `Seal` intervals, so `Leaf.writer_epoch` stays
  deleted (GL row 17).
- Links are not in the contract state. They take no LSN (G1, RTDB A1), and reconfiguration is
  invisible to callers.
- There is no checkpoint, replay table, bookmark, placement, generation, authority enum
  (`Kernel.lean`), keyed opening or tombstone.

### 2.2 The seven verbs (exact Rust signatures after cutover)

```rust
/// G9: everything a reader-only credential can hold (the RTDB attester, RTDB §4.4 step 2).
pub trait Reader: Send + Sync {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>>;
    fn read(&self, stream: StreamId, from: Lsn, max: usize, wait: Duration)
        -> BoxFuture<'_, Result<Page>>;
}

/// The writer's surface. One handle is one session (one proposal).
pub trait Journal: Reader {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;
    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>>;
    fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>)
        -> BoxFuture<'_, Result<Lsn>>;
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>>;
}

pub enum Mode { Linearizable, Acknowledged }
pub enum Tenure { Writer, Custody }                 // B2 OD-T4

pub struct View {
    pub head: Lsn,
    pub floor: Lsn,                                 // 1 ..= head + 1
    pub epoch: Option<Epoch>,                       // the sealed epoch at the view
    pub tenure: Option<Tenure>,                     // its tenure (B2)
    pub mine: bool,                                 // Linearizable: this session holds `epoch`; Acknowledged: always false
    pub ended: bool,                                // ended ⇒ head is the final size
    pub retained_bytes: u64,                        // retained(log, floor, head)
    pub quota: u64,                                 // the stream's quota (GL OD-9(b))
}

pub struct Page { pub floor: Lsn, pub head: Lsn, pub ended: bool, pub records: Vec<(Lsn, Bytes)> }

pub enum JournalError {
    Fenced { current: Epoch, tenure: Tenure },      // definite; `current`/`tenure` are hints (H6)
    Conflict { head: Lsn },                         // definite
    Trimmed { floor: Lsn },                         // definite
    TooLarge { max: usize },                        // definite
    Full,                                           // definite (payload dropped, row 11)
    Unauthorized,                                   // definite (new, row 4)
    NotFound,                                       // definite
    Ended { size: Lsn },                            // definite (replaces Deleted)
    Unavailable,                                    // unknown: any admissible prefix may commit, later
    Corrupted,                                      // spec: as Unavailable; healthy fixtures: a failure
}
```

`Genesis` is plain bytes. Its equality and hash are byte equality, and `stream_id = H(bytes)`
truncated to 128 bits. `wait` keeps its place in `read` but has no safety meaning: a page
returned after the deadline is just an older observation.

**Changes against `contract/src/lib.rs:197-238`, each tied to a guarantee:**

| Change | Forced by |
| --- | --- |
| `head(stream) -> Lsn` → `head(stream, mode) -> View` | G5, GL OD-5, D8 |
| `delete(stream)` → `end(stream, epoch, size)` | G2.3, G8, GL OD-4, OD-C6, D7 |
| `Deleted` → `Ended { size }` | G8 |
| `Unauthorized` added | G3, G9, D6 |
| `Reader` / `Journal` split | G9 |
| Seal keyed on the session | G2.4, D1 |
| `Fenced` gains `tenure` | B2 OD-T4 |
| `Full { floor }` → `Full` | Row 11 |
| `Page.ended` | G8, RTDB W5 |
| `Genesis` is plain bytes; `KeyedGenesis` and `StreamKey` leave | G7, GL OD-7, D9 |

### 2.3 Sequential semantics

The specification has three pure, computable functions. Each one is small enough to link.

**(a) `decide : Limits → Stream → Session → Mut → Decision`**, where
`Mut = create g | seal e | append e at rs | trim e t | end e z` and
`Decision = { refusals : Finset Error, success : Option (Value × Stream) }`, with
`success ≠ none ↔ refusals = ∅`. Any member of `refusals` is a correct reply (OD-C4). Let
`holds σ e := sealed = some (e, session σ.proposal)`.

Argument refusals depend only on the call and the stream's constant `Limits`, so they are
permitted in **every** state, including `absent`:
- `argRefusals (append e at rs)`:
  - `Conflict{_}` if `rs = []` (its payload is unconstrained);
  - `TooLarge{maxBatchRecords}` if `|rs| > 4096`;
  - `TooLarge{maxRecord}` if some `|r| > maxRecord`;
  - `TooLarge{maxBatchBytes}` if `|rs| > 1 ∧ Σ|r| > maxBatchBytes` (TJ §6.1);
  - `Conflict{head}` if `at + |rs| − 1 ≥ 2^64 − 1`.

State refusals are evaluated on the state at the LP. Each is permitted exactly when its
condition holds:

| Mutation | State refusals | Success |
| --- | --- | --- |
| `create g` | `Unauthorized` if `¬σ.mayWrite`; `Ended{z}` if `ended = some z` | `absent → live ⟨[], 1, none, none⟩`, otherwise unchanged; value `H g` |
| `seal e` | `NotFound`; `Unauthorized`; `Fenced{c,t}` if `sealed = some (e', h')` and (`e < e'` or (`e = e'` and `h' ≠ session σ.proposal`)) | `sealed := some (e, session σ.proposal)`; value `head`. Allowed after `end`. |
| `append e at rs` | `NotFound`; `Unauthorized`; `Fenced{c,t}` if `¬holds σ e`; `Ended{z}` if `ended = some z` and the batch would add a record; `Trimmed{floor}` if `at < floor`; `Conflict{head}` if `at > head + 1`, or the overlap `log[at..head]` differs from `(e, rs[..])`; `Full` if `retained l floor head + Σ(added) > quota` | `log := log ++ map (e, ·) (rs.drop overlap)`; value `at + |rs| − 1` |
| `trim e t` | `NotFound`; `Unauthorized`; `Fenced`; `Conflict{head}` if `t > head` | `floor := max floor (t + 1)`. Never `Full`. Allowed after `end`. |
| `end e z` | `NotFound`; `Unauthorized`; `Fenced`; `Ended{z'}` if `ended = some z' ∧ z' ≠ z`; `Conflict{head}` if `ended = none ∧ z ≠ head` | `ended := some z` (no-op if already `some z`) |

- The payloads of `Trimmed`, `Conflict` (except for the empty batch) and `Ended` are exact at
  the LP. `Fenced{c,t}` is a hint, bounded at the history level (H6).
- An identical retry of a fully committed batch on an ended stream returns `Ok(last)`, because
  it adds nothing.

**(b) `put : Stream → Session → Epoch → Lsn → Bytes → Decision`** is the per-record step: the
`append` row for a single record, without argument refusals. Law S12 shows that `append` is
`argOk` followed by a fold of `put`. The history's per-record split relies on this.

**(c) `permits : Stream → Session → Obs → Response → Bool`**, for observations. Every
observation also permits `Unavailable` and `Corrupted`, and permits `NotFound` iff the stream
is `absent`.
- **`head Linearizable` permits `Ok v`** iff `v` is exactly
  `⟨head, floor, sealed.map fst, sealed.map (tenureOf ∘ snd), sealed.map snd = some (session σ.proposal),
  ended.isSome, retained l floor head, quota⟩`.
- **`head Acknowledged` permits `Ok v`** iff there is a shadow `(h', f', e', t', b')` with:
  - `h' ≤ head` and `1 ≤ f' ≤ min floor (h' + 1)`;
  - `e' ≤ sealed.map fst` (with `none` least), and `t'` the tenure of some seal at `e'`;
  - `b' → ended = some h'`;
  - `v = ⟨h', f', e', t', false, b', retained l f' h', quota⟩`.

  The lower bound `h' ≥ ackLower` is history-level (H4).
- **`read from max` permits `Ok page`** iff:
  - `page.head ≤ head` and `1 ≤ page.floor ≤ min floor (page.head + 1)`;
  - `page.floor ≤ from`;
  - `page.ended → ended = some page.head`;
  - `page.records = [(i, log[i].2) | from ≤ i ≤ min page.head (from + max − 1)]`.

  It permits `Err (Trimmed f)` iff `from < f ≤ floor`.

The shadow is componentwise rather than "some exact past state". This is the relaxation all
three drafts and today's checker use (`history.rs:309-322`). It is sound for RTDB: every record
shown is the committed record (G1), and every bound is a bound on real values.

**(d) `effects : Limits → Stream → Session → Mut → List Stream`** gives the states an
`Unavailable` or `Corrupted` mutation may leave:
- for `append e at rs`: if an argument refusal applies, only `[s]`. Otherwise, the states after
  `k` successful `put`s, for every `k` from 0 up to the first refused record;
- for the other mutations: `[s, s']` when `decide` succeeds, and `[s]` otherwise.

### 2.4 Deleted, merged, moved out

| Mechanism (where) | Verdict | Why |
| --- | --- | --- |
| `contract/src/state.rs` (277 lines) | **Delete**; replaced by `contract/src/spec.rs` | Second copy of the spec (D1, D2, D10) |
| `Model::step` / `Model::matches` in `conformance/history.rs:294-460` | **Delete**; the search calls `spec` | Third copy |
| `Kernel.lean` (361 lines) | **Delete** (GL row 25) | Models no contract verb |
| `JournalRefinement.lean:104-236` (`Journal`, `Step`, `CompleteCut`, `trace_refines_and_preserves_cut`, `verified_membership_change_program`) | **Retire.** The quorum lemmas (`Majority`, `majorities_overlap`, `durable_fence_excludes_stale_majority`, `distinct_zone_configuration_has_majority_after_loss`) move to boundary 1's `Kernel/Quorum.lean`, generic in `n`, with their own `Replica` type. `PrefixAgreement.lean` is re-pointed there. `any_recovery_quorum_can_read_exact_entry` goes to boundary 4. | Refines `Kernel.Step`, not the contract |
| `delete`, `Mutation::Delete`, `Stream::Deleted`, `JournalError::Deleted`, `file.rs` opcode for delete | **Fold** into `end` and `Ended` | G8, GL OD-4 |
| `Writer::{confirm_writer_head, observed_head, published_head, published_prefix}`, `ObservedHead` | **Fold** into `Reader::head` | G5, GL OD-5 |
| `Writer::{close, close_at}`, `CloseSelection` | **Fold** into `seal` followed by a conditional `end` | G8, OD-C6 |
| `Writer::{trim_with_bookmark, mark_replay}`, `ReplayBookmark` on the surface | **Delete** | GL OD-6 |
| `SealPolicy`, `with_seal_policy` (`writer/mod.rs:64-67, 213`) | **Delete** (GL row 12; replaced by B2's identity classes) | No policy ships |
| `contract/src/key.rs`, `Genesis::{from_opening, from_namespace_opening, keyed, binding_bytes}`, the custom `PartialEq`/`Hash` | **Move out** with keyed opening (GL OD-7) | G7: one ID rule |
| `through == u64::MAX` branch (`state.rs:124`) | **Delete** | D10 |
| `Full.floor` | **Delete** | Row 11 |
| Long-poll checks in conformance (`POLL_*`) | **Keep**, relabelled as G13 probes | Time is not stated by a safety spec |
| `MemoryJournal`, `FileJournal`, `timer.rs` | **Keep** as thin shells over `spec` | RTDB tests use both (`db/src/multi/tests.rs:9`) |

Nothing is added beyond `Mode`, `View`, `Tenure`, `Ended`, `Unauthorized`, the `Reader` trait
and the per-handle session. Each one replaces something larger.

---

## 3. Core laws and the Lean model

### 3.1 Lean files (new namespace `Logkeeper.Contract`; imports only `Std`)

| File | Contents |
| --- | --- |
| `Contract/Types.lean` | `Epoch`, `Lsn` (`Nat`), `Bytes := List UInt8`, `Session`, `Holder`, `Tenure`, `Limits`, `Mut`, `Obs`, `Error`, `Value`, `View`, `Page`, `Response` |
| `Contract/Spec.lean` | `Live`, `Stream`, `retained`, `argRefusals`, `decide`, `put`, `permits`, `effects`, scalar factors `decideSeal`, `holds`, `argOk`, `decidePut`, `decideTrim`, `decideEnd`, `decideCreate` (link targets). All computable, with `Decidable` instances. |
| `Contract/Laws.lean` | S1–S17 (§3.2), each with a non-vacuity `example` |
| `Contract/History.lean` | `Call`, `History`, `split`, `ackLower`, `Linearizable` (§3.3), locality |
| `Contract/Guarantees.lean` | GC1–GC9: each contract clause of §1 proved **from** `Linearizable` |
| `Contract/Check.lean` | Executable memoized Wing–Gong search; `check_sound`, `check_complete`, `memo_sound` |
| `Contract/Witness.lean` | `#guard (check L h)` and `#guard !(check L h)` for the three unit histories in `history.rs` and one positive and one negative history per §5.3 row |
| `Contract/Refinement.lean` | `KernelLaws`, `kernel_refines_contract` (§3.5) |
| `verification/lean/contract_check.lean` | `lake exe contract-check`: JSONL history → verdict (mirrors `check_stream_trace.lean`) |

Nothing in `Contract/` except `Refinement.lean` depends on the protocol model. The dependency
runs only from `Refinement.lean` to boundary 1's interface. That keeps the contract the single
top-level object.

### 3.2 Sequential laws (`Laws.lean`)

Notation: `s ⟶[σ, m] (s', v)` means `(decide L s σ m).success = some (v, s')`. "Reachable"
means reachable from `absent` by successes and `effects`.

- **S1 `log_grows`** (G1): `s ⟶ s' → s.log <+: s'.log`, and the same holds for every element of
  `effects`.
- **S2 `position_immutable`** (G1): along any path of reachable states, `l < head s → s'.log[l]? = s.log[l]?`.
- **S3 `refusal_is_definite`** (G2.5, G3): `refusals ≠ ∅ ↔ success = none`. A refused call
  leaves the state unchanged.
- **S4 `floor_monotone_bounded`** (G6): `s.floor ≤ s'.floor ≤ head s' + 1`. Only a `trim` by
  `holds σ e` changes it.
- **S5 `seal_order`** (G2.2, G2.4): `sealed` is monotone in the epoch. At an equal epoch the
  holder never changes: `seal e` by `σ` at `(e, h')` with `h' ≠ session σ.proposal` has
  `Fenced ∈ refusals`.
- **S6 `mutation_requires_seal`** (G2.3): a success of `append`, `trim` or `end` at `e` implies
  `holds σ e`.
- **S7 `seal_returns_head`** (G2.1): `s ⟶[σ, seal e] (s', h) → h = head s ∧ s'.log = s.log`.
- **S8 `append_exact`** (G3): `s ⟶[σ, append e at rs] (s', last) → last = at + |rs| − 1 ∧
  ∀ i < |rs|, s'.log[at − 1 + i]? = some (e, rs[i])`.
- **S9 `identical_retry`** (G3, R-G4): if `s ⟶[σ, append e at rs] (s₁, last)` and `s₁ ⟶* s₂`
  keeps `holds σ e` and `floor ≤ at`, then `s₂ ⟶[σ, append e at rs] (s₂, last)`.
- **S10 `divergence_conflicts`** (G3): an overlapped position whose `(epoch, bytes)` differs
  gives `Conflict ∈ refusals`.
- **S11 `conditional`** (G3): a success adds records only at `head + 1 ..`, and needs
  `floor ≤ at ≤ head + 1`.
- **S12 `append_is_fold_of_put`** (G3): `decide (append e at rs)` succeeds iff `argOk rs` and
  the left fold of `put` over `rs` succeeds, and the two give the same final state. This
  justifies the per-record split.
- **S13 `trim_never_full`** (G6): `Full ∉ refusals (trim e t)`, and a success implies `t ≤ head`.
- **S14 `end_terminal`** (G8): `ended = some z →` every reachable successor has
  `ended = some z ∧ head = z`. A success of `end e z` implies `z = head`. `create` has
  `Ended z ∈ refusals` and no success. `seal` and `trim` stay permitted.
- **S15 `create_idempotent`** (G7): `create g` returns `H g`. On a live, unended stream it
  leaves the state unchanged.
- **S16 `views_sound`** (G5): a permitted `Linearizable` view is the exact projection. Every
  permitted `Acknowledged` view and page is componentwise bounded by it. `mine = true` implies
  `sealed = some (_, session σ.proposal)`. Every page record equals `log` at its LSN.
- **S17 `unauthorized_changes_nothing`** (G9): `¬σ.mayWrite →` every mutation has no success,
  and `Unauthorized ∈ refusals`, except for `NotFound` on `absent`.

### 3.3 History level (`History.lean`)

- A `Call` has a session, an op, an invocation time, a response time and a response. Seals
  sent from outside the contract (B2's Custodian, today's repairer, `simulation/mod.rs:151-170`)
  appear as `seal` calls by a `custody` holder with response `Unavailable`.
- **`split`**: an append with response `Ok(at + |rs| − 1)` or `Unavailable`, with `|rs| > 1`,
  becomes one `put` per record. Record `k` follows record `k − 1`, and all share the call's
  interval. A refused batch stays whole (`history.rs:198-236`).
- **`ackLower c`** is the greatest `last` of an `Ok` append whose response precedes `c`'s
  invocation, or 0.
- **`Linearizable L h`** holds iff there is a total order of a subset of the split steps, and a
  state sequence from `absent`, such that:
  - **H1 Real time.** A call with a definite response (`Ok` or a refusal) that responded before
    another call's invocation precedes it. `Unavailable` and `Corrupted` calls have no response
    bound.
  - **H2 Inclusion.** Every definite call, and every observation, is placed exactly once. An
    `Unavailable`/`Corrupted` mutation is placed with some element of `effects`, or omitted.
  - **H3 Validity.** A placed mutation's response is its success value or a member of
    `refusals` at its point. A placed observation is `permits`-consistent at its point.
  - **H4 Acknowledged lower bound.** A `head Acknowledged` response has `v.head ≥ ackLower c`.
    No such bound applies to `read` (a page from one member may lag, RTDB A2).
  - **H5 Adoption (D5, OD-C3).** A placed step of an `Unavailable` mutation of holder
    `(e_r, session p)` may be evaluated as if `sealed = some (e_r, session p)` (every other
    check unchanged), if all of the following hold:
    - it is placed immediately before a placed seal step at an epoch `> e_r` (possibly after
      other adopted steps);
    - some earlier placed seal step installed `(e_r, session p)`;
    - no seal step at an epoch `> e_r` with an `Ok` response precedes it.
  - **H6 Fenced hint.** `Fenced{c, t}` is a valid response for a step refused because
    `¬holds σ e` iff `c ≥ e` and some seal call with epoch `c` and tenure `t` was invoked
    before the response.
- **H7 Locality** (theorem): per-stream linearizability of every stream implies
  linearizability of the whole multi-stream history.

### 3.4 Guarantees as theorems (`Guarantees.lean`)

Each theorem has the form `Linearizable L h → clause`.
- **GC1 `acked_records_are_read_back`** (G1, R-G3): a page issued after `Ok(last)` shows exactly
  the submitted bytes at every position `≤ last` that it covers.
- **GC2 `seal_covers_prior_acks`** (G2.1): a `seal` returning `Ok h`, invoked after `Ok(last)`
  responded, has `last ≤ h`.
- **GC3 `nothing_after_returned_seal`** (G2.2): after `seal e` by `σ` returns, no `Ok` mutation
  by `(e', σ') ≠ (e, σ)` with `e' ≤ e` is placed after it, and no adoption of an epoch `< e`
  follows it.
- **GC4 `fenced_never_commits`** (G2.5): a call answered `Fenced` (or any definite refusal) has
  no record placed at the positions it named by that call.
- **GC5 `unavailable_is_a_prefix`** (G3): the committed part of an `Unavailable` batch is a
  prefix of it.
- **GC6 `linearizable_views_monotone`** (G5): `head Linearizable` responses ordered in real time
  have non-decreasing `(head, floor, epoch)`.
- **GC7 `acknowledged_covers_acks`** (G5): a `head` of either mode invoked after `Ok(last)` has
  `head ≥ last`.
- **GC8 `trimmed_only_below_observed_floor`** (G5, G6).
- **GC9 `ended_is_forever`** (G7, G8): after `end` returns `Ok`, no append adding a record and no
  `create` returns `Ok`.

### 3.5 Refinement (`Refinement.lean`)

Boundary 1 provides an interface, not a model, over the writer-observable events of an
execution: the `invoke` and `respond` events of `Writer` and Custodian calls.

```lean
structure KernelLaws (x : Observed) where
  committed  : Time → List (Epoch × Bytes)            -- records of C(s) at each time (G1)
  grows      : t ≤ t' → committed t <+: committed t'
  floorAt    : Time → Nat ;           floor_mono : …     -- G6
  sealAt     : Time → Option (Epoch × Holder) ; seal_mono : …   -- G2: a promise majority installed
  endAt      : Time → Option Nat ;    end_final  : …     -- G8
  holderOrAdopted : committed grows at t by (e, r) →    -- G2.3, adoption (D5)
      (sealAt t = some (e, session p) ∧ p's call issued r) ∨
      (∃ t₀ < t, sealAt t₀ = some (e, session p) ∧ p's Unavailable call issued r ∧
       sealAt t has epoch > e installed at t ∧ no seal of epoch > e responded Ok before t)
  okWithin   : respond c v → v definite → ∃ t ∈ interval c, Valid (α t) c v   -- G3, G5
  definite   : respond c (Err r) → r ≠ Unavailable, Corrupted → no step of c ever enters committed  -- G2.5
  fenceHint  : respond c (Fenced k t) → ∃ seal call of epoch k, tenure t, invoked before   -- H6
  shadow     : respond c (acknowledged view or page) → ∃ t ∈ interval c, Permits (α t) c …  -- G5
```

with `α t := live ⟨committed t, floorAt t, sealAt t, endAt t⟩`.

- **R1 `kernel_refines_contract`**: `KernelLaws x → Linearizable L (calls x)`. The order is built
  backwards from the final committed sequence (P), so no prophecy variable is needed:
  - each record's step is the time `committed` reaches its LSN;
  - each seal, trim or end step is the time `sealAt`, `floorAt` or `endAt` changes;
  - definite calls take their `okWithin` witness, and observations their `shadow` witness;
  - adopted records are placed by H5, from the second disjunct of `holderOrAdopted`.
- **R2 `definite_classification`**: the `Writer`'s aggregation returns a definite error only from
  a quorum of equal refusals. The one exception is `Ended`, which may come from a single keeper
  whose **committed** prefix holds `End`. Today's `refusal` (`proposer/mod.rs:244-284`) has the
  same structure for `Deleted`. Under the new rules the keeper must refuse on a committed `End`,
  never on an accepted one. This discharges `definite` from keeper replies, and it is a Verus law
  of `contract_outcome` (§4.2).
- **Instantiation** (owned by boundary 1, an open obligation here until it lands):
  `StreamJournal.committed_contiguous_and_irrevocable`,
  `seal_fences_and_covers_acknowledged_appends`, `late_lower_epoch_cannot_extend_after_seal`,
  `StreamHead.head_linearizable` and `cut_in_window`, and `StreamRead.selected_page_origin`, all
  restated over boundary 1's generic-`n` model. If boundary 1 shows that adoption *cannot*
  happen in its model, H5 is never used and costs nothing.

### 3.6 Checker laws (`Check.lean`)

- **K1 `check_sound`**: `check L h = true → Linearizable L h`.
- **K2 `check_complete`**: `Linearizable L h → check L h = true`, with no size bound.
- **K3 `memo_sound`**: a `(placed, state)` pair rejected once is rejected for every order that
  reaches it. This justifies the memo in `history.rs:241-290`.

K1 makes a passing run evidence. K2 makes a failing run a real bug, and makes every negative
control meaningful.

---

## 4. Rust shape, Verus, and the Verus-to-Lean link

### 4.1 The verified kernel: `contract/src/spec.rs` (new; pure, no I/O, no async)

```rust
pub struct Session { pub proposal: u128, pub may_write: bool }
pub enum Holder { Session(u128), Custody(u128) }
pub struct Limits { pub max_record_bytes: usize, pub max_append_bytes: usize, pub quota_bytes: u64 }
pub enum Mut { Create(Genesis), Seal(Epoch), Append(Epoch, Lsn, Vec<Bytes>), Trim(Epoch, Lsn), End(Epoch, Lsn) }
pub enum Obs { Head(Mode), Read(Lsn, usize) }
pub enum Stream { Absent, Live(Live) }        // Live { log: Vec<(Epoch, Bytes)>, floor, sealed: Option<(Epoch, Holder)>, ended: Option<Lsn>, retained: u64 }
pub struct Decision { pub refusals: RefusalSet, pub success: Option<(Value, Delta)> }
pub enum Delta { Created, Sealed(Epoch, Holder), Appended(Lsn, Vec<(Epoch, Bytes)>), Floor(Lsn), Ended(Lsn) }

pub fn decide(limits: &Limits, s: &Stream, caller: &Session, m: &Mut) -> Decision;
pub fn apply(s: &mut Stream, delta: Delta);
pub fn permits(s: &Stream, caller: &Session, o: &Obs, r: &Response) -> bool;
pub fn effects(limits: &Limits, s: &Stream, caller: &Session, m: &Mut) -> Vec<Delta>;
pub fn view(s: &Stream, caller: &Session) -> Option<View>;

// Scalar factors that `decide` is built from. Verus-verified, linked one by one.
pub fn holds(sealed: Option<(u64, u128)>, epoch: u64, proposal: u128) -> bool;
pub fn decide_seal(sealed: Option<(u64, u128)>, epoch: u64, proposal: u128) -> SealDecision;   // Install | Same | Fenced
pub fn arg_ok(n: usize, any_record_too_large: bool, total: u64, limits: &Limits) -> ArgDecision;
pub fn decide_put(holds: bool, ended: Option<u64>, at: u64, floor: u64, head: u64,
                  identical: bool, room: bool) -> PutRefusals;                                 // bit set; empty = admit
pub fn decide_trim(holds: bool, through: u64, floor: u64, head: u64) -> TrimDecision;
pub fn decide_end(holds: bool, ended: Option<u64>, size: u64, head: u64) -> EndDecision;
pub fn decide_create(may_write: bool, created: bool, ended: Option<u64>) -> CreateDecision;
```

**Users of `spec.rs`:**
- **Reference journals** (`reference.rs`, `file.rs`). The shell is:
  `lock → decide → pick refusals.first() (a fixed but arbitrary order) → persist(Delta) (FileJournal) → apply → wake readers`.
  `FileJournal` persists `Delta`, not requests; this is a hard cutover with no compatibility.
  Each handle mints a fresh proposal. `reader(identity)` yields a `Reader`, and
  `handle_without_write(identity)` yields a `Journal` session with `may_write = false`, so G9 is
  testable on the reference.
- **Checker** (`conformance/history.rs`). It keeps `linearizable()`, `per_record` and the memoized
  search. Its model is `spec::Stream`. It adds H5 adoption and the H6 hint. The masks become a
  bitset. It gains `export(calls) -> String` (JSONL).
- **`Writer`.** It does not run `spec.rs`; it refines it (§3.5). Its caller-visible results pass
  through one pure function, `src/stream/proposer/outcome.rs::contract_outcome(replies, quorum)`.
  This is today's `map_refusal` and `refusal` (`proposer/mod.rs:223-284`), with `Unauthorized`
  and `Ended` made definite and `Fenced` carrying `tenure`.

### 4.2 Verus area `contract_spec` (new; the ninth area)

The area is `verification/verus/contract_spec/{area.json, laws.rs, proof.rs, README.md}`, with
`contract/src/spec.rs` as `production`.

| Verus law | Lean law |
| --- | --- |
| `decide_seal` installs iff `sealed = None ∨ e > e' ∨ (e = e' ∧ p = p')` | S5 |
| `holds` iff `sealed = Some((epoch, proposal))` | S6 |
| `arg_ok` refuses iff `n = 0`, `n > 4096`, a record is too large, or `n > 1 ∧ total > max_append` | S12, D2 |
| `decide_put` admits iff `holds ∧ floor ≤ at ≤ head + 1 ∧ (at ≤ head → identical) ∧ (at = head + 1 → room ∧ ended = None)`; each refusal bit iff its condition | S8–S11, S14 |
| `decide_trim`: `Advance(max(floor, t + 1))` iff `holds ∧ t ≤ head`; never `Full` | S4, S13 |
| `decide_end` admits iff `holds ∧ size = head ∧ (ended = None ∨ ended = Some(size))` | S14 |
| `decide_create` | S15, S17 |
| `decide`/`apply` meet `spec_decide`; `apply_extends_log`; `refused_has_no_success`; `append_is_fold_of_put` | S1, S3, S12 |
| `permits` equals `spec_permits`; `effects` equals `spec_effects` (as sets) | S16, H2 |

In `stream_proposer`, `contract_outcome` gains three laws:
- `definite_requires_quorum` (R2);
- `ended_requires_a_committed_end`;
- `unauthorized_is_definite`.

### 4.3 Links (`verification/link/specs.json`, `Equivalences.lean`, `controls.json`)

| Link | Verus spec | Lean definition | Translator needs |
| --- | --- | --- | --- |
| `link_holds` | `spec_holds` | `Contract.Spec.holds` | today's (`Option`, `u64`, `u128`) |
| `link_decide_seal` | `spec_decide_seal` | `Contract.Spec.decideSeal` | today's |
| `link_arg_ok` | `spec_arg_ok` | `Contract.Spec.argOk` | today's |
| `link_decide_put` | `spec_decide_put` | `Contract.Spec.decidePut` | today's |
| `link_decide_trim` | `spec_decide_trim` | `Contract.Spec.decideTrim` | today's |
| `link_decide_end` | `spec_decide_end` | `Contract.Spec.decideEnd` | today's |
| `link_decide_create` | `spec_decide_create` | `Contract.Spec.decideCreate` | today's |
| `link_contract_outcome` | `stream_proposer::spec_contract_outcome` | `Contract.Refinement.outcome` | today's |
| `link_contract_decide` | `spec_decide` | `Contract.Spec.decide` | enum and struct emission (`Mut`, `Decision`, `Stream`), `Seq` of pairs; shared with B2 §4.3 |
| `link_contract_permits` | `spec_permits` | `Contract.Spec.permits` | as above |
| `link_contract_effects` | `spec_effects` | `Contract.Spec.effects` | as above |

`verification/link/README.md` "Representations" already maps `Seq` to `List`, bytes to `UInt8`,
and field projections via `mappings.py` and `Bridge.lean`. The composed links need those
projections for `Session`, `Holder`, `Mut` and `Decision`. Each link gets one Verus-side and one
Lean-side control in `controls.json`, each of which must fail inside its named equivalence.

**The end-to-end chain:**
1. Verus proves that the Rust `decide`, `permits` and `effects` meet their `spec_` functions.
2. The link proves that those `spec_` functions equal the Lean `Spec` definitions.
3. Lean proves S, GC and K over `Spec`.
4. The Rust search loop in `history.rs` is held to the Lean checker by differential replay (§5.1).

The trusted base is the Rust search loop and the translator.

---

## 5. Evidence besides proofs

### 5.1 One history format, two checkers

- **Export.** `history::Call` gains `serde` (the crate already has a `serde` feature,
  `contract/src/lib.rs:28-29`). The following append each checked per-stream history as one JSON
  line to `$LOGKEEPER_CONTRACT_HISTORIES`, with the Rust verdict:
  - `conformance::run` on `MemoryJournal`, `FileJournal`, `Cluster::in_memory` and
    `Cluster::start`;
  - the simulator, for every seed of `LOGKEEPER_SIM_SEEDS`;
  - RTDB's `stream_journal_conforms_to_the_contract`.
- **Replay.** `verification/lean/run_contract_histories.py` feeds each line to
  `lake exe contract-check` and requires the same verdict. A disagreement in either direction
  fails CI and prints the history. By K1, a Lean `true` proves that run linearizable.
- **Golden corpus.** `verification/contract/golden/{good,bad}/*.jsonl`, each `bad` file naming the
  GC theorem it violates:
  - the D5 adoption run: good;
  - a `Fenced{current = e + 2}` from an incomplete seal: good (H6);
  - a restart at the same epoch whose seal succeeds: bad (GC3);
  - a lone record above `max_append_bytes`: good (D2);
  - a stale-floor oversized batch answered `Trimmed`, and the same answered `TooLarge`: both good;
  - an adoption placed after a returned higher seal: bad (GC3).

### 5.2 Simulator additions (`src/stream/keeper/simulation/`)

- Batch appends of 1–4 records, with `crash_during` and reply loss (closes D11).
- A restarted writer with the **same identity** and a new session (D1 against the `Writer`).
- `end` racing an append and a seal, and `create` after `end`.
- `head(Acknowledged)` after the writer's handle is dropped and its keepers' replies are lost
  (the G13.3 probe, with a deadline).
- The D5 schedule, forced (see the golden file).
- Custodian seals recorded as `custody` holders with their tenure, replacing `external_seal`.

### 5.3 Negative controls (each must fail at a named law)

**Implementation controls** (`conformance/tests.rs`). The existing `Broken` faults are kept and
mapped to laws in a table in `contract/README.md`. `ForgetTombstone` becomes `ForgetEnd`. These
faults are new:

| Fault | Fails |
| --- | --- |
| `ResealByIdentity` | `restarted session is fenced` (GC3, D1) |
| `BothSealersWin` | `commissioning race` (S5; RTDB `db/src/journal.rs` `commission`) |
| `UnauthorizedAsUnavailable`, `ReaderMutates` | `reader cannot mutate` (S17) |
| `StaleWriterConfirmed` | `writer confirmation` (S16 `mine`) |
| `AckHeadBelowAck` | `cold head after writer loss` (GC7) |
| `EndIgnoresHead`, `AppendAfterEnd` | `lossless end` (S14) |
| `RecreateEnded` | `abandon` (GC9) |
| `WrongRetainedBytes` | `retained view` (S16) |
| `PollPastEnd` | `ended read does not wait` (G13 probe) |
| `LoneRecordByteLimit` | `lone record` (D2) |
| `FencedAfterCommit` | GC4 |
| `NonPrefixUnavailable` | GC5 |

The fixtures get `max_append_bytes < max_record_bytes`, a fourth handle with the same identity
as client 1, and a `may_write = false` handle.

**History mutations** (`run_contract_histories.py --controls`). Each takes real recorded
histories and mutates one row. Both checkers must reject:
1. flip one byte of one page record (GC1);
2. turn an `Unavailable` append into `Fenced` when a later page shows its record and no other
   call wrote it (GC4);
3. make two equal-epoch seals from different sessions both `Ok` (S5);
4. lower a `head` below an earlier `Ok(last)` (GC7);
5. set `page.floor > from` without `Trimmed` (S16);
6. add an `Ok` append that adds a record after an `Ok` `end` (GC9);
7. turn a divergent retry's `Conflict` into `Ok` (S10);
8. set `mine = true` on a head by a fenced session (S16);
9. set `retained_bytes` off by one (S16);
10. drop the middle record of a placed `Unavailable` batch (GC5).

**Checker controls** (tests in `history.rs`). Each mutates the checker and must change the
verdict on its named corpus file:
- drop the real-time mask;
- drop the `Unavailable` effect branch;
- drop H5 adoption (rejects the D5 file);
- make H5 ignore "no returned higher seal" (accepts the bad adoption file).

**Spec controls** (Lean side). Each mutation of `Spec.lean` must break its theorem:

| Mutation | Must break |
| --- | --- |
| `decideSeal` accepts `e = e' ∧ p ≠ p'` | S5, GC3 |
| `decidePut` drops `at ≤ head + 1` | S11, S2 |
| `decideTrim` sets `floor := t + 1` unconditionally | S4 |
| `decidePut` ignores `ended` | S14, GC9 |
| the identical-retry check compares bytes but not epoch | S9, S10 |
| `argOk` drops `n > 1` | the D2 witness |
| `permits Acknowledged` drops the shadow bound | S16 |
| `split` lets a definite refusal place a record | GC4 |

**Rust source controls** (`contract_spec/area.json`):
- `<` for `<=` in `decide_seal`;
- drop the epoch from `identical`;
- drop `n > 1` from `arg_ok`;
- allow `through > head` in `decide_trim`;
- drop the `ended` check in `decide_put`;
- make a refused `decide` mutate.

Each must fail its `ensures`. The same mutation applied to a reference journal must fail
conformance.

**`Writer` controls** (simulator):
- in `contract_outcome`, return `Fenced` on one fenced reply instead of a quorum;
- in `head`, return the local tail instead of the confirmed index.

Each must make at least one seed's history fail both checkers.

---

## 6. Implementation steps

Each step owns its files exclusively. No gate runs on this disk; gates run on the qualification
host or in CI.

| # | Files owned | Work | Gate |
| --- | --- | --- | --- |
| K0 | — | Owner decisions OD-C1…OD-C8, plus GL OD-4, OD-5, OD-6, OD-7, OD-9 and B2 OD-T4 | Recorded in `verification/kernel/` |
| K1 | `verification/lean/Logkeeper/Contract/{Types,Spec,Laws}.lean`, `Logkeeper.lean` (imports) | State, decisions, `permits`, `effects`, S1–S17 | `lake build` with warnings as errors; `#print axioms` shows only `propext`, `Classical.choice`, `Quot.sound`; every Lean spec control fails at its theorem |
| K2 | `Contract/{History,Guarantees,Check,Witness}.lean`, `verification/lean/contract_check.lean`, `lakefile.toml` (exe) | `Linearizable` with H1–H7, GC1–GC9, checker, K1–K3 | All proved; `Witness.lean` guards pass; the three `history.rs` unit histories give the same verdicts |
| K3 | `verification/contract/golden/**`, `verification/lean/run_contract_histories.py` | Corpus and runner | Every `good` file is accepted; every `bad` file is rejected and names its GC |
| K4 | `contract/src/{lib.rs, spec.rs (new), reference.rs, file.rs, file/*}`; delete `contract/src/{state.rs, key.rs}`; `contract/README.md` | New trait (§2.2), sessions, `spec.rs`, `Ended`, `Unauthorized`, `Full`, `Page.ended`, `Delta` persistence | `cargo test -p journal-contract --all-features` green |
| K5 | `contract/src/conformance/{mod.rs, history.rs, tests.rs}` | Checker on `spec`, H5/H6, bitset masks, export, new directed checks and faults | Every fault fails at its named check; Rust and Lean verdicts agree on the corpus and on 24 seeded histories × 2 references |
| K6 | `verification/verus/contract_spec/**`, `verification/verus/run.py` (area list), `verification/link/{specs.json, Equivalences.lean, controls.json, mappings.py, Bridge.lean, translate.py, inventory.md, README.md}` | Verus laws; the eight scalar links now; the three composed links once B2's translator work lands | `verus/run.py contract_spec` green with every control failing; `link/run.py` green with every new control failing inside its equivalence |
| K7 | `src/stream/writer/{mod.rs, head.rs, read.rs}`, new `src/stream/proposer/outcome.rs` (from `proposer/mod.rs:223-284`), `src/stream/testing/fault_journal.rs` | `Writer` implements `Reader + Journal`; folds the four head reads and `close`/`close_at`/`delete`; deletes `SealPolicy`, `trim_with_bookmark` and `mark_replay` from the surface. The `End` link and keeper rules belong to boundaries 1 and 3; this step consumes them | Conformance green on `Cluster::in_memory` and `Cluster::start`; `stream_proposer` green with the `contract_outcome` laws and their controls |
| K8 | `src/stream/keeper/simulation/{mod.rs, combined.rs, recovery.rs, repair.rs}` | Session recording, batches, restart, `end`, acknowledged head after loss, D5 schedule, custody holders, export | All seeds pass both checkers with identical verdicts; the history and `Writer` controls are rejected by both |
| K9 | `Contract/Refinement.lean` | `KernelLaws`, R1; R2 as a statement linked to `contract_outcome` | R1 with no `sorry`. The instantiation by boundary 1 is tracked as open until its generic-`n` model lands, then closed |
| K10 | Delete `Kernel.lean`; trim `JournalRefinement.lean` to nothing after boundary 1's `Kernel/Quorum.lean` exists; re-point `PrefixAgreement.lean`; retire `StreamWriter.delete_quorum_blocks_live_quorum` and the delete theorems in `StreamRpc.lean`; `verification/formal-inventory.md`; TJ §6.1, §10.1, §10.3, §16 | Retire, then re-document. FI gains "Contract spec: shipped-linked (`contract_spec`)", "Checker: sound and complete (K1, K2)", "Writer refines contract: modeled (R1), replayed (K8)", and a 9-area Verus count | `lake build` green after the deletions; every name FI and TJ cite exists (one grep each) |
| K11 | RTDB `rust/crates/journal-logkeeper`, `db/src/journal.rs`, `db/src/replay.rs` and the callers in D7/D8 (RTDB repository; separate owner) | Adapter: `head(mode)`, `end`, `Ended`, `Unauthorized`, `Reader` for the attester, no bookmark, quota from the view; audit the 83 `NODE_1_IDENTITY` handles in `db/src/multi/tests.rs` for restart-at-same-epoch assumptions | RTDB's own gates, against a pinned Logkeeper `main` SHA |

Dependencies:
- K1 to K3 depend on no code and can start at once.
- K4 and K5 depend on K1.
- K6 depends on K1 and K4.
- K7 depends on K4 and on boundary 1's `End` link and B2's tenure.
- K8 depends on K2 and K7.
- K9 depends on K2.
- K10 depends on K9 and boundary 1.
- K11 sequences after K7, because K7 removes the API that RTDB calls.

---

## 7. Owner decisions

Each of these changes an existing product guarantee or contract.

**OD-C1. The Lean contract model is the single source of truth.** This turns TJ §10.1 from
prose into "the text summarizes `Contract/Spec.lean`", and deletes `state.rs` and the checker's
`Model`.

Options:
- (a) Keep the prose plus the Rust checker.
- (b) A Lean model, a Verus-linked Rust `spec.rs` used by both references and the checker, and a
  proved Lean checker as an independent oracle.

**Recommend (b).**

**OD-C2. A handle is a session, and the session owns the seal (G2.4).** This changes
reference-journal behaviour.

Options:
- (a) Fence by identity, as the references and the checker do today.
- (b) Fence by session: each handle mints a proposal.

**Recommend (b).** It is what TJ §10.1, the `Writer` and RTDB §4.2 already state. The only
risk is RTDB tests that mint a second handle with the same identity and expect its re-seal to
succeed. Those tests encode behaviour production never had (D1).

**OD-C3. Seal adoption is part of the contract (clarifies G2; settles D5).**

Options:
- (a) A strict specification: an `Unavailable` mutation may take effect only while its own
  epoch holds the seal. This needs a read index that never returns `h` while an adoptable
  `h + 1` exists, meaning a fresh observer must sample a quorum that intersects every promise
  majority. That costs latency, and the protocol does not do it today (TJ §6.2).
- (b) H5: a pending `Unavailable` mutation may take effect immediately before a later
  higher-epoch seal step, until a higher seal has returned.

**Recommend (b).** It is TJ §5.4's own rule ("anything a successor may adopt reports
`Unavailable`"). G2 already constrains only seals that return. RTDB already treats
`Unavailable` as "any prefix may have committed" (RTDB §4.2). Boundary 1 should state in its
model whether adoption can occur. If it cannot, H5 is dead weight but harmless.

**OD-C4. Refusals form a set; `Fenced` payloads are hints.**

Options:
- (a) One fixed precedence and an exact `Fenced.current`.
- (b) Any refusal whose condition holds at the LP is correct, and argument refusals hold in
  every state. `Fenced { current, tenure }` is bounded by H6.

**Recommend (b).** (a) cannot be implemented by a quorum writer (D3, D4), and RTDB reads
`current` only as a lower bound for its next epoch.

**OD-C5. `head(mode) -> View` in the trait, with normative `retained_bytes` and `quota`.** This
is GL OD-5 at the contract level, combined with GL OD-9(b).

Options:
- (a) Keep `head -> Lsn` in the trait, with `View` only on the `Writer` (today's split, D8).
- (b) `View` in the trait, with `retained_bytes` advisory (GL row 28).
- (c) `View` in the trait, with `retained_bytes = retained(log, floor, head)` exact for the view's
  own `(floor, head)`, and `quota` the stream's quota.

**Recommend (c) if the owner takes GL OD-9(b), and (b) otherwise.**
- Under OD-9(b), `Full` is decided against exactly this quantity, so exposing it costs nothing
  and lets RTDB predict `Full`. RTDB's residence check fails closed without it
  (`db/src/multi.rs:321-330`). The RTDB binding's `stream_quota_bytes` then goes away.
- `mine` replaces GL G5's raw `proposal`, which keeps sessions opaque. `tenure` is B2 OD-T4.

**OD-C6. `end(stream, epoch, size) -> ()`, conditional on `size == head`.** This refines GL
OD-4's `end(stream, epoch) -> Lsn`, and replaces `delete`, `close` and `close_at`.

Options:
- (a) `end(stream, epoch) -> Lsn`, ending at whatever head the seal holds.
- (b) `end(stream, epoch, size)`: `Conflict { head }` if `size` differs, `Ended { z' }` if
  already ended elsewhere, idempotent at the same `size` (including from a new session after it
  re-seals). `seal` and `trim` stay allowed after `end`. Deletion is `end` followed by
  `trim(size)`. `create` of an ended genesis returns `Ended`.

**Recommend (b).**
- It gives `end` the same exact-outcome shape as `append`'s `at` (G3).
- It is RTDB's lossless-cut rule ("An exact retry adopts a recorded cut and a mismatch fails",
  RTDB §4.2).
- It removes the epoch-free paths that today let any writer identity end a live stream (D7;
  RTDB §4.4 "Trust change").
- RTDB's three operator callers become a seal-then-end sequence.

**OD-C7. Access: split the trait and add a definite `Unauthorized`.**

Options:
- (a) As today: one trait, and `Unauthorized` reported as `Unavailable`.
- (b) A trait split only.
- (c) A `Unauthorized` error only.
- (d) Both (b) and (c). `Unauthorized` is definite only from a quorum of equal refusals.

**Recommend (d).** The split stops the attester from compiling a mutation. The error stops a
mis-provisioned writer from being told "the outcome is unknown" forever (D6). B2 already adds
the keeper-side role refusal.

**OD-C8. Small contract changes.**
- **`Full` loses its `floor` payload.** It has 0 RTDB readers.
- **`Page` gains `ended`**, and a read on an ended stream with `from > size` returns at once
  (RTDB W5).
- **`Corrupted` counts as `Unavailable` in the specification.** It fails any run with healthy
  keepers.

**Recommend all three.**

**Not owner decisions, but recorded:**
- **The lone-record limit follows TJ §6.1.** Only the reference is wrong (D2).
- **`seal` keeps returning `Lsn`** (row 7).
- **An identical retry matches payload and epoch** (row 16).
- **`FileJournal` is kept** as a shell over `spec.rs`, because RTDB tests use it.
- **Proof obligations this boundary adds:**
  - K1–K3 and GC1–GC9;
  - Rust/Lean checker agreement on every CI history;
  - R1 and R2, with boundary 1's instantiation of `KernelLaws` as a hard dependency;
  - boundary 1 should say whether H5 adoption occurs in its model.
