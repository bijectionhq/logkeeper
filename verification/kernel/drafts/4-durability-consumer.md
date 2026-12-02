# Boundary 4: keeper durability, WAL to reply (consumer-first draft)

2026-12-02. Snapshot `521ad12d` (detached). Lens: consumer-first. Start from what RTDB Multi needs from one
keeper's disk, then derive the smallest keeper-local kernel that delivers it.

Abbreviations: **TJ** `verification/target-journal.md`; **GL** `verification/kernel/00-guarantees.md`;
**FI** `verification/formal-inventory.md`; **RTDB** `git -C ../rtdb show origin/main:dev/doc/rtdb-multi-writer-driven.md`.

---

## 0. Findings that drive this design (all checked in source)

1. **The protocol proofs assume restart is the identity, and nothing discharges it.**
   `StreamIO.lean:366`: `| restart {s k} : Next s (.restart k) s`, commented "the trace replay checks the WAL image".
   `DurableAcceptor.lean` has the same `restart` step that leaves the state unchanged (`every_step_preserves_durable_replies`, case `restart => exact sound`).
   So J1, J2, J4 and the no-fork theorems all rest on an unproved storage fact. **This boundary's job is to turn
   that step into a theorem.** That is the gap behind FI's J5 row: "Modeled".
2. **The reply gate is proved only as a list of source-order events, for one function.**
   `StreamWAL.lean:326-345` defines `RoundPublicationOrder events := events = [writeFrames, syncSegment, publishEnd, sign, wakeReaders, reply]`.
   `verification/link/stream_wal.py:round_publication_events` regex-projects the statement order inside `Engine::round` and `Wal::write_round`.
   It does not cover the other reply sites in `src/stream/keeper/mod.rs`:
   - `complete_stage` (line 751);
   - the `ClockSample` arm of `run` (line 675);
   - `deletions` and `restorations`, released after a checkpoint;
   - proof replies (`advance_proof`);
   - `observations` (`HeadShare`) after the round.

   The proof also does not show that the reply's *content* came only from state the synced frames cover.
3. **Quarantine is not modeled in the protocol.** `StreamWAL.lean:244-266` proves that quarantine is a filter that
   keeps intact streams. TJ §15.2 argues in prose that a quarantined stream behaves as "a member that crashed and never returned".
   `StreamIO.Next` has no step in which a keeper permanently loses one stream.
4. **Live and replay share one transition, but that equivalence goes through an unproved codec.**
   `state.rs:1617` says "Apply an admitted WAL entry. Replay uses the identical transition." The live path applies
   the admitted `Request` (`mod.rs:1252`). Replay applies `codec::decode_wal_request(...)` of the frame bytes (`wal.rs:1175`).
   `verification/verus/stream_wal_replay/README.md`: "The existing protobuf request codec remains the boundary".
5. **Fail-stop holds, but only by accident of `?`.** In `Engine::round`, `membership.apply` mutates `self.streams`
   *before* `self.wal.write_round(&buffer).await?` (mod.rs:1252 vs 1267). That is safe only because every
   `io::Error` exits `run` (`Keeper::start`, mod.rs:162) and drops all `done` senders. No law states this. A
   refactor that retries `sync_file` after `EIO` would serve state that was never synced.
6. **Damage outside the WAL does not count as loss.**
   - A packed record whose checksum fails returns `Unreachable` for that page (`read_io.rs:72-78`).
   - The scrub "changes no data" (TJ §15).
   - In both cases the keeper keeps voting and signing for the stream as a full copy, while it cannot produce those bytes for a `Sync`, `Recover` or salvage.

   With `Damaged`/`Restore` deleted (GL §4 row 15), nothing ever repairs this copy. G4's majority-of-durable-copies count then overstates by one.
7. **The durability mode can be weaker than A-store.**
   - `SyncMode::Fsync` is an operator option (`transport.rs:97`, `durability.rs:21-28`).
   - On Apple it "leaves the data in the drive's write cache".
   - `flush` silently falls back from `F_FULLFSYNC` to `fsync` on `ENOTSUP|EINVAL|ENOTTY` (`durability.rs:128-133`).

   Either way, a reply can precede true durability on a qualified deployment.

---

## 1. Guarantees delivered and assumptions

### 1.1 What RTDB actually needs from one keeper's disk

| RTDB need (source) | What it demands of a keeper | G-id |
| --- | --- | --- |
| R-G1 "Lossless through any single-zone loss" (RTDB §5 table, §4.8 ladder) | A positive acceptance reply means the entry survives this keeper's crash, or the keeper counts as lost for that stream. | G4 |
| R-G6/R5 "No other reachable keeper reports a different record at a position at or below S… a mismatch is a fault" (RTDB §4.8) | After restart, a keeper never reports a shorter or different history than one it replied about. | G1 |
| RTDB §4.2: restarted process at the same epoch gets `Fenced` | A `Sealed` promise, including the persisted proposer identity, survives restart. | G2.4 |
| RTDB §4.2 / A3: retry after `Unavailable` | A crash between publication and reply leaves the entry durable with no reply. The outcome stays "some prefix committed". | G3 |
| RTDB §4.8 "What makes salvage provable": "Every keeper durably keeps the newest certified head it has seen" | A stored certified head, and the records and leaves under it, are durable before any reply. | G11 |
| RTDB §4.11 / S1–S3: shares are over committed state | A round signature is computed only over state its synced frames cover. | G10 |
| RTDB §4.3 T0/T1: trim only behind a durable manifest | A floor is durable before the `Trim` reply. Records leave the disk only after a published checkpoint excludes them. | G6 |
| RTDB §4.8: one keeper lost; "Reads continue" | Storage failure stops this keeper (fail-stop), so the others carry the stream. | G13 |
| RTDB §4.10: no spare, "stays on two members (still durable)" | A damaged copy must be reported as loss, so that repair (G14) sees it. | G14 (input) |

**What RTDB never relies on at this boundary:**
- per-record `Restore` (RTDB has no call site; GL §4 row 15);
- reply after physical deletion (RTDB does cryptographic erasure: TJ §15 "RTDB completes cryptographic erasure");
- `SyncMode` selection;
- `keeper inspect/verify` (operator tooling);
- timed stage packs (OD-1 moves them out).

**Needs RTDB has that are under-specified today:**
- **N-a: damage outside the WAL is loss** (finding 6). Today a copy that cannot produce its bytes still votes.
- **N-b: a halted keeper is visibly lost.** The engine thread exits, but the process keeps answering
  `Unreachable` (mod.rs:162-165). The writer and repairer infer loss only through `lane_timeout`. Nothing restarts the keeper.
- **N-c: what "durable" means is a deployment property** (finding 7). R-G1 silently depends on it.

### 1.2 Guarantee fragments this boundary owns (keeper-local)

- **G4-K (reply durability).** If keeper `K` sends a reply for stream `X`, every WAL entry that the reply's content depends on
  is in `K`'s published durable prefix before the reply leaves. Then every later recovery of `K` either reproduces
  `X`'s state up to that point, or places `X` in `K`'s quarantine. G4 is G4-K plus the writer's majority rule.
- **G1-K (no keeper rewind).** For each stream, `K`'s recovered image extends every image `K` replied from, unless
  `X` is quarantined. This discharges `StreamIO.Next.restart`.
- **G2-K.** Promises and the persisted Seal identity are part of the image, so G1-K covers them.
- **G3-K (atomic entry).** Each entry, even when fragmented across rounds or segments, is recovered whole or not
  at all (`incomplete_entry_is_discarded`).
- **G6-K.** A floor is in the durable prefix before its reply. A checkpoint removes records only below a durable floor
  and keeps leaves and links.
- **G10-K.** Signing reads only covered state.
- **G11-K.** The stored certified head is in the image, so G1-K covers it.
- **Q (loss is a crash-stop).** Detected damage to any durable byte of `X` (a WAL body, a packed record, or a
  certified leaf mismatch) quarantines `X` on `K` durably and permanently. From then on, every reply naming `X` is
  `NotFound`. In protocol terms, `K` vanishes for `X`.
- **H (fail-stop).** After any storage error that follows a round's first state change, `K` releases no reply and
  runs no round until it recovers from disk.

### 1.3 Assumptions

- **A-crash.** In addition, a crash may leave any garbage past the published end of the newest segment.
- **A-store.** These are the four premises of TJ §15.1:
  - (S1) a successful file sync preserves the written bytes and length;
  - (S2) a successful directory sync preserves creations, renames and removals;
  - (S3) same-directory rename atomically replaces;
  - (S4) the single CRC premise: a damaged frame header, body or record fails its check.

  Damage beyond (S4) is outside the model: an undetected corrupt body is accepted (TJ §15.2 last line).
- **A-qualified (new, a deployment premise, named so the proofs can cite it).** S1–S3 hold for the configured
  sync primitive on the deployed device. The §15.1 qualification establishes it. OD-D2 makes the binary refuse to
  run where that cannot hold.

This boundary uses no keys, clocks or timing. Liveness (H's restart) uses A-sync only.

---

## 2. The minimal kernel

### 2.1 State

Per keeper (abstract; the Lean `Disk`/`Keeper` of §3):

```
Disk   = { base : StreamId → Image          -- published checkpoint (INDEX → row log → packs)
         , wal  : List Frame                -- frames since the checkpoint boundary
         , pub  : Nat                       -- published durable end (frame count; bytes in Rust)
         , q    : Set StreamId }            -- published QUARANTINE
Keeper = { disk : Disk
         , mem  : StreamId → Image          -- = fold apply base wal  (invariant I-mem)
         , held : List (ReplyId × Nat)      -- reply, and the frame count it depends on (cover)
         , mode : Running | Halted }
```

`Image` is the existing per-stream keeper state (`state::Stream`). The kernel treats it as opaque, together with one
deterministic transition `apply : Image → Entry → Image` (`Stream::apply`). The keeper-rules boundary owns
`apply`. This boundary needs only its determinism and its per-stream locality.

### 2.2 Primitives (exact Rust signatures, sans-IO)

New module `src/stream/keeper/durable.rs` (pure, Verus-verified):

```rust
pub struct Frontier { pub sequence: u64, pub end: u64 }        // ordered lexicographically
pub struct ReplyId(u32);

pub enum Event {
    Admitted { stream: StreamId, frame_bytes: usize, reply: ReplyId },  // a mutation applied to mem, frame buffered
    Observed { reply: ReplyId },                                         // a reply that reads mem (incl. refusals, pages, proofs)
    Close,                                                               // no more work this round
    Written, Synced, Published(Frontier),                                // shell reports completed I/O
    Failed,                                                              // any io::Error after the round's first Admitted
    Damage { stream: StreamId },                                         // scrub, read path or replay found damage
    QuarantinePublished,
}

pub enum Effect {
    Write { bytes: usize, at: Frontier },    // append the buffered frames
    Sync,                                    // sync_file(segment)
    PublishEnd(Frontier),                    // atomic_file(<seq>.end)
    Release(Vec<ReplyId>),                   // the ONLY way a reply leaves the keeper
    PublishQuarantine(BTreeSet<StreamId>),
    Halt,                                    // exit the process; supervisor restarts (OD-D4)
}

pub struct Gate { published: Frontier, open: Option<RoundPlan>, held: Vec<(ReplyId, Frontier)>,
                  quarantine: BTreeSet<StreamId>, pending_q: BTreeSet<StreamId>, halted: bool }

impl Gate {
    pub fn recovered(published: Frontier, quarantine: BTreeSet<StreamId>) -> Self;
    pub fn advance(&mut self, event: Event) -> Vec<Effect>;
    pub fn quarantined(&self, stream: StreamId) -> bool;   // admission answers NotFound via Observed
}

/// Pure recovery fold over decoded segment views (extracted from wal.rs::replay).
pub fn recover(base: Images, segments: &[SegmentView], known: &BTreeSet<StreamId>)
    -> Result<Recovered /* images, published, quarantine */, Refused>;
```

The rules `advance` implements are exactly these:
- `Admitted` and `Observed` set the reply's cover to the round's planned end (`round_end(start, bytes, cap)`, already verified).
- `Release` is emitted only for held replies whose cover is at most `published` (law L1). After `Published(f)`, it releases every held reply with cover ≤ `f`.
  This permits pipelined rounds later, with no change to the law.
- `Failed` leads to `Halt`, and `halted` is absorbing (L5).
- `Damage{X}` adds X to `pending_q`. It emits `PublishQuarantine` and holds every reply naming X until
  `QuarantinePublished`, which turns them into `NotFound` releases (L6).

The async shell (`Engine::round`/`run`, mod.rs) shrinks to:
1. Decide and buffer exactly as today, feeding `Admitted`/`Observed`.
2. Perform effects in order:
   - `Write` calls `buffer.write_to`;
   - `Sync` calls `sync_file`;
   - `PublishEnd` calls `write_durable_end`;
   - `Release` sends on the `done` senders;
   - `Halt` returns the error, and the process exits.
3. Hold all `done` senders in a slab keyed by `ReplyId`, so the only `done.send` in `src/stream/keeper/` sits in the `Release` arm.

That single site is a CI grep gate, which is stronger than the current per-function regex.

### 2.3 What is deleted, merged or moved out at this boundary

| Item (where) | Verdict | Reason |
| --- | --- | --- |
| Checkpoint-gated replies: `deletions` (mod.rs:1302-1306, 537), `rotating_deletions` | **Delete** (OD-D3, consequence of GL OD-4) | `End` plus `trim` replies when the link or floor is durable. Physical reclamation becomes a bounded background obligation with a metric. RTDB does cryptographic erasure. |
| `restorations`, `restore.rs` (126 lines), `Damage` marks in `state.rs`, the scrub's mark-keeping, `Damaged`/`Restore` requests | **Delete** (GL §4 row 15) | Replaced by Q: damage quarantines the stream, and G14 moves the copy. |
| `stage_round`, `complete_stage`, `DATA/timed-original`, `LKSTAGED` (TJ §8 "Timed stages") | **Move out** (GL OD-1) | Removes the second storage kind and the second reply gate. |
| `observations` (`HeadShare`, `SampleClock`) answered outside the release path | **Fold** (`HeadShare` into observe, GL §4 row 7). `SampleClock` moves to G12. | Every observe reply goes through `Release`. |
| Bookmark and replay fields in WAL `Sync`/`Trim` entries and `view` (`state.rs:1612-1613`, `wire.rs:126-127,149`) | **Delete** (GL OD-6) | Smaller WAL entry and checkpoint row. Needs format `LKKEEP06`. |
| `StreamWAL.RoundEvent`, `RoundPublicationOrder`, `reply_has_a_synced_segment_and_published_end`, `stream_wal.py:round_publication_events` | **Retire** after L1 lands | Replaced by the `Gate` machine and its link. |
| Scrub "changes no data" (TJ §15) | **Change** (OD-D1) | A finding feeds `Damage{X}`. |
| `SyncMode::Fsync` as a production option; silent `F_FULLFSYNC` fallback | **Restrict** (OD-D2) | Move to `testing`. Refuse to start where the full flush is unsupported, unless the mount is listed as qualified. |
| `offline::forge_certified` | **Keep under `testing`** | It is the H9 harness. |
| `offline::{inspect, verify, forget}` | **Layer (ops)** | They open storage via `Wal::open`, so they inherit the kernel. `forget` is a G11 maintenance law already stated in TJ §9. |
| Ledger frontier (`ledger.rs`) | **Keep, outside the reply kernel** | It is derived data: "Leaves of retained records can be recomputed" (mod.rs:1272). One law (L7) ties it to checkpoint retirement. |

Considered and kept:
- **The out-of-band durable-end marker.** It costs three syncs per round: segment, marker temporary file, directory.
- **Alternative rejected: an in-band round trailer** (one sync). It cannot tell a torn trailer from a rotted one.
  So bit-rot of the last acknowledged round's trailer would silently rewind acknowledged entries, which violates
  G1-K at the single-CRC premise.
- **Alternative rejected: a two-slot marker file.** It has the same rewind on rot of the newest slot.
- Today a damaged marker stops recovery (`read_durable_end`). That keeps detection, so the marker stays.

---

## 3. Core laws (Lean-ready) and the Lean model

New file `verification/lean/Logkeeper/KeeperDurability.lean`. It imports `StreamWAL` (codec, `scan`, `quarantine`,
`Rotation`, `Publication`) and `DurableAcceptor`.

```lean
variable {S Img E : Type} [DecidableEq S] (apply : Img → E → Img) (empty : Img)

structure Disk where base : S → Img; wal : List (S × E); pub : Nat; q : S → Bool
structure Keeper where disk : Disk; mem : S → Img; held : List (Reply × Nat); halted : Bool

def fold (d : Disk) (n : Nat) (s : S) : Img :=           -- per-stream replay of the first n frames
  ((d.wal.take n).filter (·.1 = s)).foldl (fun i f => apply i f.2) (d.base s)

def recover (d : Disk) : Keeper :=                       -- crash: keep only the published prefix
  { disk := { d with wal := d.wal.take d.pub }, mem := fun s => if d.q s then empty else fold d d.pub s,
    held := [], halted := false }

inductive Step : Keeper → Keeper → Prop
  | admit  (s e r)  : ¬k.halted → ¬k.disk.q s → Step k {k with mem := update k.mem s (apply (k.mem s) e),
                                                         disk.wal := k.disk.wal ++ [(s,e)], held := k.held ++ [(r, k.disk.wal.length+1)]}
  | observe (r)     : ¬k.halted → Step k {k with held := k.held ++ [(r, k.disk.wal.length)]}
  | publish         : ¬k.halted → Synced k.disk → Step k {k with disk.pub := k.disk.wal.length}   -- premise S1–S3
  | release (r n)   : (r,n) ∈ k.held → n ≤ k.disk.pub → Step k {k with held := k.held.erase (r,n)}
  | fail            : Step k {k with halted := true}
  | crash           : Step k (recover k.disk)                                  -- torn suffix discarded
  | damage (s)      : Step k {k with disk.q := update k.disk.q s true}        -- only after publishQ in Rust
  | checkpoint (n)  : n ≤ k.disk.pub → Step k {k with disk := rotate k.disk n} -- base := fold n, wal := drop n
```

The laws are numbered, and each one is a theorem.

- **L0 I-mem.** `Reachable k → ¬k.halted → ∀ s, ¬k.disk.q s → k.mem s = fold k.disk k.disk.wal.length s`.
  *Delivers:* the precondition of L2.
- **L1 Release is covered.** `Step k (release r n) k' → n ≤ k.disk.pub`.
  It is trivial by construction. The content is in the link: Rust `Release` ⇔ Lean `release`.
- **L2 Reply survives crash (main).** `Reachable k`, and `(r,n)` was released while `mem s = fold d n s`. Then for every
  reachable `k₂` after any steps including crashes, either `k₂.disk.q s` holds, or `∃ suffix, k₂.mem s = suffix.foldl apply (fold d n s)`.
  *Delivers:* G1-K, G4-K, G2-K, G11-K.
- **L3 Restart refines identity.** Define `proj s k : DurableAcceptor.State` (promised, latest, replies of stream
  `s`). Then `Step k crash k' → ¬k'.disk.q s → DurableAcceptor.Step (proj s k_released) (proj s k')` by `restart`,
  where `k_released` is the state at the last release.
  *Delivers:* it discharges `StreamIO.Next.restart` and `DurableAcceptor.restart`.
- **L4 Quarantine is a vanish.** `k.disk.q s → ∀ k₂ reachable from k, k₂.disk.q s ∧ (no admit/observe on s except NotFound)`.
  It adds `DurableAcceptor.Step.vanish` and `StreamIO.Next.vanish k s`. It re-proves the `StreamIO` invariants with `vanish`.
  *Delivers:* the Q law and TJ §15.2 points 2 and 3 as theorems.
- **L5 Halt is absorbing.** `k.halted → Step k k' → k' = k ∨ k' = recover k.disk`. No `release` and no `publish`.
  *Delivers:* fail-stop H.
- **L6 Quarantine precedes service.** A `NotFound` release for `s` requires `k.disk.q s`. Recovery publishes `q`
  before the first release (`Gate::recovered` takes the published set).
  *Delivers:* Q is durable.
- **L7 Checkpoint preserves recovery.** `n ≤ pub → recover (rotate d n) = recover d`, extending today's
  `reopen_recovers_each_stream`. In addition: `rotate` never drops a leaf or link, and drops records only below
  `floor (fold d n s)`.
  *Delivers:* G6-K, G11-K.
- **L8 Entry atomicity.** An entry fragmented over rounds or segments contributes to `fold` only when its last
  fragment is at or below `pub`. This is `incomplete_entry_is_discarded` plus `fresh_segment_discards_incomplete_entries`, lifted.
  *Delivers:* G3-K.
- **L9 Locality.** `fold d n s` depends only on frames of `s` (`replay_reads_only_its_stream`), and quarantining
  `t ≠ s` leaves `fold · · s` unchanged (`quarantine_keeps_intact_streams`).
  *Delivers:* "a damaged frame costs one stream".
- **L10 Signing reads covered state.** A share released with reply `(r,n)` is over `mem` at cover `n`.
  This is L0 applied to `sign`, which runs between `publish` and `release`.
  *Delivers:* G10-K.
- **Witnesses and negative theorems:**
  - `early_release_breaks_L2`: a machine whose `release` lacks `n ≤ pub` reaches a crash where `mem s` is shorter than a released image.
  - `retry_after_fail_breaks_L2`: `fail` followed by `publish` without `crash`, under a disk where `Synced` lied.
  - `quarantine_frame_only_breaks_L2`: skipping only the damaged frame rewinds a promise.

**Lean files.**

| File | Action |
| --- | --- |
| `StreamWAL.lean` | **Keep:** byte codecs, `word32`, `scan`, `quarantine`, `durablePrefix`, `Rotation`, `Publication`, `crash_recovers_across_index_rename`. **Retire:** `RoundEvent`, `RoundPublicationOrder`, `reply_has_a_synced_segment_and_published_end` (replaced by L1/L2). |
| `KeeperDurability.lean` (new) | L0–L10, `proj`, the refinement into `DurableAcceptor`. |
| `DurableAcceptor.lean` | **Restate:** add `vanish`. Keep `restart` as the target of L3. |
| `StreamIO.lean` | **Restate:** add `Next.vanish`. Annotate `restart` with L3 as its justification. |
| `StreamTrace.lean` | **Extend:** trace rows `Publish`, `Release`, `Halt`, `Quarantine` (see §5). Drop the `StreamReplacement` import (GL §4 row 24). |
| `Kernel.lean`, `StreamReplacement.lean` | Retired per GL §4 rows 24–25. Nothing here depends on them. |

---

## 4. Rust shape, Verus laws, links

**Verified kernel (pure):**
- `durable.rs::Gate::advance`, `Gate::recovered`;
- `durable.rs::recover`, a fold extracted from `wal.rs::replay` (lines 1093-1200), which keeps only decoding and file opening;
- existing `wal_layout.rs` (`round_end`, `replayable_prefix`, `frame_body_fits`, `checksum_matches`);
- existing `wal_replay.rs` (`fragment_end`, `replay_routes`, `next_record_at`);
- existing `wal_bytes.rs` codecs;
- a new `quarantine_bytes` (magic `LKQUAR01`, sorted IDs, CRC) moved out of `wal.rs:274-309`.

**Thin async shell:**
- `Engine::round` and `run` (mod.rs);
- `Wal::write_round` performs `Write`/`Sync`/`PublishEnd` and nothing else. Today it also updates `self.bytes` and `uncheckpointed`; those move into `Gate`;
- `read_io` and `scrub` report `Damage{X}` through the engine channel;
- `durability.rs` keeps only the syscalls.

**Verus (extend area `stream_wal`, add area `stream_durable`):**

| Law (laws.rs) | Statement |
| --- | --- |
| `release_requires_published_cover` | every `Effect::Release(ids)` returned by `advance` has `held[id].cover <= published` |
| `published_is_monotone` | `advance` never decreases `published` |
| `halt_is_absorbing` | `halted ⇒ advance(e) ∈ {[], [Halt]}` |
| `failed_after_admit_halts` | `Failed` after any `Admitted` in the open round ⇒ `[Halt]` |
| `quarantine_is_monotone_and_holds_replies` | `pending_q`/`quarantine` only grow, and no `Release` of a reply naming `X ∈ pending_q` before `QuarantinePublished` |
| `cover_is_round_end` | `Admitted` cover = `round_end(start, Σ frame_bytes, cap)` (reuses `round_marker_names_the_exact_synced_end`) |
| `recover_is_fold_of_published_prefix` | `recover` applies exactly the frames through each segment's end, skipping `q` (extends `stream_wal_replay`) |
| `quarantine_file_round_trip` | encode/decode of `QUARANTINE`; a torn or corrupt file is rejected |
| `wal_request_round_trip` | `decode_wal_request(encode_wal_request(r)) == r` on the logged fields (closes finding 4). Verus the hand-written canonical encoder (`AppendWireLayout` already linked); property-test the protobuf remainder until verified. |

**Verus to Lean link equivalences** (`verification/link`, generated from specs as today):
- `Gate::advance` guard for `Release` ⇔ `KeeperDurability.Step.release` premise `n ≤ pub`. This replaces `link_round_publication`.
- `replayable_prefix` ⇔ `StreamWAL.durablePrefix` (existing).
- `round_end` ⇔ `StreamWAL` round arithmetic (existing).
- `recover` per-stream fold ⇔ `KeeperDurability.fold`. This needs `wal_request_round_trip` plus the existing `ReplayRoute` and `NextRecord`.
- `keeps`/quarantine filter in `recover` ⇔ `StreamWAL.keeps` (new, `link_quarantine_keeps`).
- Transition table: each `Event`→`Effect` arm ⇔ one `Step` constructor. This is the "whole machine" link that GL §3 asks for.

---

## 5. Evidence besides proofs

**Trace replay.**
- Instrument the shell to log `Admitted/Observed/Written/Synced/Published/Release/Failed/Halt/Crash/Recover/Damage` per keeper.
- `StreamTrace.lean` gets a decidable `ValidDurabilityTrace` over these rows. `src/stream/keeper/simulation/playback.rs` exports traces from `seeded_stream_journal`, `seeded_reconfiguration` and `seeded_keeper_loss_repair`, and `lake exe` checks them.

**Crash-point oracle (DST).**
- `ScheduledIo` already names `wal.write`, `wal.torn_tail`, `wal.sync`, `wal.publish_end`, `wal.marker_write/sync/rename`, `wal.directory_sync` and `wal.durable` (wal.rs:707-757). For each seed, crash at every point.
- After reopen, assert L2 for every reply released before the crash: the recovered image extends the image at release, or the stream is quarantined.
- Add `EIO`-on-sync with a "page cache lies" model, in which bytes stay readable in process but are not durable.

**Negative controls** (mutations that must fail a named law, in `area.json` / `controls.json` and the DST):

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | release replies before `write_round` (exists: `stream-wal-release-reply-before-covering-sync`) | `release_requires_published_cover`, L1 link, DST L2 |
| N2 | delete `sync_file(&self.file)` (exists) | qualification §15.1 "reply-before-sync build", DST L2 under power-cut |
| N3 | publish end before sync (exists) | marker-order link, DST |
| N4 | wrong marker sequence or offset (exists) | `round_marker_names_the_exact_synced_end` |
| N5 | on `Failed`, retry sync and continue (fsyncgate) | `halt_is_absorbing`, DST `EIO` oracle |
| N6 | replay past the published end on the newest segment | `recover_is_fold_of_published_prefix`, `unpublished_suffix_is_outside_replay` |
| N7 | write `QUARANTINE` after the first served round | `quarantine_is_monotone_and_holds_replies`, DST "promise rewinds after second crash" |
| N8 | quarantine only the damaged frame, not the stream | `quarantine_frame_only_breaks_L2`, DST |
| N9 | live path drops the Seal identity that replay keeps | `wal_request_round_trip` link, DST same-epoch restart not `Fenced` (G2.4) |
| N10 | retire segments before the manifest rename is durable | `crash_recovers_across_index_rename` link (existing `publication` projection) |
| N11 | `sign` before `write_round` | L10 link, DST share over a non-durable head fails G10 verification after crash |
| N12 | scrub finding not forwarded to `Damage` | DST: damage a packed record on K, lose another member, salvage on K must not certify unreadable records. Salvage must fail closed R3 (RTDB §4.8), never succeed with missing data. |
| N13 | `SyncMode::Fsync` on the M1/M4 qualification hosts | §15.1 acknowledged-record reconciliation under power cut |

**Qualification.** Re-run §15.1 on the Rex hosts after `LKKEEP06`, with the reply-before-sync negative build.

---

## 6. Implementation steps (ordered, with file ownership and gates)

1. **Spec.** Rewrite TJ §15 intro, §15.2 and §8 to the one-gate model, Q, H and `LKKEEP06`. Update the FI J5/J6 rows to
   "G4-K: proved (L2), linked". Files: `verification/target-journal.md` (§8, §15), `verification/formal-inventory.md`.
   *Gate:* `verification/check_journal_wire.py` still green; the owner signs off on OD-D1 to OD-D4.
2. **Lean.** `verification/lean/Logkeeper/KeeperDurability.lean` (new); `DurableAcceptor.lean` (`vanish`);
   `StreamIO.lean` (`Next.vanish`, invariants re-proved); `StreamWAL.lean` (retire the round-event list after step 5).
   *Gate:* `lake build` passes; `#print axioms` lists standard axioms only; the three negative theorems compile.
3. **Pure kernel.** `src/stream/keeper/durable.rs` (new: `Gate`, `recover`, quarantine codec).
   `src/stream/keeper/wal.rs`: the `replay` body moves to `durable::recover`; `read_quarantine`/`write_quarantine` use the codec.
   *Gate:* `cargo test -p logkeeper keeper::` green. Build only the changed crate, and format only the changed files.
4. **Shell.** `src/stream/keeper/mod.rs` (`round`, `run`, `finish`; one `Release` send site; `Halt` exits the process);
   `src/stream/keeper/read_io.rs` and `scrub.rs` (emit `Damage`).
   Delete `restore.rs`, the `Damage` marks in `state.rs`, `deletions`/`restorations`. Timed stages are deleted by the OD-1 owner boundary.
   *Gate:* DST seed range plus the crash-point oracle green. A CI grep finds exactly one `done.send` in `src/stream/keeper/`.
5. **Verus and link.** `verification/verus/stream_durable/{laws.rs,proof.rs,area.json,README.md}` (new);
   `verification/verus/stream_wal_replay/laws.rs` (recover fold); `verification/link/stream_wal.py` (spec translation
   of the `Gate` guard, replacing the regex projection); `verification/link/Equivalences.lean`, `controls.json`, `inventory.md`.
   *Gate:* `verus/run.py stream_durable stream_wal stream_wal_replay` verifies. Every control N1–N11 fails as listed.
   `link/run.py` green.
6. **Format.** `LKKEEP06`: drop the bookmark and replay fields, timed stages and restore state, in `wal.rs`, `checkpoint.rs` and `checkpoint_bytes.rs`.
   *Gate:* a fresh-storage test, and refusal of `LKKEEP05` with a clear error.
7. **Durability mode (OD-D2).** `durability.rs`, `transport.rs`, `testing/cluster.rs`.
   *Gate:* a production build exposes no `Fsync`; startup on an unsupported full flush refuses unless the mount is qualified.
8. **Evidence.** `StreamTrace.lean` rows, `simulation/playback.rs` export, `119-stream-journal/EXPECTED.md` unchanged
   (`ReplyDurable` stays as the bounded check), §15.1 qualification on the M1 and M4 hosts.
   *Gate:* the trace checker accepts every seed in the range and rejects the N1/N5 traces.

---

## 7. Owner decisions

- **OD-D1. Detected damage outside the WAL quarantines the stream** (changes TJ §15, "The scrub changes no data", and replaces `Damaged`/`Restore`).
  Options:
  - (a) report only, as today, which leaves a copy that votes without its bytes;
  - (b) quarantine on a scrub finding;
  - (c) (b), plus quarantine on a read-path checksum failure or certified-leaf mismatch.

  **Recommend (c).** Damage is then one mechanism, the G4 majority count is honest, and G14 restores the copy.
  The cost is one copy move per damaged stream, which the guarantee list already accepted when it deleted `Restore`.
- **OD-D2. The durability primitive is not a runtime knob** (changes the `KeeperConfig.sync_mode` contract).
  Options:
  - (a) keep `Fsync` and the silent fallback;
  - (b) `Full` only in production, with `Fsync` under `testing`. Refuse to start where `F_FULLFSYNC` is unsupported, unless the mount appears in a qualification record;
  - (c) keep the option and add a metric.

  **Recommend (b).** R-G1 is otherwise conditional on configuration.
- **OD-D3. Deletion no longer replies after physical removal** (a consequence of GL OD-4).
  Options:
  - (a) keep the checkpoint-gated reply;
  - (b) reply when the `End` link or floor is durable. Physical reclamation is a bounded background duty with
    `logkeeper_unreclaimed_bytes`. RTDB keeps cryptographic erasure.

  **Recommend (b).** It leaves one reply gate, and no RTDB need depends on reply-after-unlink.
- **OD-D4. Storage failure exits the keeper process** (changes availability behaviour: today the engine thread stops and the process keeps answering `Unreachable`).
  Options:
  - (a) as today;
  - (b) `Halt` aborts the process, the supervisor restarts it, and recovery re-reads disk. The published marker
    makes this safe after `EIO`: the unpublished suffix is discarded (`replayable_prefix`), with no page-cache trust;
  - (c) (b), plus a refuse-mutations mode for errors raised before the round's first apply, such as `ENOSPC` at segment creation (`roll_segment` runs before `round`, mod.rs:870-872).

  **Recommend (c).** It closes N-b, and a full disk becomes backpressure rather than loss of every stream on the keeper.

Not owner decisions:
- keep the out-of-band durable-end marker (the cost is measured and the rejection reasoned in §2.3);
- whole-keeper replacement on header damage stays (TJ §15.2 "Why the header check is needed");
- the G14 boundary must treat a quarantined copy on a reachable keeper as a missing member, which the GL §6 drift already notes.
