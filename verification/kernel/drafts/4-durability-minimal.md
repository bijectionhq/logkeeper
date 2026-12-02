# Boundary 4 (minimal lens): keeper durability, from WAL to reply

2026-12-02. Snapshot `origin/main` `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`).
Inputs: `verification/kernel/00-guarantees.md` (**GL**), `verification/target-journal.md` (**TJ**),
`verification/formal-inventory.md` (**FI**), and the code and proofs cited inline. Nothing was
built. Every claim below cites a file I read.

**The lens.** This boundary has one job. The abstract keeper in the G1–G3 proofs is a
`DurableAcceptor` (`lean/Logkeeper/StreamJournal.lean:21-83`). That model assumes the keeper never
forgets anything it has said. The storage boundary must make that assumption true, or turn the
keeper into a member that crashed and stopped. It needs nothing else, so everything else here
is a candidate for deletion.

---

## 0. Findings that drive the design

1. **J5 is still unproved, and the newest evidence is syntactic.** FI lists J5 ("a reply is
   durable before it is sent") only as *Modeled* (TLC `wal`, `ReplyDurable`,
   `119-stream-journal/StreamJournal.tla:935`). Commit `5da3ee90` added
   `RoundPublicationOrder` (`StreamWAL.lean:326-345`). That theorem runs `decide` over a
   *constant list*. `verification/link/stream_wal.py:85-106` produces the list by matching
   source strings in `Engine::round` and `Wal::write_round`. It shows that six statements appear
   in order in the source. It does not show that every reply path goes through them.
2. **Many reply paths go around the round.** `Engine::round`
   (`src/stream/keeper/mod.rs:880-1335`) sends replies from five places:
   - the round's `replies` (`:1298-1307`);
   - deferred deletions (`deletions`, `rotating_deletions`, `:1047-1066`, released after a
     checkpoint);
   - `restorations` (`:1334`);
   - the timed `stage_round` (`:1326-1332`);
   - `observations` (`HeadShare`/`SampleClock`, `:1312-1325`).

   The text projection covers only the first. Most of the others leave under this design (§2),
   which is the real simplification.
3. **The volatile image runs ahead of disk.** `membership.apply` mutates stream state at
   `mod.rs:1255-1257`, *before* `self.wal.write_round(&buffer)` at `:1271`. Later requests in the
   same round are decided against that volatile state. This is correct only because **every**
   reply waits for the round write. That rule is called *output commit*. It is the law to
   prove, and today it is stated nowhere.
4. **Sync failure is fail-stop only by accident of `?`.** A failed `sync_file` returns `Err`
   from `write_round` (`wal.rs:732`). The error propagates through `round(...).await?`
   (`mod.rs:873`) out of `Engine::run`, and the keeper task exits. That behaviour is right:
   after a failed fsync the page cache is no evidence of durability. But no law and no control
   states it.
5. **Study 117 names the missing theorem itself.** "A concrete media and protocol refinement
   still has to prove that a recovered per-group projection admits the DurableAcceptor traces"
   (`verification/117-shared-wal/README.md`, "Models and bounds"). That theorem is this
   boundary's main deliverable.
6. **The durable-end marker is forced, not optional.** Without it, an acknowledged round whose
   synced bytes are later damaged looks exactly like a torn, unacknowledged tail. Recovery would
   then truncate it silently, and the keeper would rejoin with a shorter history and a forgotten
   promise. That amnesia breaks G1 and G2, not only G4. The marker (`wal_bytes.rs:182-223`,
   published through `atomic_file`, `wal.rs:311-326`) is what turns "damage" into "detected
   loss". The cost is one `atomic_file` per round: a temp-file sync, a rename and a directory
   sync. OD-D5 records the trade.
7. **Leaf-before-discard has an escape hatch.** `ledger.rs:209-219` says "A keeper with a gap
   trims without them; it already needs a seed." So the law has a disjunction: either the leaves
   are durable, or the copy is marked incomplete. `round.rs:206-226` withholds the admission
   when the copy is incomplete. That keeps G4's admission rule.

---

## 1. Guarantees delivered and assumptions

This boundary delivers the *keeper-local* half of the following guarantees. The quorum
arithmetic composes them into the full guarantee elsewhere.

| G | Local obligation of this boundary |
| --- | --- |
| **G4** | Every reply (an `Appended` ack, a `Sealed` promise, an admission ack) is sent only after every WAL byte it depends on is synced *and* covered by a published durable end. The admission ack also requires the copy's leaves below the floor to be durable (G4 admission rule). |
| **G1, G2** | Across crash, restart and damage, the keeper's per-stream state is always either the exact image of a durable prefix that covers every reply already sent, or **Lost** (crash-stop for that stream). A promise, an acceptance or a link is never regressed. This is the `DurableAcceptor` premise. |
| **G3** | A storage failure yields only `Unavailable`: the keeper stops and sends nothing. A definite refusal (`Fenced`, …) is released only after the state it observed is durable, so the refusal stays true after any crash. |
| **G6** | Trim needs no space. A record leaves only after its leaf is durable, or after the copy is marked ledger-incomplete. Links and leaves never leave. |
| **G11** | The stored certified cut is part of the durable stream image, so `S_k` survives a crash exactly like any accepted entry. |
| **G13** | Replay is bounded (`MAX_WAL_SUFFIX_BYTES`, `wal.rs:30`). A sync failure stops the keeper (an availability fault counted against A-loss), never a hang with replies held forever. |
| **G14** | Damage produces `Lost(s)`, and `Lost(s)` answers `NotFound`. The writer and the repairer treat `NotFound` as loss (TJ §15.2 point 2). |

**Assumptions** (GL §1). Only two are used, and only in the form stated here:
- **A-crash**: process crash or power loss at any instruction, then restart.
- **A-store**, made exact. It has four premises, all from TJ §15.1:
  1. A *successful* file sync persists the written bytes and length.
  2. A successful directory sync persists the preceding names.
  3. A same-directory rename is atomic.
  4. CRC-32 is the IEEE function (single-checksum premise).

  To these I add one explicit premise that TJ leaves implicit: **(5) after a *failed* sync, the
  file's durable content is unspecified.** Premise 5 is the fsync-failure semantics, and it is
  why law D8 exists. Damage beyond these premises is *detected*, through the marker and the
  checks, and is charged as Lost(s) or as keeper loss.

No key, no clock, no timing and no A-loss appear in any law below. A-loss and A-domain enter
only when G4 is composed across a majority.

---

## 2. The minimal kernel

### 2.1 State

There is one append-only log per keeper. It is abstracted from bytes to *decisions* by the
already verified codec and scan.

```
Decision  = { stream : S, entries : List Entry, reply : Token }   -- entries = [] for a refusal or observation
Disk      = { log : List Decision, synced : Nat, marker : Nat }   -- marker ≤ synced ≤ |log|
Keeper    = { disk : Disk, held : List (Token × Nat), stopped : Bool }
Image(s)  = Live σ | Lost                                         -- per-stream, derived, never stored separately
image(log, s) = fold apply σ₀ (entries of s in log)  — or Lost if log contains Lose(s) or a body-damaged frame of s
```

`held` pairs each reply token with its **dependency** `dep`. The dependency is the log length
just after the decision was made. A reply observes the volatile image of that prefix.

### 2.2 Primitives (exact signatures)

There are five primitives. The pure ones are Verus-verified. The I/O ones are shell effects.

```rust
// src/stream/keeper/gate.rs (new, pure, sans-IO)
pub(super) struct Gate { written: WalPos, synced: WalPos, published: WalPos, stopped: bool,
                         held: VecDeque<(WalPos, Token)> }
pub(super) enum Storage { Wrote(WalPos), Synced(WalPos), Published(WalPos), Failed }
pub(super) enum Effect  { Sync(WalPos), Publish(WalPos), Release(Vec<Token>), Stop }

impl Gate {
    /// P1. Hold a reply until the log through `dep` is published.
    pub fn hold(&mut self, dep: WalPos, reply: Token);
    /// P2. The only way a reply leaves the keeper.
    pub fn advance(&mut self, event: Storage) -> Vec<Effect>;
}
/// `Released` has a private constructor. Only `Gate::advance` makes one, and the transport
/// accepts only `Released`.
pub(super) struct Released(Token);

// src/stream/keeper/wal_replay.rs (pure)
/// P3. Recover one segment image: whole decisions through `end`, or Stop.
pub(super) fn scan_segment(bytes: &[u8], end: u64, newest: bool, pending: Pending)
    -> Result<(Vec<Scanned>, Pending), Stop>;          // Scanned = Entry(stream, entry) | Lost(stream)

// src/stream/keeper/gate.rs (pure)
/// P4. Mark a stream lost. Emits a `Lose(s)` decision through P1/P2 like any mutation.
pub(super) fn lose(stream: StreamId) -> Decision;
/// P5. Whether records through `through` may leave the copy.
pub(super) fn may_discard(through: Lsn, leaves_durable: Lsn, complete: bool) -> Discard;  // Keep | Drop | DropIncomplete
```

`WalPos = (segment: u64, offset: u64)`, compared lexicographically. Checkpoint publication
keeps its own step machine: `StreamWAL.Next` (`StreamWAL.lean:408-416`) is already the right
shape. It only needs a Rust counterpart (§4).

### 2.3 What is deleted, merged or moved out at this boundary

| Mechanism (where) | Forced by? | Verdict |
| --- | --- | --- |
| Source-text projection of the round order (`link/stream_wal.py:85-106`), and `RoundEvent`, `RoundPublicationOrder`, `reply_has_a_synced_segment_and_published_end` (`StreamWAL.lean:326-345`) | Nothing. It is weaker than the gate law. | **Delete.** The Verus `Gate` law and its Lean link replace it. |
| Separate `DATA/QUARANTINE` file: magic `LKQUAR01`, `read_quarantine` and `write_quarantine` (`wal.rs:269-309`, `:590-620`), and the "damaged QUARANTINE stops recovery" rule (TJ §15.2) | G14 needs the loss to be durable. No guarantee needs a *second* durable format for it. | **Merge** into a `Lose(s)` WAL decision plus a `lost` flag in the checkpoint row. Lost(s) is then an image value, and its durability is D3. Recovery that finds body damage writes `Lose(s)` to the fresh segment and publishes it before serving (same order as today). One file format, one magic and one stop condition go away. |
| Timed stages: `waits_for_stage`, `stages.blocks`, `StageOriginal` round path, `stage_round`, `stage_writer`, `TIMED_EXTENT` in packs (`mod.rs:906,925-955,1031,1326-1332`; `checkpoint.rs:30,225,443,579,701`; `keeper/timed.rs`, `keeper/timed/pack.rs`, 902 lines) | None (GL §4 #1, OD-1). | **Delete.** This removes a second durable store (`DATA/timed-original`) and its own reply path. |
| `Restore`, `Damaged`, scrub marks, `restorations`, `restore.rs` (126 lines), and the restore-copy checkpoint path (TJ §15, "Restore …") | None (GL §4 #15). | **Delete.** Scrub keeps detection only. A finding calls P4 `lose(s)` (OD-D2). |
| Erasure-before-reply for `Delete`: `deletions`, `rotating_deletions`, `erased`, erase-mode rotation (`mod.rs:1047-1066,1301-1306`; `offline.rs:517`) | Under OD-4, deletion is `end` then `trim`. G6 is logical removal, and RTDB completes crypto-erasure (TJ §15). | **Delete** the reply wait. Reclamation is background (OD-D4). |
| `HeadShare`/`SampleClock` observation path (`mod.rs:920-924,1312-1325`) | GL §4 #3, #7. | **Fold or move.** The share rides `observe` replies through the gate. The clock leaves (G12). |
| `SealPolicy` check in the round (`mod.rs:1027-1030`) | None (GL §4 #12). | **Delete.** |
| `bookmark`/`replay` in the view, cleared by `offline::forget` (`offline.rs:476-477`) | None (GL §4 #5). | **Delete** the fields. |
| `SyncMode::Fsync` as an operator setting (`durability.rs:21-28`; `transport.rs:97`; operator guide `sync_mode`) | It *violates* A-store on Apple: data stays in the drive cache. | **Move to test-only** (OD-D3). |
| `offline::inspect`, `offline::verify` | Ops tooling. | **Layer**, outside the kernel. |
| `offline::forget` | G11 maintenance. | **Layer**, outside the kernel. |
| `offline::forge_certified` | Test-only. | **Layer**, outside the kernel. |
| Ingress classes 4:2:1, envelope budgets, payload worker, pinned packs, row-log compaction, the 4,096-leaf frontier interval, `backlogged` | Performance and G13 parameters. | **Implementation.** Each is free under the laws: none can release a reply or change a recovered image. |
| Durable-end marker (`LKWEND01`, one per segment) | G1, G2 (finding 6). | **Keep.** It is the only mechanism that separates a torn tail from damaged acknowledged bytes. |
| Header check per fragment (TJ §15) | It is what makes Lost(s) possible at per-stream granularity. Without it, any body damage means keeper loss. | **Keep** (OD-D6). It adds no law, because Lost is just an image value. |
| Ledger (leaves and frontier) | G6, G10, G11 (leaves outlive records); G4 admission. | **Keep**, constrained only by P5. Leaves are not acceptor state: a damaged ledger means "incomplete", never Lost. |
| Checkpoint (pack, row log, manifest) | G6 reclamation; G13 bounded replay. | **Keep**, constrained only by D6 (transparency). |

Net effect on reply paths: one path (`Gate::advance → Released`), down from five.

---

## 3. Core laws (Lean statements) and the Lean model

New file: `verification/lean/Logkeeper/Kernel/Durability.lean`, namespace
`Logkeeper.Kernel.Durability`. It imports `Logkeeper.DurableAcceptor` and `Logkeeper.StreamJournal`,
and it imports `Logkeeper.StreamWAL` for `scan`, `quarantine` and `Rotation`.

### 3.1 Model

```lean
variable {S E T : Type} [DecidableEq S]

structure Decision (S E T) where
  stream : S
  entries : List E          -- empty for refusals and observations
  reply : T
  lose : Bool := false      -- the Lose(s) decision

structure Disk (S E T) where
  log : List (Decision S E T)
  synced : Nat
  marker : Nat

structure Keeper (S E T) where
  disk : Disk S E T
  held : List (T × Nat)
  stopped : Bool

inductive Event (S E T) | decide (d : Decision S E T) | sync | syncFail | publish (e : Nat)
  | release (t : T) | crash (n : Nat) | damageBody (i : Nat) | damageHeader (i : Nat)

inductive Step (decideFn : Image → Request → Decision S E T) :
    Keeper S E T → Event S E T → Option (Keeper S E T) → Prop   -- `none` = Stop (identity lost)
  | decide   : ¬k.stopped → d = decideFn (image k.disk.log d.stream) req →
               Step k (.decide d) (some { k with disk.log := k.disk.log ++ [d],
                                                  held := k.held ++ [(d.reply, k.disk.log.length + 1)] })
  | sync     : Step k .sync (some { k with disk.synced := k.disk.log.length })
  | syncFail : Step k .syncFail (some { k with stopped := true })
  | publish  : k.disk.marker ≤ e → e ≤ k.disk.synced → Step k (.publish e) (some { k with disk.marker := e })
  | release  : ¬k.stopped → (t, dep) ∈ k.held → dep ≤ k.disk.marker →
               Step k (.release t) (some { k with held := k.held.erase (t, dep) })
  | crash    : Step k (.crash n) (some ⟨⟨k.disk.log.take k.disk.marker, k.disk.marker, k.disk.marker⟩, [], false⟩)
  | damageBody   : i < k.disk.marker → Step k (.damageBody i) (some (markBody k i))   -- stream of frame i becomes Lost
  | damageHeader : i < k.disk.marker → Step k (.damageHeader i) none
```

In `crash`, the bytes beyond the marker are dropped. The torn-tail law `unpublished_suffix_is_outside_replay`
(`StreamWAL.lean:322`) justifies that, and `torn_tail_keeps_complete_entries` (`:208`) and
`incomplete_entry_is_discarded` (`:276`) justify the decision granularity.

### 3.2 Laws

Each law is a theorem over `Reachable`.

- **D1 Output commit.**
  `theorem release_is_published : Step k (.release t) (some k') → ∃ dep, (t, dep) ∈ k.held ∧ dep ≤ k.disk.marker ∧ k.disk.marker ≤ k.disk.synced`.
- **D2 Marker soundness.**
  `theorem marker_le_synced_le_log : Reachable k → k.disk.marker ≤ k.disk.synced ∧ k.disk.synced ≤ k.disk.log.length`
  and `theorem marker_monotone_without_crash`. A crash resets `synced` to `marker`, never lower.
- **D3 Exact recovery (the "prefix of whole frames" law).**
  `theorem recover_exact : Reachable k → Step k (.crash n) (some k') → ∀ s, image k'.disk.log s = image (k.disk.log.take k.disk.marker) s`.
- **D3′ Released replies survive.**
  `theorem released_survive_crash : released k t dep → Step k (.crash n) (some k') → dep ≤ k'.disk.log.length ∧ k'.disk.log.take dep = k.disk.log.take dep`.
- **D4 Damage isolation.**
  `theorem body_damage_costs_one_stream : Step k (.damageBody i) (some k') → ∀ s ≠ streamAt k i, image k'.disk.log s = image k.disk.log s` and
  `image k'.disk.log (streamAt k i) = .Lost`.
  Header damage yields `none`: the keeper stops and comes back only under a new identity.
  This restates `quarantine_keeps_intact_streams` (`StreamWAL.lean:254`) and
  `replay_reads_only_its_stream` (`:379`) over `Image`.
- **D5 Lost is absorbing.**
  `theorem lost_absorbing : image k.disk.log s = .Lost → Step k ev (some k') → image k'.disk.log s = .Lost`
  (this includes `crash`, through D3).
  `theorem lost_reply_silent : image … s = .Lost → decideFn … req = refusal NotFound ∧ entries = []`.
- **D6 Checkpoint transparency.** Restate `reopen_recovers_each_stream` (`StreamWAL.lean:445`) with
  `old := log.take marker`: every crash-selectable index plus WAL-suffix image equals `image (log.take marker)`.
  It keeps `crash_recovers_across_index_rename` (`:598`).
- **D7 Leaf before discard.**
  `theorem trimmed_leaves_durable : Reachable k → ∀ s, complete k s → leavesDurable k s ≥ floor k s - 1`,
  and `theorem admission_needs_complete : admissionAck k s → complete k s`.
- **D8 Sync failure is terminal.**
  `theorem stopped_releases_nothing : k.stopped → ¬ Step k (.release t) _`.
  Only `crash` clears `stopped`, and D3 then discards everything past the marker. The marker
  never covered the failed sync, by D2 and the side condition of `publish`.
- **T-J5 Crash refinement (main theorem; closes FI J5 and the Study 117 obligation).**
  For the shipped decision function, linked to `StreamJournal.Step` through `stream_keeper`:
  ```lean
  theorem crash_refines_acceptor :
    Reachable k → (∀ s, image k.disk.log s ≠ .Lost →
      StreamJournal.Reachable w (absKeeper (image (k.disk.log.take k.disk.marker) s))) ∧
    (visible replies of any Impl trace) = (replies of an Abs trace in which every Impl crash is
      Abs `restart`, the decisions in (marker, |log|] are lost requests (A-crash message loss),
      and Lost(s) is the member's crash-stop for s)
  ```
  The proof is a forward simulation in which the abstract state is the image of the *published*
  prefix:
  - `decide` stutters;
  - `publish e` executes decisions `(marker, e]` in log order on the abstract keeper. Determinism
    of `decideFn` gives identical replies.
  - `release` delivers;
  - `crash` maps to `restart`.

  Corollary `promise_never_regresses` and `acceptance_never_regresses` (per stream, across any trace).

### 3.3 Lean files: keep, restate, retire

| File / declaration | Verdict |
| --- | --- |
| `StreamWAL.lean` byte laws (`FrameWire`, `decodeFrame`, `encoded_frame_*`, `word32_*`, `byteFrame`, `truncated_durable_frame_is_damage`) | **Keep.** They are the codec layer under `scan_segment`. |
| `StreamWAL.scan`, `scanSegment`, `quarantine`, `replay`, and their theorems | **Keep**, with `Frame.lost` re-read as producing `Image.Lost`, plus a `Lose(s)` decision case. |
| `StreamWAL.durablePrefix`, `longer_durable_end_fails`, `unpublished_suffix_is_outside_replay` | **Keep.** They are used by D3. |
| `StreamWAL.Rotation`, `Next`, `Reachable`, `reopen_recovers_each_stream`, `Publication`, `PublishStep`, `crash_recovers_across_index_rename` | **Keep, restate** with the marker-bounded `old`. Link `PublishStep` to a Rust step machine instead of the source projection (`PublicationOrder`, `stream_wal.py` `publication_events`). |
| `RoundEvent`, `RoundPublicationOrder`, `reply_has_a_synced_segment_and_published_end` | **Retire.** D1 replaces them. |
| `119-stream-journal/WALBridge.lean` (`replied_stream_image_survives_torn_tail`) | **Retire.** It is a special case of D3′. |
| `117-shared-wal/SharedWAL.lean` | **Retire to historical.** T-J5 discharges its stated open obligation. |
| `DurableAcceptor.lean`, `StreamJournal.lean` (Keeper, Step) | **Keep.** They are the abstract target of T-J5. |
| TLC scenario `wal` with the `early-wal-reply` control | **Keep** as a bounded witness. It is not the proof. |

---

## 4. Rust shape

**Verified kernel (pure, sans-IO, Verus).**
1. `gate.rs::Gate::{hold, advance}`. The Verus spec of `advance` is the `Step` relation
   restricted to `decide | sync | syncFail | publish | release`:
   - `Effect::Publish(e)` only if `e ≤ synced`;
   - `Effect::Release(ts)` only for held `(t, dep)` with `dep ≤ published`, and never when
     stopped;
   - `Failed` ⇒ `stopped` and the result is exactly `[Stop]`;
   - positions are monotone.
2. `gate.rs::may_discard` (P5) and `gate.rs::lose` (P4).
3. `wal_replay.rs::scan_segment`. It composes the already verified `replayable_prefix`
   (`wal_layout.rs`), `decode_frame`, `decode_fragment`, header check, `data_fragment`,
   `fragment_end` and `replay_routes`. Its spec: the output equals `StreamWAL.scan` over the
   classified frames, with `Lost(s)` for a header-valid, body-invalid frame and `Stop`
   otherwise.
4. `checkpoint.rs::Rotation::step`. It is a small enum machine
   `Copying → PackSynced → RowsSynced → Published → Retired` whose spec is `StreamWAL.Next`.
5. `wal_bytes.rs` and `checkpoint_bytes.rs` codecs. They are already verified; keep them
   unchanged.

**Async shell (thin).** `Wal` executes `Effect::Sync` (`sync_file`) and `Effect::Publish`
(`write_durable_end` through `atomic_file`). It maps every `io::Error` to `Storage::Failed`.
`Engine::round` still decides via `state::decide` and `membership.apply`. The only changes are
that every reply becomes `gate.hold(buffer_end, token)`, and the delivery loop
(`mod.rs:1298-1307`) becomes `for Released(t) in effects { t.send() }`. `Released` has a
private constructor, so no other path can reach the network.

A grep control enforces this. Outside `gate.rs`, `pending.done.send(` and `work.done.send(`
must not occur. The current direct sends at `mod.rs:1305` and `:1324` must disappear.

*Allowed optimizations under the same laws*, not required:
- per-stream `dep`, the end of the stream's last frame rather than the round end, which lets
  observations of already-durable streams skip the round wait;
- pipelining: write round n+1 while syncing round n.

**Verus area.** New `verification/verus/stream_durable/` (`laws.rs`, `proof.rs`, `area.json`,
`README.md`) for the gate, `lose`, `may_discard` and the rotation step. Extend
`stream_wal_replay` with `scan_segment`. `stream_wal` keeps its byte laws.

**Verus-to-Lean links** (`verification/link/specs.json`, `Equivalences.lean`):

| Link | Verus spec | Lean definition |
| --- | --- | --- |
| `link_gate_release` | `Gate::advance` release postcondition | `Durability.Step.release` guard |
| `link_gate_publish` | `Gate::advance` publish postcondition | `Durability.Step.publish` guard |
| `link_gate_stop` | `Failed ⇒ [Stop]` | `Durability.Step.syncFail` + D8 |
| `link_scan_classify` | frame classification in `scan_segment` | `StreamWAL.Frame` constructors |
| `link_replayable_prefix` (exists) | `replayable_prefix` | `StreamWAL.durablePrefix` |
| `link_may_discard` | `may_discard` | `Durability.LeafBeforeDiscard` |
| `link_lost_reply` | `rules::` NotFound on Lost | `Durability.lost_reply_silent` premise |
| `link_rotation_step` | `Rotation::step` | `StreamWAL.Next` / `PublishStep` |

Delete `link_round_publication` and `link_publication`, which are source projections, together
with the `round_publication_events` and `publication_events` generators.

---

## 5. Evidence besides proofs

**Trace replay.** The seeded simulator already schedules every storage point:
- `wal.write`, `wal.torn_tail`, `wal.sync`, `wal.publish_end`, `wal.marker_write`,
  `wal.marker_sync`, `wal.marker_rename`, `wal.directory_sync`, `wal.durable`
  (`wal.rs:465-466,712-739,757-775`).

The change is to emit a per-keeper storage trace with these rows:
- `decide(stream, entries, dep)`, `sync`, `publish(end)`, `release(token)`, `crash`;
- `reopen(images)`, `lose(s)`.

`lean/run_stream_traces.py` then gains a `durability` family that replays each trace through
`Durability.Step` and checks three things:
- D1 at every release;
- D3 at every reopen, comparing the recovered per-stream images against `image (log.take marker)`;
- D5 for every stream lost earlier.

This uses the existing scheduled-IO hooks and `simulation/recovery.rs`. No new fault injection
is needed.

**Negative controls.** Each mutation applies to shipped source, and each must fail at the named
law: in Verus, in the trace replay, or in both.

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | Send round replies before `write_round` (exists as the "early release" control of `5da3ee90`, and TLC `early-wal-reply`) | D1 |
| N2 | `Effect::Publish(written)` instead of `synced`, i.e. publish before the file sync | D2 |
| N3 | Marker with `end + 1` or the wrong segment sequence (exists) | D2, D3 |
| N4 | On `Failed`, retry the sync and keep serving | D8 |
| N5 | `replayable_prefix` ignores `end` and scans the whole file | D3 |
| N6 | Body-damaged frame treated as a torn tail (truncate and continue) | D4, and T-J5 through a promise regression in replay |
| N7 | Header-damaged frame skipped by scanning for the next valid CRC | D4 |
| N8 | Recovery serves before `Lose(s)` is published | D5 |
| N9 | Lost stream accepts `Create` or `Join` | D5 |
| N10 | `prepare_trim` skipped while the copy stays `complete` | D7 |
| N11 | Admission ack while ledger is incomplete | D7 |
| N12 | Manifest published before the pack sync | D6 |
| N13 | `dep` taken as the round *start* (off by one round) | D1 |
| N14 | A `done.send` added outside the gate | grep control and type error |

**Deployment evidence** stays as TJ §15.1 requires: per-device power-cut qualification,
including the rule that "the reply-before-sync build must fail acknowledged-record
reconciliation".

---

## 6. Implementation steps (ordered, with file ownership and gates)

Ownership note: the deletions in S6 also belong to other boundaries (timed → G12, restore →
G14, bookmark → G5/G6). This boundary owns only their **storage and reply hooks** in the files
listed. The Rust steps are serialized on `src/stream/keeper/mod.rs`.

| Step | Owns (exclusive) | Work | Acceptance gate |
| --- | --- | --- | --- |
| S1 | `verification/lean/Logkeeper/Kernel/Durability.lean` (new); the `Logkeeper.lean` import line | Model §3.1; prove D1–D8 and T-J5 against `StreamJournal`/`DurableAcceptor`. | `lake build` green. The axiom audit shows only `propext`, `Classical.choice`, `Quot.sound`. Lean-side controls (drop the `dep ≤ marker` guard; let `publish` exceed `synced`) fail at D1/D2. |
| S2 | `src/stream/keeper/gate.rs` (new); `verification/verus/stream_durable/*` (new) | `Gate`, `Released`, `lose`, `may_discard` with Verus specs and laws. | `verus/run.py stream_durable` green. N2, N4 and N13 fail at their named laws. |
| S3 | `src/stream/keeper/wal.rs` (`write_round`, `publish_end`); `src/stream/keeper/mod.rs` (`round` reply loop, `run`) | Shell executes gate effects; all replies go through `Released`; delete the direct sends. | Existing keeper tests, `scheduled_publication` crash-cut test (`wal.rs:458-495`), seeded sims green. N1 and N14 fail. |
| S4 | `src/stream/keeper/wal_replay.rs`; `wal.rs` (`replay`, `open`, quarantine functions); `checkpoint.rs` row `lost` flag; `verification/verus/stream_wal_replay/*` | `scan_segment` pure; `Lose(s)` decision replaces `DATA/QUARANTINE`; format `LKKEEP06` (fresh storage, hard cutover). | Verus green; N5–N9 fail; TJ §15.2 damage tests rewritten and green. |
| S5 | `src/stream/keeper/checkpoint.rs` (`Rotation::step`); `src/stream/keeper/ledger.rs` (`prepare_trim` → `may_discard`) | Rotation as a step machine; leaf-before-discard through P5. | N10–N12 fail; `ledger_records_round_trip_and_reject_damage` and checkpoint tests green. |
| S6 | Storage and reply hooks in `mod.rs`, `checkpoint.rs`, `offline.rs`, `durability.rs`, `transport.rs`; delete `restore.rs` and the `keeper/timed.rs` and `keeper/timed/` storage | Delete the timed stages, Restore/Damaged, the deletion wait, the HeadShare/SampleClock path, the `SealPolicy` call, the bookmark fields; make `SyncMode::Fsync` test-only. | `check_journal_wire.py` green after the wire tables are updated; `journal_contract::conformance` green; `grep` shows no `stage_round`, `restorations`, `deletions` or `QUARANTINE`. |
| S7 | `verification/link/{specs.json, stream_wal.py, Equivalences.lean, controls.json, inventory.md, README.md}` | Add the §4 links; delete the source projections. | `link/run.py` green. Each new control fails inside its named equivalence. |
| S8 | `src/stream/keeper/simulation/{recovery.rs, mod.rs}`; `verification/lean/run_stream_traces.py`; `verification/lean/Logkeeper/StreamTrace.lean` (durability rows) | Storage trace emission and Lean replay. | All seeds in `LOGKEEPER_SIM_SEEDS` replay. Trace mutation controls for D1, D3 and D5 fail. |
| S9 | `verification/formal-inventory.md` (J5/J6 rows → G4 local laws D1–D8, T-J5; the area count); TJ §8, §15, §15.2, §16, §18 | Docs. | The FI status for J5 is *Shipped-linked* and cites T-J5 and the gate links. |

The disk is nearly full on the design host. S1–S8 should run on the M1/M4 qualification hosts
(the Rex hosts), not here.

---

## 7. Owner decisions

**OD-D1. The loss record becomes a WAL decision (internal; no product guarantee changes).**
Delete `DATA/QUARANTINE` and record `Lose(s)` as a decision plus a checkpoint `lost` flag.
Recorded here because it changes the on-disk format and drops TJ §15.2's "damaged QUARANTINE
stops recovery" rule. **Recommend yes.** It is a hard cutover to `LKKEEP06`.

**OD-D2. What a scrub finding does (changes TJ §15 "changes no data").**

Options:
- (a) Report only. With `Restore` deleted per GL §4 #15, the damaged copy then stays a voter
  until its writer moves it.
- (b) The finding calls `lose(s)`: that keeper answers `NotFound` for `s` and G14 restores it.
- (c) As (b), but only when the leaf check corroborates the damage (pack CRC *and* ledger leaf
  mismatch).

**Recommend (b).** A-store says damage beyond the premises *is* member loss, and a member that
knowingly holds a damaged accepted record should stop voting. A systematic scrub bug fails
closed: the stream becomes unavailable, not unsafe. An alert on `lose` rate covers it.

**OD-D3. `sync_mode = "fsync"` leaves the operator config (changes `docs/operator-guide.md:49`
and TJ §12.1).**

Options:
- (a) Keep it.
- (b) Make it test-only (simulation and `Cluster` already install it:
  `simulation/network.rs:128`, `testing/cluster.rs:274`).

**Recommend (b).** On macOS the mode breaks A-store's power-loss premise, so a G4 ack would
not be durable. On Linux the two modes are identical (`durability.rs:9-14`).

**OD-D4. Physical reclamation gates no reply (consequence of GL OD-4; changes TJ §15 "A delete
… retires all old packs … before replying").**

Options:
- (a) `end`/`trim` waits for file retirement.
- (b) Logical removal (the floor in the WAL) is the ack. Reclamation is background, with a
  pending-reclamation metric. RTDB crypto-erasure remains the erasure guarantee.

**Recommend (b).** No G-guarantee names physical retirement, and (b) deletes
`deletions`/`rotating_deletions`.

**OD-D5. Keep the per-round durable-end marker (cost: one extra file sync, rename and
directory sync per round).**

Options:
- (a) Keep it (`LKWEND01` through `atomic_file`).
- (b) A two-slot in-place marker with one sync. This needs a **new storage premise**: syncing
  one slot never damages the other.
- (c) Drop it and treat a CRC failure at the tail as a torn tail.

**Recommend (a).** (c) breaks G1/G2 through amnesia (finding 6). (b) widens the premise set
that every deployment must qualify (TJ §15.1), for a latency gain that pipelining (§4) also
gets without a new premise.

**OD-D6. Keep per-stream loss (TJ §15.2), rather than whole-keeper loss for any body damage.**

Under the minimal lens the alternative is to delete the per-fragment header check and treat any
damage as identity loss.

**Recommend keep.** Once Lost is an image value (OD-D1), per-stream loss adds no law and no
file. It only adds a 4-byte check that the verified codec already covers. Deleting it would
turn one bit-flip into a whole-keeper move, which widens G14's A-loss exposure window for every
stream on the keeper. GL G14 already names quarantined copies, and fixing the repairer's
quarantine gap (TJ §18) remains a G14 task.
