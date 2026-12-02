# Boundary 4: keeper durability, "WAL to reply" (proof-first draft)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d`, read-only. Lens: proof-first.
Inputs: `verification/kernel/00-guarantees.md` (**GL**), `verification/target-journal.md`
(**TJ**), `verification/formal-inventory.md` (**FI**), and the code and proofs cited inline.
Everything below was read in the files named. Inferences are marked *(inferred)*.

---

## 0. The finding in one page

Today the protocol proofs *assume* this boundary, and the boundary proves only its pieces.

- **What the protocol model assumes.** `StreamIO.lean` treats a keeper delivery as one atomic
  step, "decide, make the effect durable, then reply" (`StreamIO.lean:322-325`, `Next.deliver`).
  It treats a restart as a stutter: `| restart {s k} : Next s (.restart k) s`
  (`StreamIO.lean:365-366`). `DurableAcceptor` assumes the same thing (votes and promises only
  grow, `DurableAcceptor.lean:152-163`). Every G1/G2 proof inherits those two premises.
- **What this boundary proves today.** The proofs are byte-level and order-level:
  - frame, word and durable-end codecs (Verus `stream_wal`, 93 functions; FI row J6);
  - the replay guard `replayable_prefix` ↔ `StreamWAL.durablePrefix`;
  - the per-stream scan and quarantine filter (`StreamWAL.lean:183-295`);
  - the checkpoint rotation (`StreamWAL.lean:391-462`);
  - the reply gate.

  The reply gate (commit `5da3ee90`) is weak. `RoundPublicationOrder` is equality with one
  constant six-event list (`StreamWAL.lean:332-344`), and the link fills that list in by regex
  over source text (`verification/link/stream_wal.py:96-117`, `round_publication_events`). It
  shows that the source *spells* the calls in order. It does not show that a released reply
  is a statement about state that survives a crash. FI still marks J5 as "Modeled" (FI:47).
- **The missing theorem** is a refinement. The concrete keeper refines the atomic durable
  keeper that `StreamIO` assumes. The concrete keeper has volatile memory, rounds of frames,
  a segment sync, an atomic end marker, checkpoints, crashes at any point, recovery and
  quarantine. "Refines" means:
  1. every released reply is the reply of an abstract `deliver`;
  2. every crash-and-recover is either an abstract `restart` (a stutter), or a stutter
     followed by abstract `lose k` for the quarantined streams;
  3. unreplied durable work maps to `deliver` steps whose packets were dropped.

  Once that is proved, `restart` in `StreamIO` is no longer an assumption. It becomes the
  conclusion of a theorem.
- **The minimal kernel is generic.** It does not need to know what Seal or Append mean. It
  is a durable, round-atomic, stream-demultiplexed log of opaque entries over *any*
  deterministic per-stream transition `apply : σ → Entry → σ`. A reply gate sits on top. The
  shipped code already has the shape that makes this true:
  - one transition for live and replay: "Apply an admitted WAL entry. Replay uses the
    identical transition." (`src/stream/keeper/state.rs:1617-1618`);
  - every reply of a round is held until `write_round` returns
    (`src/stream/keeper/mod.rs:1271` before `:1307`);
  - any I/O error ends the engine, with no further replies (`mod.rs:160-165`, `?` throughout
    `round`).
- **The work** is to make that shape *the* verified object: a sans-IO `RoundGate` machine, an
  abstract disk with the TJ §15.1 premises as hypotheses, and a whole-step Verus↔Lean link.
  The constant-list and regex link are then retired.
- **Six facts in the code** the proofs must account for, which no current law covers:
  1. **The live and replayed requests differ by construction order.** The WAL logs
     `logged(request)`, which strips a Sync's leaves (`mod.rs:468-481`, `:1217`). The live
     path applies `work.request` only after `std::mem::take(leaves)` (`mod.rs:1249`, `:1255`).
     So "applied = logged" holds only because of statement order. The kernel must apply the
     logged value.
  2. **Volatile fields sit inside the replayed state.** `touched: Instant` is set inside
     `apply` (`state.rs:571-573`, `:1630`). `signed`, `changed` and `damaged` sit in `Stream`
     (`state.rs:560-578`). Recovery equals live state only on a *durable projection* `π`, and
     `π` is not named anywhere today.
  3. **Kept shares are state that is not in the WAL.** `sign` stores shares in stream state
     and marks the stream dirty: "Checkpoints persist the kept shares; a restart before one
     signs again" (`mod.rs:1413-1416`). That is sound only as a regenerable cache. It needs
     its own law.
  4. **A failed ledger fill does not stop the Synced reply.** Fill failures are ignored
     (`let _ = self.ledger.fill(..)`, `mod.rs:1284-1292`), and the complete-Sync `Synced`
     reply is still released. Today the admission *signature* is what carries "the joiner
     holds the leaves". `round::admission(.., complete)` is called at `mod.rs:1396-1404`.
     GL #16 deletes that signature and keeps the acknowledgement. The acknowledgement then
     needs a durability law of its own (OD-D5).
  5. **A durability knob can break A-store.** `SyncMode::Fsync` is a production transport
     field (`src/stream/transport.rs:97`, installed at `:159`). On Apple it "leaves the data
     in the drive's write cache" (`keeper/durability.rs:9-26`). Separately, `F_FULLFSYNC`
     returning `ENOTSUP/EINVAL/ENOTTY` silently falls back to `fsync` (`durability.rs:118-133`).
     Either one voids A-store with no signal (OD-D1).
  6. **Two recovery algorithms, one model.** Rust replay is a single pass: it applies a
     stream's frames, then drops the stream when a later frame turns out damaged
     (`wal.rs:1093-1199`, then `states.remove` at `wal.rs:597-600`). The Lean model filters
     first and scans second (`StreamWAL.quarantine`, `:244`). They agree, but nothing proves
     it.

---

## 1. Guarantees delivered and assumptions

This boundary delivers the **keeper-local half** of these guarantees. The quorum halves
belong to the writer/proposer boundaries.

| G | What this boundary owes (per keeper `K`, per stream `X`) |
| --- | --- |
| **G4** | A `Synced`/`Appended`/`Sealed` reply from `K` is released only after the entries it reports are durable on `K` and covered by recovery. A joiner's acknowledgement implies that its retained records *and* its leaves below the floor are durable (OD-D5). This is the "durable on a majority" premise the writer's ack rule consumes. |
| **G1** | No keeper rewinds. After any crash, `K`'s recovered state for `X` extends everything `K` ever reported for `X`, or `X` is `Gone` on `K`. Positions on `K` are never rewritten by recovery. |
| **G2** | Promises survive restarts. A `Sealed` reply (promise, epoch, proposal, identity) is durable before release. The proposer identity is replayed only for a Seal entry (`replay_routes`, `wal_replay.rs:66-73`). That makes "a same-epoch restart is fenced" a durable fact. |
| **G3** | `Unavailable` means some prefix committed. A request that got no reply because of a crash or I/O error has either no durable effect or its whole entry's effect: frames are entry-atomic through fragmentation, and rounds are atomic through the end marker. Never half an entry. |
| **G6** | The floor recovered on `K` is at least every floor `K` reported. Trim durability is gated like any mutation. The ledger frontier covering trimmed records is durable before the trim is decided (`ledger.rs:211-221`). |
| **G8** | An `End` entry is durable before its reply, through the same gate. No special path (see §2.4). |
| **G11** | `Gone` (quarantine) is absorbing and durable before service. A survivor's certified cut and its certificates are durable state, replayed exactly. Own shares are a cache (law D9). |
| **G13** | Fail-stop is visible. After an I/O error no reply is released, and the process leaves service (OD-D4). The replay bound stays finite: 256 MiB plus one admission (TJ §15, last paragraph). |
| **G14** | Damage becomes "member lost for `X`": quarantine → `NotFound` → restoration. The online half (scrub/read damage → quarantine) is new (OD-D2). |

Assumptions, as in GL §1:

- **A-crash**: crash at any instruction, any I/O call may fail.
- **A-store**: the TJ §15.1 premises, plus the single CRC premise of TJ §15.1 (last paragraph).
- **A-loss(f)**: a quarantined `(K, X)` is one lost member of `X`'s ensemble.

The boundary uses **no** A-crypto, A-keys, A-clock or A-sync for safety. CRC is an integrity
check, not a cryptographic one. The kept-share cache law (D9) uses only determinism of
signing, not unforgeability.

fsync semantics stay a premise, as instructed. In Lean they appear as fields of a
`StoragePremise` structure taken as a hypothesis, never as `axiom`. This keeps the link
runner's axiom audit (`propext`, `Classical.choice`, `Quot.sound`;
`verification/link/README.md`) clean.

---

## 2. The minimal kernel

### 2.1 State

Per keeper. The kernel is generic over the per-stream state `σ`, an opaque entry type `E`,
and a deterministic `apply`.

```
σ           -- per-stream durable state; the Rust `Stream` restricted by π (2.3)
apply : σ → E → Except Fault σ           -- Stream::apply on the logged entry
Image  := StreamId → σ                   -- init = fun _ => σ₀
Life   := Live σ | Gone                  -- Gone = quarantined, absorbing

RoundGate {                              -- volatile, sans-IO, verified
  image    : StreamId → Life             -- = recovered ⊕ fold of admitted rounds
  open     : Option { frames, end, held : List Held }   -- at most one unreleased round
  durable  : (segment, end)              -- last published end
  failed   : Bool                        -- absorbing
}

Disk {                                   -- abstract; physical premises are hypotheses
  segments : seq → { written : Bytes, synced : Nat, end : Option Nat }
  index    : Option Checkpoint           -- INDEX → row log prefix → packs (immutable)
  lost     : Set StreamId                -- DATA/QUARANTINE
}
```

### 2.2 Primitives (exact signatures)

The kernel has five verbs. Everything else in `keeper/{wal,checkpoint,ledger,offline}.rs`
is either one of these, a codec under them, or shell.

```rust
// keeper/gate.rs — sans-IO, Verus-verified. No std::fs, no tokio, no Instant.
pub(super) enum Event { Planned(RoundPlan), Written, Synced, Published { seq: u64, end: u64 },
                        IoError, Damage(StreamId) }
pub(super) enum Effect { Write(Round), SyncSegment, PublishEnd { seq: u64, end: u64 },
                         PublishLost(BTreeSet<StreamId>), Release(Vec<Held>), Stop }
impl RoundGate {
    /// The only transition. Pure; returns the effects in the order the shell must run them.
    pub fn advance(&mut self, event: Event) -> Effects;
}

// keeper/gate.rs — pure planning: decide + apply in arrival order, per-stream FIFO.
pub(super) fn plan_round(image: &mut Image, pending: &mut VecDeque<Work>,
                         budget: RoundBudget, packs: &PackView) -> RoundPlan;
//   RoundPlan { frames: Round, held: Vec<Held>, deferred: Vec<Work> }
//   Every mutation is applied as `apply(state, decode(entry))`: the value the WAL holds.

// keeper/wal.rs — recovery, a pure function of disk bytes (+ one shell write, below).
pub(super) fn recover(disk: &DiskView) -> Result<(Image, BTreeSet<StreamId>), Refused>;

// keeper/wal.rs — quarantine, the only way a keeper loses a stream.
pub(super) fn quarantine(lost: &mut BTreeSet<StreamId>, x: StreamId) -> Effect /* PublishLost */;

// keeper/checkpoint.rs — snapshot/load. Packs are written once and never mutated.
pub(super) fn snapshot(x: StreamId, s: &σ) -> Row;   pub(super) fn load(row: &Row, packs) -> σ;
```

The shell (§4.2) owns the files, the threads and the clock. It executes `Effects` in order
and feeds back exactly one event per effect: `Written`, `Synced`, `Published` or `IoError`.

### 2.3 The durable projection `π` (a definition, not a mechanism)

`π(Stream)` = `view` (with OD-6 fields removed), `chain`, `deleted`→`ended`, `departed`,
`records` (metadata and bytes), `staging`, `bytes`.

These fields are excluded, and the exclusion is checked by type:

- `touched` and `idle_ms`: move to a volatile `Activity` side table in the shell (G14's
  `idle_after` reads it);
- `signed`;
- `changed` (a watch sender);
- `damaged` (deleted with `Damaged`/`Restore`);
- kept shares (a cache, law D9).

`σ` *is* `π(Stream)`. The Rust split is `Stream { durable: σ, volatile: Volatile }`, and
`apply` takes `&mut σ` only.

### 2.4 Deleted, merged, moved out (this boundary's files)

| Mechanism | Where | Verdict | Why (G-id) |
| --- | --- | --- | --- |
| Timed stage packs, `LKSTAGED`, `stage_writer`, `stage_round`, `waits_for_stage`, `stages.retire/reap` | `mod.rs:513-520, 697-756, 905-955, 1274-1276, 1327-1334`; TJ §8 "Timed stages" | **Delete** (GL #1 moves the protocol to RTDB) | A second durable store with its own reply rule ("bound durable before the corresponding reply"). Without it the keeper has **one WAL and one gate**. |
| `SampleClock`, `clock_queries`, clock join set | `mod.rs:705-740, 1312-1325` | **Move out** to G12 `stamp` (GL #3) | Touches no stream state; it is not a durability concern. |
| `HeadShare` observation path after `sign` | `mod.rs:1313-1326, 1340-1366` | **Fold** into observe replies (GL #7) | One fewer reply class released outside the round's `held` list. |
| `Restore`, `Damaged`, `restorations`, `rotating_restorations`, scrub marks | `mod.rs:967-985, 793-797`; `restore.rs`; TJ §15 "Restore" | **Delete** (GL #15) | Replaced by online quarantine (OD-D2). That removes the only reply gated on a *checkpoint* instead of a round. |
| `deletions`, `rotating_deletions`, the `erased` field, `Deleted`-append wait, delete-forces-rewrite | `mod.rs:1046-1066, 1300-1306, 786-792, 815-827` | **Delete** (GL #8: `End`, retention by G6) | Replies gated on *file erasure* are a second gate. G8 needs only the `End` entry to be durable. Physical reclamation is background, and RTDB does cryptographic erasure (TJ §15). |
| `SealPolicy` / `seal_allowed` | `mod.rs:70-90, 1027-1030` | **Delete** (GL #12) | Removes a parameter from `decide`. |
| Ledger fill failure ignored before a complete `Synced` | `mod.rs:1284-1292` | **Merge** into the gate | OD-D5. |
| Regex projection `round_publication_events` and the constant-list `RoundPublicationOrder` | `link/stream_wal.py:96-117`; `StreamWAL.lean:326-344` | **Retire** after step S4 | Replaced by the `RoundGate.advance` whole-step link. A source-order regex can no longer drift, because the shell is a generic executor. |
| `SyncMode` (production config field) | `transport.rs:97, 159`; `durability.rs:20-89` | **Delete** in production | OD-D1. |
| `offline.rs` inspect/verify/forget | `offline.rs:244, 312, 453` | **Layer** (ops). Must call the same `recover`. | Already opens "as the keeper does at startup" (`offline.rs:5-9`). `forget` = `quarantine` plus chain retention. One function, not two. |
| `keeper forget` / `Lost` role | `offline.rs:35-37` | **Merge** with `Gone` | Same abstract action, `lose k`. |
| `KEEPER` identity file, `LOCK` flock | `wal.rs:526-575` | **Keep** (shell) | A lost disk is a new identity (A-store). |

---

## 3. Core laws, ready to become Lean theorems

Notation:

- `R₁, R₂, …` are the rounds the gate admitted, each a list of entries `Eᵣ` and held replies
  `Hᵣ`.
- `fold(R₁..Rⱼ)` is `Image` after applying all entries of those rounds in frame order.
- `rel` is the highest round whose `Release` effect ran.
- `wr` is the highest round whose `Write` effect ran.
- `crash(d, d')` is the crash relation the storage premises allow.

### 3.1 The gate (sans-IO machine; Verus-proved, Lean-linked)

- **D1 `release_after_publish`.** In every trace of `RoundGate.advance`, `Release(Hᵣ)` is
  emitted only by the step that consumes `Published{seq, end}`, with
  `end = round_end(start, |frames(Rᵣ)|, limit)`, after `Synced` for the same round. For an
  empty round, it is emitted only once every earlier round has been released.
- **D2 `held_reply_is_of_admitted_image`.** Every `h ∈ Hᵣ` equals
  `answer(fold(R₁..Rᵣ₋₁) ⊕ prefix_i(Eᵣ), reqₕ)`, where `i` is its arrival index.
  Consequently every released reply is a function of an image that is a prefix of the
  durable entries.
- **D3 `failed_is_absorbing`.** After `IoError`, `advance` emits only `Stop`. It never emits
  `Release`, `Write` or `Publish*` again. This is fsyncgate-safe: no retry of a failed sync.
- **D4 `one_open_round`.** At most one round is unreleased. Round `r+1` is planned only after
  `Release(Hᵣ)`. *Today rounds are strictly sequential (`mod.rs:864-878`); a future pipelined
  shell must refine the same machine with in-order release.*

### 3.2 Crash and recovery (generic over σ, apply)

- **D5 `recover_is_round_prefix`.** Assume `StoragePremise`, a disk `d` reachable by
  executing the gate's effects, and `crash(d, d')`. Then
  `recover(d') = ok (img, lost)`, and for some `j` with `rel ≤ j ≤ wr`:
  `∀ X ∉ lost, img X = fold(R₁..Rⱼ) X`.

  The proof composes three existing results:
  - `durablePrefix` (`StreamWAL.lean:312`) with `unpublished_suffix_is_outside_replay`
    (`:322`);
  - `encoded_frame_replays` (`:353`);
  - `torn_tail_keeps_complete_entries` (`:208`).

  Two new lemmas complete it. "The marker is published only after the sync" gives
  `end ≤ synced`. "Rename is atomic" gives an old-or-new marker (`end ∈ {end_{j-1}, end_j}`).
- **D6 `rounds_are_atomic`.** A corollary of D5: `j` is a round count, never a frame count.
- **D7 `entries_are_atomic`.** A fragmented entry changes the image exactly in the round of
  its last fragment, live and in replay. Existing pieces: `incomplete_entry_is_discarded`,
  `continued_fragments_finish_after_rollover`, `fresh_segment_discards_incomplete_entries`
  (`StreamWAL.lean:276-295`). New: the live side, `plan_round` applies only when
  `last = (end == entry.len())` (`mod.rs:1229-1255`).
- **D8 `live_equals_replay`.** `plan_round` applies `decode(encode(logged(req)))`, and
  `decode ∘ encode = id` on logged requests. This is the generic statement. Its Append
  instance is `stream_append_wire`; the general request codec is the gap.
- **D9 `kept_shares_are_cache`.** A kept share is a signature over a statement that is a
  function of `π`-states at or below the current durable image. Losing all kept shares (any
  crash before a checkpoint) changes no reply's truth. *Statement only; signature validity is
  G10's.*
- **D10 `recovered_extends_reported`** (the G1/G2 consequence). For every reply `K` released
  about `X`, and every later recovery with `X ∉ lost`, `π(img X)` dominates the reported
  view: promised, synced, tail, head, floor and chain head are all `≥`, and the records at
  reported positions are identical. Proof: D2 + D5 + monotonicity of `apply` on those fields
  (the keeper-rules boundary owns that lemma).

### 3.3 Quarantine (damage costs one stream)

- **D11 `damage_classification`.** A frame inside the published range is exactly one of:
  - `Intact`;
  - `Lost X`, when the header check over `(len, stream, flags)` holds and the body CRC
    fails;
  - `Stop`, which covers every other case: a failed header check, a damaged continuation
    marker, a short segment, a bad marker.

  The constructor `StreamWAL.Frame.lost` exists (`:171`), but `byteFrame` (`:347`) maps
  every undecodable chunk to `.damaged`. It must gain the `lost` case, decided by the shipped
  `damaged_stream` (`wal.rs:261-267`).
- **D12 `single_pass_eq_filter_scan`.** The Rust one-pass replay is equal to
  `scan ∘ quarantine` (`StreamWAL.lean:183, 244`) on every stream outside `lost`. The
  one-pass replay applies, then removes at the end (`wal.rs:1117-1126`, `:597-600`). This is
  new, and it closes fact 6 of §0.
- **D13 `quarantine_keeps_intact_streams`** (exists, `StreamWAL.lean:254`) and
  `replay_reads_only_its_stream` (exists, `:379`). Keep both.
- **D14 `lost_is_monotone_and_published_first`.** For any recovery, `lost_prev ⊆ lost`, and
  `PublishLost(lost)` precedes the first `Release` after recovery
  (`wal.rs:601-608` before serving). Online `quarantine(x)` emits `PublishLost` before any
  `NotFound` for `x`. A damaged `QUARANTINE` file means `Refused`.
- **D15 `gone_refines_lost_member`.** In the refinement, quarantining `(K, X)` maps to the
  abstract `lose K` on `X`'s model. After it, every request to `K` for `X` maps to `refuse`.
  `NotFound` carries no promise, vote, acceptance or share (TJ §15.2 point 2), so it is not
  a `Reply` constructor of `StreamIO`.

### 3.4 Checkpoint and ledger

- **D16 `checkpoint_transparent`.** For every crash point of a rotation, `recover` through
  `INDEX → rows → packs → WAL suffix` equals `recover` over the full WAL.

  The structure exists: `reopen_recovers_each_stream` (`StreamWAL.lean:445`) and
  `crash_recovers_across_index_rename` (`:598`). It is stated over an abstract `boundary`
  that is assumed to equal the snapshot.

  The new obligation is `load(snapshot(s)) = s` on `σ`, the semantic row round trip. Today
  only the byte formats are verified, in the `stream_wal` checkpoint codecs (FI J6).

  Precondition, which the shell checks today in `maintain`: no entry is mid-fragment at the
  boundary (`mod.rs:815-821`).
- **D17 `retire_after_publish`.** A WAL segment or pack is removed only after an `INDEX` that
  covers it is durable. This exists as `Ordered`/`publication_ordered`
  (`StreamWAL.lean:514-540`), linked by regex (`stream_wal.py:30-93`). Restate it over a
  `CheckpointMachine` that has the same effect/event shape as `RoundGate` (S6).
- **D18 `ledger_is_derived`.** For every stream, the durable ledger file is a prefix of
  `leaves(committed records)` from LSN 1, and never extends past `head`
  (`ledger.rs:165-209`, `limit = min(through, head)`).
- **D19 `trim_after_ledger_durable`.** A Trim or floor-raising Sync through `t` is planned
  only after the ledger frontier is durable through `t` (`prepare_trim`, `ledger.rs:211-221`,
  called at `mod.rs:1176-1200`).
- **D20 `joiner_ack_after_leaves`** (OD-D5). A complete `Synced` is released only after its
  fill is durable and its frontier is published.

### 3.5 The refinement theorem (the deliverable)

**R `keeper_refines_atomic_durable_keeper`.** Let `Conc` be the system
`RoundGate × Disk × {crash, recover, quarantine}` under `StoragePremise`. For every
execution of `Conc` there is an execution of `StreamIO.Next`, extended by one action
`lose k`, with these properties:

- (a) the released replies are exactly the `.reply` packets of `deliver` steps;
- (b) each recovery maps to `restart` (a stutter), followed by `lose k` for every newly
  quarantined stream;
- (c) each admitted-but-unreleased entry inside the recovered prefix maps to a `deliver`
  whose reply packet is then removed by `drop`;
- (d) each admitted entry outside the recovered prefix maps to no step at all.

D1–D15 are the lemmas. The theorem discharges the two premises of `StreamIO`
(`:322`, `:366`) and makes J5 *proved*, not *modeled*.

Witness obligations, as in the repo's existing style (`background_checkpoint_witness`,
`rename_crash_witness`):

- a reachable crash with `j = rel < wr` (unreplied work lost);
- a reachable crash with `rel < j = wr` (unreplied work kept);
- one quarantine with an intact neighbor stream.

### 3.6 Lean model structure

| File | Verdict | Content |
| --- | --- | --- |
| `Logkeeper/Durable/Gate.lean` (new) | **New** | `Event`, `Effect`, `RoundGate`, `advance`, `Trace`; D1–D4. Executable (`Decidable`) so simulated traces replay through it (§5.1). |
| `Logkeeper/Durable/Disk.lean` (new) | **New** | `Disk`, `StoragePremise` (TJ §15.1 rows as structure fields), `crash`, effect semantics; D5–D7. |
| `Logkeeper/Durable/Refinement.lean` (new) | **New** | D10, D15, theorem R; imports `StreamIO`. |
| `StreamWAL.lean` | **Keep and restate** | Keep the codecs, `scan`, `quarantine`, `Rotation`, `Publication`, and every existing theorem. Add `DurableEndWire`, `QuarantineWire`, the `lost` case of `byteFrame`, and D12. Delete `RoundEvent`/`RoundPublicationOrder`/`reply_has_a_synced_segment_and_published_end` once D1 links. Generalize `Rotation.publish` from the assumed `boundary` to `load ∘ snapshot` (D16). |
| `DurableAcceptor.lean` | **Keep** | It is the abstract target. Theorem R plus the existing `reachable_keeper_refines_durable_acceptor` (used at `StreamIO.lean:481-485`) give the end-to-end chain. |
| `StreamIO.lean` | **Restate** (coordinate with boundaries 1 and 2) | Add `Action.lose (k)` with `Keeper.gone`. `deliver` requires `¬gone`. Change the doc of `restart` from "reopens its durable state" to a citation of `Durable.Refinement.R`. Re-check G1/G2 under `lose`. Expected to be immediate, because a gone keeper only stops acting (A-loss). |
| `StreamTrace.lean` | **Keep; drop the `StreamReplacement` import** (GL #24) | Add a durable-event row kind, so that simulator WAL effects (`dst.rs`, e.g. `wal.publish_end`) replay through `Durable.Gate`. |
| `Kernel.lean`, `StreamReplacement.lean` | **Retire** (GL #24–25) | Neither is used by this boundary. |
| `StreamRecovery.lean` | **Keep** | It is about protocol-level recovery (the seal winner), not storage. The names collide: rename to `StreamElection.lean` *(suggestion)*. |

---

## 4. Rust shape

### 4.1 The verified kernel (pure / sans-IO)

| Function | File | Status today | Verified as |
| --- | --- | --- | --- |
| `RoundGate::advance` | new `keeper/gate.rs` | Inlined in `Engine::round` + `Wal::write_round` (`mod.rs:880-1338`, `wal.rs:701-746`) | Verus `stream_gate` (new area): D1–D4 as `ensures` on `advance`, plus a `decreases` on the open round (G13). |
| `plan_round` | `keeper/gate.rs` | The `while let Some(work)` loop in `round` (`mod.rs:904-1265`), which interleaves I/O (`ledger.prepare_trim`, `ledger.page`, `ledger.proof`, `reads.slot`) | Pure over `(Image, PackView)`. Proof reads, `Leaves` pages and read-page *plans* become `Held` values that the shell runs after `Release`. That is what the code already does for pages (`mod.rs:1308-1310`). `prepare_trim` becomes a precondition event `LedgerDurable(x, t)`. Verus: D2, D7, D8 (applies `decode(encoded)`). |
| `round_end`, `replayable_prefix`, `encode/decode_durable_end` | `wal_layout.rs:52-69`, `wal_bytes.rs` | **Verified** (`5da3ee90`) | Keep. These become the arithmetic and codecs that `advance` calls. |
| `damaged_stream`, `header_check`, `read_wal_frame` classification | `wal.rs:120-122, 237-267` | Unverified | Move to `wal_bytes.rs`. Verus D11: `classify(encode_fragment(s, f, p)) = Intact`, and for any body with a valid header check and a bad CRC, `= Lost s`. |
| `replay` (per-segment loop) | `wal.rs:1093-1199` | Pieces verified (`stream_wal_replay`: routes, fragments, successor) | Split into pure `replay_segment(bytes, end, newest, pending, lost) -> Result<(Vec<(StreamId, Entry)>, pending, lost)>` + `fold`. Verus D12 obligations on the loop invariant. |
| QUARANTINE codec | `wal.rs:274-309` | Unverified | Move to `wal_bytes.rs`, with the same contract shape as the durable-end codec (magic, sorted IDs, CRC). |
| `Snapshot::of` / row decode in `Checkpoint::load` | `checkpoint.rs:157, 572-687` | Bytes verified, semantics not | Verus D16: `load_row(encode_row(snapshot(s))) == π(s)`. |
| `Stream::apply` | `state.rs:1618` | Rules verified in `stream_keeper` (`rules.rs`) | Signature change: `fn apply(&mut σ, Entry) -> Result<Reply, Fault>`, with no `Instant` and the unused `_keeper` removed. Its laws belong to the keeper-rules boundary. This boundary needs only determinism and the monotone fields (D10). |

### 4.2 The thin shell

- **`Engine::run`** (`mod.rs:623-686`): a select loop that turns channel input into
  `Event::Planned`, rotation completion into checkpoint events, and scrub findings into
  `Event::Damage`.
- **`WalIo::execute(effect) -> Event`**, in `wal.rs`, about 40 lines and trusted. Each effect
  maps to one call:
  - `Write` → `Round::write_to`;
  - `SyncSegment` → `sync_file`;
  - `PublishEnd` → `write_durable_end` via `atomic_file`;
  - `PublishLost` → `write_quarantine`;
  - `Release` → `oneshot::send` and the read-worker submit;
  - `Stop` → drop every sender and `std::process::exit` (OD-D4).

  Any `Err` turns into `Event::IoError`. There is no other control flow.

  The `ScheduledIo` waits (`wal.rs:45-65`, `dst.rs`) wrap `execute` once, instead of being
  scattered through `write_round`. That makes simulation crash points equal to effect
  boundaries.
- **The checkpoint worker** (`wal.rs:792-948`) gets the same treatment. `CheckpointMachine`
  (D17) emits `SyncPack`, `SyncRows`, `PublishIndex`, `RetireSegments`, and the worker
  executes them.
- **The read payload worker** (`read_io.rs`) is unchanged. It runs only on released plans.
- **Trusted residue**, stated in the area README:
  - `execute` performs exactly the named syscall;
  - `oneshot::send` is the only reply path. Grep for `done.send` outside `execute` → CI
    fails.

### 4.3 Verus laws (new or changed)

`verification/verus/stream_gate/` (new):

- `laws.rs`:
  - `gate_release_only_on_matching_publish` (D1);
  - `gate_failed_absorbing` (D3);
  - `gate_single_open_round` (D4);
  - `plan_applies_decoded_log_entry` (D8);
  - `plan_last_fragment_applies` (D7).
- `proof.rs`: imports `keeper/gate.rs`.
- `stream_wal` additions:
  - `classify_lost_iff_header_ok_body_bad` (D11);
  - `quarantine_codec_round_trip`.
- `stream_wal_replay` addition: `replay_segment_invariant` (D12 obligations).
- New `stream_checkpoint` area, split off from `stream_wal` (93 fns is already the largest):
  - `snapshot_load_identity` (D16);
  - `checkpoint_machine_retire_after_index` (D17).

### 4.4 Verus-to-Lean link equivalences

These move from scalar predicates to whole steps, as GL §3 asks for.

| Generated from Verus spec | Lean reference | Theorem |
| --- | --- | --- |
| `gate::advance_spec` (the `ensures` relation as a function `State × Event → State × Effects`) | `Durable.Gate.advance` | `link_gate_advance` (whole-step equality) |
| `durable_end_wire` (exists in Verus, `wal_bytes.rs`) | `StreamWAL.DurableEndWire` (new) | `link_durable_end_wire` |
| `replayable_prefix` | `StreamWAL.durablePrefix` | `link_replayable_prefix` (**exists**, `Equivalences.lean` after `5da3ee90`) |
| `classify` | `StreamWAL.byteFrame` with the `lost` case | `link_classify` |
| `quarantine_wire` | `StreamWAL.QuarantineWire` | `link_quarantine_wire` |
| `replay_routes`, `next_record_at`, `frame_wire`, word codecs, append layout | as today | **keep** |
| `checkpoint_machine::advance_spec` | `StreamWAL.publishEvent` / `PublishStep` | `link_checkpoint_advance` (replaces `link_publication`) |
| *(retired)* `round_publication` regex list | `RoundPublicationOrder` | `link_round_publication` **deleted** after `link_gate_advance` lands |

The bridge between the two `apply`s is not a link equivalence, because the boundary is
generic in `σ`. Theorem R is instantiated with `σ := StreamIO.Keeper` and
`apply := StreamIO.effect` through the keeper-rules boundary's own links
(`stream_keeper`/`StreamJournal`). This boundary exports only the generic theorem and the
D8 obligation.

---

## 5. Evidence besides proofs

### 5.1 Simulation and trace replay

- **Effect-boundary crash enumeration** (closes FI "file metadata crash points … outside the
  bounded simulation", FI:72). A test harness records the `Effect` list of a seeded run. For
  each effect prefix `p`, and for each premise-permitted crash choice, it builds the disk
  image in a temp directory and runs the real `Wal::open`. Crash choices:
  - unsynced segment tail: none / half / random bytes / zero-filled;
  - marker in the rename window: old / new;
  - unsynced directory entries: present / absent.

  It then asserts D5: `rel(p) ≤ j ≤ wr(p)` per stream, compared against an independent
  observer (the round's admitted entries, hashed). This is bounded and exhaustive per seed.
  Suggested home: `src/stream/keeper/simulation/crash.rs`, reusing `recovery.rs`'s
  independent disk witnesses.
- **Trace replay through Lean.** `dst.rs` already names the operations `wal.write`,
  `wal.torn_tail`, `wal.sync`, `wal.publish_end`, `wal.marker_*` and `wal.durable`, and
  `StreamTrace.lean:444` already parses `wal.publish_end`. The extension: emit
  `(event, effect)` rows from `WalIo::execute`, and replay them in Lean through the decidable
  `Durable.Gate.advance` (`#eval`/`decide` per trace, as `run_stream_traces.py` does for R1).
  Any simulator trace the Lean gate rejects fails CI.
- **Quarantine scenarios** in the semantic simulator (`simulation/semantic.rs`):
  - body damage in a frame of `X` beside frames of `Y` in the same round;
  - damage in the middle fragment of a spanning entry;
  - damage at a segment's first frame;
  - online scrub damage (OD-D2).

  Each checks that `Y` stays exact and that `X` answers `NotFound` forever, across restarts.
  Each also checks that the writer replaces only that copy.
- **Power-cut qualification** (TJ §15.1, `deploy/README.md#qualify-fsync`) stays the
  evidence for `StoragePremise`. Add a row: "`F_FULLFSYNC` supported on the qualified mount,
  or the keeper refuses to start" (OD-D1).

### 5.2 Negative controls (each must fail the named law)

| # | Mutation (shipped source) | Must fail | Exists? |
| --- | --- | --- | --- |
| N1 | Release replies before `write_round` (`mod.rs:1300-1307` moved up) | D1 / `link_gate_advance`; crash enumeration | **Yes**: `stream-wal-release-reply-before-covering-sync` (`controls.json`) |
| N2 | Publish the end before `sync_file` | D1, D5 | **Yes**: `stream-wal-publish-end-before-syncing-segment` |
| N3 | Relax the closed-segment prefix | `link_replayable_prefix` | **Yes**: `stream-wal-relax-closed-durable-prefix` |
| N4 | After an `IoError` from `sync_file`, retry once and continue (fsyncgate) | D3 | New |
| N5 | Apply `work.request` before taking the Sync leaves (swap `mod.rs:1249` and `:1255`) | D8 | New |
| N6 | Skip `write_quarantine` and serve (remove `wal.rs:601-608`) | D14; the crash-then-`Create` scenario must accept a forgotten stream and fail | New |
| N7 | `damaged_stream` trusts `len` without the header check | D11 / `link_classify` | New |
| N8 | `maintain` starts a rotation with a mid-fragment entry pending (drop the `work.pending.is_none()` clause, `mod.rs:821`) | D7, D16 | New |
| N9 | `retire_segments` before the `INDEX` rename and directory sync | D17 | Partially (the publication regex checks order); new as a machine control |
| N10 | Plan a Trim without `prepare_trim` | D19 | New |
| N11 | `end = start + len + 1` in `round_end` | D5 (Verus `round_marker_names_the_exact_synced_end`) | Partially |
| N12 | Release round `r+1` replies while round `r`'s publish is outstanding | D4, D2 | New |
| N13 | Keep `touched` inside `σ` and compare recovered and live `σ` | D5 equality (type-level: must not compile once `σ` excludes it) | New |
| N14 | Complete `Synced` released with the fill failing | D20 | New (after OD-D5) |
| N15 | Deployment control: a reply-before-sync build | TJ §15.1 acknowledged-record reconciliation | **Yes** (TJ §15.1 row 1) |

Lean-side controls mirror these. Each one changes `Durable.Gate.advance` (release on
`Synced` instead of `Published`; drop the failed guard) and must break `link_gate_advance`.
The `controls.json` pattern requires the failure inside the named theorem.

---

## 6. Implementation steps (ordered; file ownership; gate)

Each step owns the files listed. Other boundaries must not edit them in the same wave.

| Step | Owner files | Work | Acceptance gate |
| --- | --- | --- | --- |
| **S0** Remove the second gates | `keeper/mod.rs` (round release section, `run`), `keeper/timed*.rs`, `keeper/restore.rs`, `keeper/scrub.rs` (marks only), `transport/timed_original.rs` | Delete timed stages, SampleClock, HeadShare release, Restore/Damaged, the deletion-erasure reply path, SealPolicy (§2.4). Depends on the GL decisions OD-1, OD-4 and #15. | `cargo build` + keeper tests. `git grep -n "stage_round\|rotating_restorations\|deletions\.\|SealPolicy"` is empty. The only `done.send` sites are the round release and the waiting-read path. |
| **S1** Lean gate and disk | `verification/lean/Logkeeper/Durable/{Gate,Disk}.lean` | D1–D7 generic in `σ`, plus witnesses. | `lake build`; axiom audit = standard three; the 3 witnesses; Lean controls (release on `Synced`; no failed guard) break the theorems. |
| **S2** σ / volatile split | `keeper/state.rs` (struct, `apply` signature), `keeper/membership.rs` | `Stream { durable: σ, volatile }`; `apply(&mut σ, Entry)`; no `Instant` in `σ`. | Tests; N13 fails to compile; `stream_keeper` Verus area still verifies. |
| **S3** Sans-IO gate in Rust | new `keeper/gate.rs`; `keeper/mod.rs` (`round` → `plan_round` + `advance`); `keeper/wal.rs` (`write_round` → `WalIo::execute`) | Extract the machine and the single executor; `ScheduledIo` wraps `execute`. | New Verus area `stream_gate` verifies D1–D4, D7, D8; controls N1, N2, N4, N5, N12 fail; `seeded_stream_journal`, `seeded_reconfiguration` and `seeded_keeper_loss_repair` pass on the existing seed range. |
| **S4** Link and retire the regex | `verification/link/{specs.json,Equivalences.lean,controls.json,stream_wal.py,inventory.md}` | `link_gate_advance`, `link_durable_end_wire`; delete `round_publication_events` and `link_round_publication`. | `link/run.py` passes; every control fails inside its named theorem. |
| **S5** Quarantine kernel | `keeper/wal.rs` (classify, replay split, QUARANTINE), `keeper/wal_bytes.rs`, `keeper/scrub.rs` (finding → `Event::Damage`) | D11, D12, D14; online quarantine (OD-D2). | Verus `classify_*`, `quarantine_codec_round_trip`; `link_classify`, `link_quarantine_wire`; N6 and N7 fail; the quarantine scenarios of §5.1 pass. |
| **S6** Checkpoint semantics | `keeper/checkpoint.rs`, `keeper/checkpoint_bytes.rs`, the worker part of `keeper/wal.rs` | `CheckpointMachine`; `snapshot`/`load` identity on `σ`. | New `stream_checkpoint` area; `link_checkpoint_advance` replaces `link_publication`; N8 and N9 fail. |
| **S7** Refinement theorem | `Logkeeper/Durable/Refinement.lean`; `StreamIO.lean` (`lose`, coordinated with boundaries 1–2), `StreamWAL.lean` restatements | Theorem R + D10, D15. | `lake build`; the `StreamIO` G1/G2 theorems still check with `lose`; FI J5 → "Shipped-linked". |
| **S8** Ledger laws | `keeper/ledger.rs`, the gate's precondition events | D18–D20 (OD-D5). | Tests; N10 and N14 fail. |
| **S9** Crash enumeration + trace replay in CI | new `keeper/simulation/crash.rs`, `StreamTrace.lean` row kind, `verification/run_stream_traces.py` | §5.1. | Enumeration passes on N seeds (choose N per CI budget); N1, N2 and N11 are each detected by the enumeration *without* the proofs. |
| **S10** Durability premise hygiene | `keeper/durability.rs`, `transport.rs`, `deploy/README.md` | OD-D1 and OD-D4. | Qualification rerun on the M1/M4 hosts; startup refuses a mount without full flush unless the mount is qualified. |
| **S11** Docs | TJ §8, §15, §15.2, §16; FI rows J5/J6 and the Verus area count (8 → 10); `verification/verus/README.md`; `link/README.md` | Rewrite to match. | `verification/check_journal_wire.py` and the doc link checks pass. |

Order constraints:

- S0 comes before S3, because the gate must have one release path.
- S2 comes before S3.
- S1 can run in parallel with S0–S2.
- S4 needs S1 and S3.
- S7 needs S4, S5 and S6.
- S9 can start after S3.

---

## 7. Owner decisions

**OD-D1. Durability knobs that void A-store** (changes product configuration; strengthens G4).

Today:
- `TransportConfig.sync_mode = Fsync` is accepted in production (`transport.rs:97`). On
  Apple it acknowledges data that is still in the drive cache (`durability.rs:9-26`).
- `F_FULLFSYNC` → `ENOTSUP` silently degrades to `fsync` (`durability.rs:118-133`).

Options:
- (a) Keep both.
- (b) Remove `sync_mode` from the production config, keeping it `#[cfg(feature = "testing")]`
  for simulators (`simulation/network.rs:128`, `testing/cluster.rs:274` already install
  `Fsync`). Make the `ENOTSUP` fallback fail closed unless the data directory's mount appears
  in the qualification record.
- (c) As (b), but log and continue.

**Recommend (b).** An ack under a voided premise is a G4 violation that no proof can see.

**OD-D2. Damage found while running** (replaces `Damaged`/`Restore`, GL #15; changes the
availability of one stream on one keeper).

Options:
- (a) Report only. G4's "majority durable" silently degrades until the next restart finds
  nothing, because pack damage is not WAL damage.
- (b) Quarantine `(K, X)` online: the scrub or a read checksum failure emits
  `Event::Damage(X)`, then `PublishLost`, then `NotFound`. G14 restores. This is the TJ §15.2
  argument applied unchanged.
- (c) Fail the keeper.

**Recommend (b).** It gives one loss mechanism, and its safety proof is D15, which already
exists for recovery-time quarantine.

**OD-D3. Damage at recovery outside WAL frame bodies** (row log, pack and manifest damage
stop recovery today; TJ §15.2 "Damage still refused").

Options:
- (a) Keep: the keeper is lost.
- (b) Extend per-stream quarantine to row-log rows by adding a header check to rows.

**Recommend (a) now.** No guarantee needs (b); it is availability work, and it would add a
second classification proof.

**OD-D4. Fail-stop visibility** (G13).

Today, after an I/O error the WAL thread exits. The process stays up, and every caller gets
`Unreachable` (`mod.rs:160-165`, `:317`) until an operator restarts it.

Options:
- (a) Keep.
- (b) `Effect::Stop` exits the process with a distinct code, so the supervisor restarts it
  into `recover`.

**Recommend (b).** Safety is identical (D3), and liveness no longer depends on a human.

**OD-D5. What a joiner's acknowledgement certifies** (GL #16 deletes the admission
signature).

Today the complete-Sync reply is released even if `ledger.fill` failed (`mod.rs:1284-1292`).
Only the admission signature's `complete` flag (`mod.rs:1396-1404`) reflects it.

Options:
- (a) The ack certifies records only. Leaves below the floor are best effort, and G11's
  "serves its leaves" can then fail on a newly admitted member.
- (b) The ack is released only after the fill is durable and its frontier is published
  (D20). A failed fill yields a definite refusal, and the writer retries the Sync.

**Recommend (b).** It is the precondition GL's "keep the ack" relies on.

**OD-D6. Identical-retry comparison reads packed bytes inside `decide`**
(`state.rs:597-600`, `state.plan(.., reader)`).

Options:
- (a) Keep it, with the premise "packs are immutable once synced" (TJ §15: "never writes into
  an existing one"). A read failure is `Event::Damage(X)` (OD-D2), not an engine failure.
- (b) Compare SHA-256 digests. This puts A-crypto into G3, which GL §1 forbids for the
  kernel.

**Recommend (a).**

**Not owner decisions, recorded for convergence:**
- rounds stay sequential (D4);
- the ledger stays derived, with no per-round sync (D18);
- header damage stays whole-keeper loss (TJ §15.2 "Why the header check").
