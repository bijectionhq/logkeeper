# Boundary 4: keeper durability, from WAL to reply (converged)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`,
read-only). This document merges three independent drafts:
- `drafts/4-durability-minimal.md` (**M**);
- `drafts/4-durability-consumer.md` (**C**);
- `drafts/4-durability-proof.md` (**P**).

> **Revision note (2026-12-02).** Superseded in part by README revision 2: row 12's byte comparison is kept and generalized (X20, `LogView`); the reserve admits every record-free request and answers `Busy` (X28); `plan_round` threads `Activity` (X29); A-identity adds a `store_id` start check (ND20). The §6 ownership column is superseded by README G.2/G.2b.

Abbreviations: **GL** `verification/kernel/00-guarantees.md`; **TJ** `verification/target-journal.md`;
**FI** `verification/formal-inventory.md`; **RTDB** `git -C ../rtdb show origin/main:dev/doc/rtdb-multi-writer-driven.md`.
Paths without a prefix are under `src/stream/keeper/`. Nothing was built. I re-read every file
cited below. Section 0.3 lists the draft claims that turned out wrong.

---

## 0. Convergence record

### 0.1 What all three drafts found, confirmed in source

1. **The protocol proofs assume this boundary.** `StreamIO.lean:322-325` treats a delivery as
   one atomic step: "The keeper's round: decide, make the effect durable, then reply."
   `StreamIO.lean:365-366` makes a restart a stutter: `| restart {s k} : Next s (.restart k) s`.
   `DurableAcceptor.lean:63` has the same `restart` step, and `:157` discharges it with
   `exact sound`. Every G1/G2 proof inherits both premises. Study 117 names the missing theorem:
   "A concrete media and protocol refinement still has to prove that a recovered per-group
   projection admits the DurableAcceptor traces" (`117-shared-wal/README.md:36`). FI:47 still
   lists J5 as "Modeled".
2. **The reply gate is syntactic.** `RoundPublicationOrder` (`StreamWAL.lean:326-344`) is
   equality with one constant six-event list. `link/stream_wal.py:85`
   (`round_publication_events`) fills that list by matching source text in `Engine::round` and
   `Wal::write_round`. That shows the source spells the calls in order. It does not show
   that every reply goes through them, or that a reply's content survives a crash.
3. **There are many reply sites.** Today `done.send` / `reply.send` appears at `mod.rs:672, 715,
   721, 727, 738, 752, 774, 791, 797, 1307, 1325` and `read_io.rs:80`. Only `mod.rs:1307` is
   covered by the projection.
4. **The volatile image runs ahead of disk.** `membership.apply` mutates state (`mod.rs:1255-1257`)
   before `self.wal.write_round(&buffer).await?` (`mod.rs:1271`). Later requests of the same
   round are decided against the unsynced state. This is correct only because every reply
   waits for the round, which is output commit. No law states it.
5. **Fail-stop happens because of `?`, not because of a law.** A failed `sync_file` in
   `write_round` (`wal.rs:732`) returns `Err`. That error leaves `Engine::run`, and the WAL
   thread prints "stream keeper WAL stopped" (`mod.rs:159-165`). The process stays up. A
   refactor that retried the sync after `EIO` would serve state that was never synced.
6. **A durability knob voids A-store.** `TransportConfig.sync_mode` (`transport.rs:97`,
   installed at `:159`) accepts `Fsync`, which on Apple "leaves the data in the drive's write
   cache" (`durability.rs:9-26`). Separately, `F_FULLFSYNC` failing with
   `ENOTSUP | EINVAL | ENOTTY` silently falls back to `fsync` (`durability.rs:128-133`).
7. **The durable-end marker is forced.** Without it, an acknowledged round whose synced bytes
   later rot looks exactly like a torn unacknowledged tail. Recovery would truncate it, and the
   keeper would forget a promise. That breaks G1 and G2, not only G4. The marker
   (`LKWEND01`, `wal_bytes.rs:15, 199-214`) is written through `atomic_file` (`wal.rs:311-326,
   497-501`).

### 0.2 Facts only one draft found, confirmed and adopted

- **(P) The live path and replay agree only because of statement order.** The WAL logs
  `logged(request)`, which clears a Sync's leaves (`mod.rs:468-481`, encoded at `:1217`). The
  live path applies `work.request` only after `std::mem::take(leaves)` (`mod.rs:1249-1250`).
  Replay applies `codec::decode_wal_request(..)` (`wal.rs:1156`). Adopted as law D8.
- **(P) Volatile fields live inside the replayed state.** `Stream` holds `changed` (a watch
  sender), `touched: Instant`, `signed` and `damaged` (`state.rs:560-578`). `apply` writes
  `touched = Instant::now()` (`state.rs:1617-1630`). Recovery can equal live state only on a
  durable projection, and none is named today. Adopted as law D9.
- **(P) A failed ledger fill does not stop the Synced reply.** `let _ = self.ledger.fill(..)`
  (`mod.rs:1285-1292`) ignores the error, and the reply is still released. Today only the
  admission *signature* reflects it, through `ledger.complete` (`mod.rs:1396-1404`,
  `round.rs:203-226`). GL #16 deletes that signature, so the acknowledgement needs a law of
  its own (D18, OD-D5).
- **(P) Rust replay is single-pass; Lean filters first.** `replay` applies frames and skips a
  stream once quarantined (`wal.rs:1146-1148`). The quarantined states are removed after all
  segments (`wal.rs:613-616`). Lean runs `quarantine` then `scan` (`StreamWAL.lean:183, 244`).
  Nothing proves the two agree. Adopted as law D14.
- **(C) Damage outside the WAL is not loss.** A pack record that fails its checksum returns
  `Unreachable` for that page only (`read_io.rs:66-80`). The scrub "changes no data: replies,
  voting and availability do not change" (TJ:1656). Once `Restore` is deleted (GL #15), such a
  copy keeps voting and signing while it cannot produce its bytes for `Sync`, `Recover` or
  salvage. G4's count of durable copies then overstates by one. Adopted as OD-D2.
- **(C) A halted keeper is not visibly lost.** After the WAL thread exits, callers see
  `Unreachable` until an operator restarts the process. Adopted as OD-D4.

### 0.3 Draft claims corrected against the repository

- P says `StreamTrace.lean:444` already parses `wal.publish_end`. It does not: `StreamTrace.lean`
  has no WAL rows. The match is in `src/stream/testing/dst.rs:444`.
- P merges `offline::forget` into quarantine ("one function, not two"). They differ. `forget`
  keeps the chain and still serves chain reads (`offline.rs:446-478`, `Role::Lost` at `:34-36`).
  A quarantined stream answers `NotFound` to everything, including `Chain` (TJ §15.2). So
  `forget` stays a separate maintenance action (§2.4).
- M and C place the HeadShare and clock observations "around the round". The HeadShare
  replies are sent after `write_round` in the same function (`mod.rs:1311-1326`). So they are
  correctly ordered today. They are simply outside the projected `replies` list. The defect is
  structural (a second release site), not an ordering bug.
- C and P describe trim-before-leaves as unguarded in places. It is guarded: `prepare_trim`
  failure answers `TimedOut` and does not trim (`mod.rs:1189-1197`). The real escape hatch is
  the gap case in `ingest_through`, where the loop condition `file.ingested + 1 >= floor` is
  false and nothing is ingested (`ledger.rs:184`; doc comment at `:209-210`, "A keeper with a
  gap trims without them; it already needs a seed").
- C's line numbers for `complete_stage` (751) and the `ClockSample` arm (675) are off by one
  to three lines. The actual send sites are 752 and 672.

### 0.4 Disagreements and decisions

| # | Topic | M | C | P | Decision | Reasoning |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Where the loss set lives | `Lose(s)` WAL decision + checkpoint `gone` flag; delete `DATA/QUARANTINE` | Keep `QUARANTINE`, verify its codec, separate `PublishQuarantine` effect and `pending_q` | Keep `QUARANTINE`, verify its codec | **M: `Lose(s)` is a WAL entry; a lost stream is the image value `Gone`** (OD-D6) | Loss then needs no second durable format, no second codec proof, no separate publish effect and no "hold replies naming X" rule: `NotFound` replies decided against `Gone` wait on the gate like any reply (D13 becomes a corollary of D1). Durability ordering is unchanged: recovery writes `Lose(s)` and publishes it before serving, exactly where it writes `QUARANTINE` today (`wal.rs:617-619`). Damage to a `Lose(s)` frame classifies exactly as damage to the old file would: a body-damaged `Lose(s)` frame still loses `s`; header damage stops recovery. |
| 2 | Online damage | Scrub finding → `lose` | Scrub, read checksum and certified-leaf mismatch → quarantine | Scrub or read checksum → quarantine | **C's scope: any detected damage to a byte that cannot be recomputed locally** (OD-D2) | That is A-store as written: "damage beyond the premises counts as a lost member". The leaf case is needed because leaves below the floor are the only copy of the history a survivor must serve (G11). Leaves of retained records are derived and are recomputed, not lost. |
| 3 | Storage-failure behaviour | `Stop` | Halt + exit; and a "refuse mutations" mode for errors before the round's first apply | Exit with a distinct code | **One rule: every I/O error halts and exits. Disk-full becomes backpressure through a free-space reserve checked at admission** (OD-D4) | C's error-class split needs a per-effect premise that a half-done effect (for example a half-created segment) leaves a disk that recovery accepts. A reserve check is a pure decision on a sampled value. It gives the same backpressure with one failure rule. It also implements GL G6 "trim needs no space": `Trim`, `End` and `Lose` frames are admitted from the reserve. |
| 4 | Release law: rounds or covers | Per-reply `dep` (log position) | Per-reply cover, pipelining allowed | One open round (D4) as a law | **Covers are the law; one open round is today's implementation** | The cover law is weaker as an assumption and equally strong as a guarantee. A pipelined shell refines the same `Gate` with no new proof. P's sequential-round property stays a Verus `ensures` of today's planner, not a kernel law. |
| 5 | Durable-end marker cost | Keep; owner decision | Keep; not an owner decision | Keep | **Keep; not an owner decision** | No product guarantee changes. The two alternatives (an in-band trailer, a two-slot marker) both rewind acknowledged work when the newest marker rots, or need a new storage premise. |
| 6 | Durable projection `π` | — | — | Split `Stream` into durable `σ` and volatile | **Adopt (D9)** | Without it, "recovered = live" is false today (`touched`), so no refinement can be stated. The takeover drafts already treat `touched` as non-durable and reset at restart (`drafts/2-takeover-proof.md:122`). |
| 7 | `plan_round` purity | Not addressed | Not addressed | Pure over `(Image, PackView)`; ledger and pack reads become events | **Adopt** | D4 (cover) and D8 (applied = logged) are statements about the planning loop. They cannot be verified while the loop interleaves I/O (`mod.rs:904-1265`). |
| 8 | Ledger gap | `may_discard` returns `DropIncomplete` | Ledger is derived, one law | Ledger derived; joiner ack after fill | **A gap may exist only on a copy that has never acknowledged admission. An admitted copy that loses leaves below its floor is `Gone`** (D17, D18, OD-D2, OD-D5) | M's disjunction lets a voting member silently lose the leaves G11 requires it to serve. P's ack rule closes the joiner side. Treating irrecoverable leaf loss as member loss closes the rest and keeps one loss mechanism. |
| 9 | Lean layout | `Kernel/Durability.lean` | `KeeperDurability.lean` | `Durable/{Gate,Disk,Refinement}.lean` | **`Logkeeper/Kernel/Durable/{Gate,Disk,Refinement}.lean`** | P's split matches the proof structure (machine / premises / refinement). The `Kernel/` prefix matches the boundary-1 drafts (`drafts/1-authority-consumer.md:612`). |
| 10 | Verus areas | New `stream_durable` | New `stream_durable` | New `stream_gate` + `stream_checkpoint` | **`stream_durable` (gate, planner obligations, `Life` fold) and `stream_checkpoint` (rotation machine, snapshot identity)** | `stream_wal` already has 93 functions (FI:37). Checkpoint semantics are a separate machine. |
| 11 | Row-log and pack damage at recovery | — | — | Keep as keeper loss (OD) | **Keep; not an owner decision** | It is today's rule (TJ:1755). No guarantee needs per-stream recovery there. |
| 12 | Identical retry reads packs inside `decide` | — | — | Keep, packs immutable; read failure → damage (OD) | **Keep; not an owner decision** | Comparing digests would put A-crypto into G3, which GL §1 forbids for the kernel. The read happens inside planning (`state.rs:597-600`), so it is a `PackView` read under law D4. |
| 13 | Damage on a `QUARANTINE`/`Lose` record | Classified like any frame | Damaged file refuses the keeper | Damaged file refuses the keeper | **Follows from #1** | — |

---

## 1. Guarantees delivered and assumptions

### 1.1 Keeper-local obligations

This boundary delivers the keeper-local half of each guarantee below. The writer's quorum rules
(boundaries 1 and 2) compose them into the full guarantee.

| G | Local obligation (keeper `K`, stream `X`) | RTDB need |
| --- | --- | --- |
| **G4** | **G4-K.** A reply leaves `K` only after every WAL entry its content depends on is synced and covered by a published durable end. An admission acknowledgement also requires the copy's leaves below its floor to be durable (D18). | R-G1 "lossless through any single-zone loss" (RTDB §4.8) |
| **G1** | **G1-K, no rewind.** After any crash, `K`'s recovered image of `X` extends every image `K` replied from, or `X` is `Gone` on `K`. Recovery never rewrites a position. | R-G6, R5 "a mismatch is a fault" (RTDB §4.8) |
| **G2** | **G2-K.** A promise, with its epoch, proposal and the persisted proposer identity, is part of the image. G1-K therefore covers it, and a same-epoch restart stays fenced. The proposer identity is replayed only for a Seal entry (`wal_replay.rs`, `replay_routes`; used at `wal.rs:1177`). | RTDB §4.2 "Restarted process at the same epoch: `Fenced`" |
| **G3** | **G3-K, atomic entries.** An unanswered request has either no durable effect or its whole entry's effect. Entries are atomic across fragments, rounds and segments. A storage failure produces no reply, so the caller sees `Unavailable`. A definite refusal is released only after the state it read is durable, so it stays true after any crash. | A3, R-G4 |
| **G6** | **G6-K.** A floor is durable before its reply. A record leaves the copy only after its leaf is durable. Links and leaves never leave. `Trim` is admitted from the space reserve. | T0/T1, I4 |
| **G8** | The `End` entry is durable before its reply, through the same gate. Physical reclamation gates no reply (OD-D3). | RTDB §4.2 lossless source cut |
| **G10** | **G10-K.** A share is computed only over state at or below the published cover of the round that releases it. Kept shares are a regenerable cache (D19). | S1–S3 |
| **G11** | The stored certified cut, and the records and leaves under it, are part of the durable image. `Gone` is absorbing and durable before any reply that depends on it. | RTDB §4.8 "every keeper durably keeps the newest certified head it has seen" |
| **G13** | Fail-stop is visible: after an I/O error no reply is released and the process exits (OD-D4). Replay is bounded by `MAX_WAL_SUFFIX_BYTES` = 4 × 64 MiB (`wal.rs:29-30`) plus one admission (TJ:1683). | RTDB §4.8 "Reads continue" with one keeper lost |
| **G14** | **Input to G14.** Any detected damage that cannot be recomputed locally makes `X` `Gone` on `K`. `K` answers `NotFound` for `X`, and `List` reports the copy as `Lost`, so the writer and the repairer see it (OD-D6). | RTDB §4.10 |

**Q (loss is a crash-stop for one stream).** `Gone` on `K` refines "member `K` crashed and
never returned" for `X`'s ensemble (TJ §15.2 point 2). It counts against A-loss(f).

**H (fail-stop).** After any storage error, `K` releases no reply, publishes nothing and
writes nothing until a fresh process recovers from disk.

### 1.2 Assumptions (GL §1, made exact for storage)

- **A-crash.** A crash or power loss may happen at any instruction, then a restart. Any I/O call
  may fail. A crash may leave arbitrary bytes past the published end of the newest segment.
- **A-store.** The TJ §15.1 premises, written as the fields of a Lean `StoragePremise`
  structure, a hypothesis and never an `axiom`:
  - (S1) a *successful* file sync preserves the written bytes and length;
  - (S2) a successful directory sync preserves the preceding creations, renames and removals;
  - (S3) a same-directory rename atomically replaces; before the directory sync, recovery may
    see the old or the new file;
  - (S4) the single CRC premise: a damaged frame header, body, row or marker fails its check
    (TJ §15.1 last paragraph);
  - (S5) **new, explicit:** after a *failed* sync, the file's durable content is unspecified.
    S5 is why H exists. TJ leaves it implicit.

  Damage beyond S4 (a body whose damage keeps its CRC) is outside the model, as TJ:1756 says.
- **A-qualified** (a deployment premise, named so the proofs can cite it). S1–S3 hold for the
  configured sync primitive on the deployed device. The §15.1 power-cut qualification
  establishes it. OD-D1 makes the binary refuse to run where it cannot hold.
- **A-loss(f)** enters only through Q: a `Gone` copy is one lost member.

The boundary uses no A-keys, A-crypto or A-clock. CRC is an integrity check, not a
cryptographic one. D19 needs only that signing is a function of the signed statement. A-sync is
used only by G13 (restart after halt).

---

## 2. The minimal kernel

The kernel is a durable, round-published, stream-demultiplexed log of opaque entries over
any deterministic per-stream transition. It does not know what `Seal` or `Append` mean. The
keeper-rules boundary owns `decide` and `apply`. This boundary needs only their determinism,
their per-stream locality, and the monotone fields of the view (for D6).

### 2.1 State

```
σ             -- per-stream durable state: Rust `Stream` restricted by π (§2.3)
Life σ        := Live σ | Gone                       -- Gone is absorbing
Entry E       := Op E | Lose                         -- Lose is the only kernel-level entry
applyLife     : Life σ → Entry E → Life σ
  applyLife Gone _        = Gone
  applyLife _    Lose     = Gone
  applyLife (Live s) (Op e) = Live (apply s e)

Disk {
  base     : StreamId → Life σ          -- published checkpoint: INDEX → row log → packs
  log      : List (StreamId × Entry E)  -- whole entries after the checkpoint boundary, frame order
  synced   : Nat                        -- prefix covered by a successful segment sync (S1)
  pub      : Nat                        -- published durable end, after its directory sync
  pending  : Option Nat                 -- end renamed but not yet directory-synced (S3)
}                                        -- invariant: pub ≤ pending ≤ synced ≤ |log|

Keeper {
  disk   : Disk
  img    : StreamId → Life σ            -- volatile; = fold applyLife base log (I-img)
  held   : List (Reply × Nat)           -- reply and its cover (log length it depends on)
  halted : Bool
}
```

`image d n s := (d.log.take n).filter (·.1 = s) |>.foldl (applyLife · ·.2) (d.base s)`.

### 2.2 Primitives (exact Rust signatures)

Five pure primitives, Verus-verified. Everything else in `keeper/{wal,checkpoint,ledger,offline}.rs`
is one of these, a verified codec under them, or the shell.

```rust
// src/stream/keeper/gate.rs  (new; sans-IO: no std::fs, no tokio, no Instant)

/// A WAL position, ordered lexicographically.
pub(super) struct Cover { pub sequence: u64, pub end: u64 }
pub(super) struct Token(u32);                 // index into the shell's slab of `done` senders

pub(super) enum Event {
    Planned { end: Cover, held: Vec<(Token, Cover)> }, // a round plan: frames end at `end`
    Written(Cover), Synced(Cover), Renamed(Cover), Published(Cover),
    Failed,                                            // any io::Error, anywhere
}
pub(super) enum Effect {
    Write(Cover), Sync(Cover), Rename(Cover), SyncDirectory(Cover),
    Release(Vec<Released>),                            // the only way a reply leaves the keeper
    Stop,                                              // drop every sender; exit the process
}
/// Constructed only inside `Gate::advance`. The shell's send path accepts only `Released`.
pub(super) struct Released(Token);

pub(super) struct Gate {
    written: Cover, synced: Cover, pending: Option<Cover>, published: Cover,
    held: VecDeque<(Cover, Token)>, halted: bool,
}
impl Gate {
    pub fn recovered(published: Cover) -> Self;
    /// P1. The only transition. Returns effects in the order the shell must run them.
    pub fn advance(&mut self, event: Event) -> Vec<Effect>;
}

/// P2. Plan one round: decide and apply in arrival order, per-stream FIFO.
/// Every mutation applies `decode(encode(logged(request)))`, the value the WAL holds (D8).
/// A reply's cover is the end of the frames whose effects it read (today: the round end).
pub(super) fn plan_round(img: &mut Images, queue: &mut VecDeque<Work>, budget: RoundBudget,
                         packs: &PackView, leaves: &LeafView) -> RoundPlan;
//  RoundPlan { frames: Round, held: Vec<(Token, Cover)>, deferred: Vec<Work>,
//              plans: Vec<ReadPlan>, need: Vec<LeafNeed> }
//  A trim whose leaves are not durable is deferred with a `LeafNeed`, which the shell
//  satisfies before re-queueing (today's `prepare_trim`, mod.rs:1184-1197).
//  A `PackView` checksum failure yields `Lose(s)` work for that stream (OD-D2);
//  any other read error is `Event::Failed`.

// src/stream/keeper/wal_replay.rs  (extend)
/// P3. Recover one segment: whole entries through `end`, `Lose` for a body-damaged frame
/// whose header check holds, `Refused` for every other damage.
pub(super) fn replay_segment(bytes: &[u8], end: u64, newest: bool, pending: Fragments)
    -> Result<(Vec<(StreamId, Entry)>, Fragments), Refused>;
/// P4. Fold the checkpoint base and the segment entries into `Life` images.
pub(super) fn recover(base: Images, segments: &[Vec<(StreamId, Entry)>]) -> Images;

// src/stream/keeper/ledger.rs  (restate `prepare_trim`)
/// P5. Whether records through `through` may leave the copy.
pub(super) fn may_discard(through: Lsn, leaves_durable: Lsn) -> bool;   // through ≤ leaves_durable
```

`Gate::advance` implements exactly these rules:
- `Planned{end, held}` appends `held` and emits `Write(end)`. An empty round (no frames) only
  appends `held` with cover = `written`.
- `Written(c)` → `Sync(c)`. `Synced(c)` → `Rename(c)`. `Renamed(c)` sets `pending` and emits
  `SyncDirectory(c)`. `Published(c)` sets `published := c` and emits `Release` of every held
  reply with cover ≤ `c`, in order.
- `Failed` sets `halted` and emits exactly `[Stop]`. When halted, every event yields `[]`.

`Lose(s)` is a `Request` variant that exists only in the WAL entry codec. The transport rejects
it, so no client can lose a stream (G9). The engine enqueues it as internal work in three cases:
- recovery found a body-damaged frame of `s`;
- a `PackView` or scrub checksum failure on a record of `s`;
- a leaf mismatch, or ledger damage below the floor of an admitted copy of `s` (OD-D2).

### 2.3 The durable projection π

`σ = π(Stream)` holds `view` (without the OD-6 bookmark and replay fields), `chain`, `ended`
(today `deleted`), `departed`, `records`, `staging` and `bytes`.

The following move to a volatile `Activity` side table in the shell, and the split is enforced
by type:
- `touched` (G14's `idle_after` reads it; a restart sets it to now, as the takeover boundary
  requires);
- `signed`;
- `changed`;
- kept shares (a cache, D19).

`damaged` is deleted together with `Damaged` and `Restore`. The Rust shape is
`Stream { durable: σ, volatile: Activity }`, and `apply` takes `&mut σ` only. It has no
`Instant` and drops the unused `_keeper` parameter (`state.rs:1620`).

### 2.4 Deleted, merged, moved out (this boundary's files)

| Mechanism (where) | Verdict | Why |
| --- | --- | --- |
| `RoundEvent`, `RoundPublicationOrder`, `reply_has_a_synced_segment_and_published_end` (`StreamWAL.lean:326-344`); `round_publication_events` (`link/stream_wal.py:85`); `link_round_publication` | **Retire** once `link_gate_advance` lands | D1 and the whole-step link replace them. |
| `publication_events` regex (`link/stream_wal.py:30`) and `link_publication` | **Replace** by the `CheckpointMachine` link | The ordering becomes a verified machine, not a source spelling. |
| Timed stages: `stage_round`, `complete_stage`, `stage_writer`, `waits_for_stage`, `stages.*`, `LKSTAGED`, `DATA/timed-original` (`mod.rs:742-754, 906-955, 1273, 1327-1333`; `keeper/timed.rs`, `keeper/timed/`) | **Delete** (GL #1, OD-1) | It is a second durable store with its own reply rule. Without it the keeper has one WAL and one gate. |
| `SampleClock`, `clock_queries` (`mod.rs:672, 705-740, 1318-1321`) | **Move out** to G12 `stamp` (GL #3) | It touches no stream state. |
| `HeadShare` release after the round (`mod.rs:1311-1326`) | **Fold** into observe replies (GL #7) | One release site fewer. |
| `Restore`, `Damaged`, `restorations`, `rotating_restorations`, scrub marks, `Stream.damaged`, `restore.rs` | **Delete** (GL #15) | Replaced by `Lose(s)` (OD-D2) and G14. That removes the only reply gated on a checkpoint rather than a round (`mod.rs:793-797`). |
| `deletions`, `rotating_deletions`, `erased`, erase-mode rotation, delete-forces-rewrite (`mod.rs:464, 1046-1066, 1300-1306, 786-792`) | **Delete** (GL #8, OD-D3) | Replies gated on file erasure are a second gate. G8 needs only a durable `End`. |
| `SealPolicy` / `seal_allowed` (`mod.rs:70-90, 1027-1030`) | **Delete** (GL #12) | It removes a parameter from `decide`. |
| `bookmark` / `replay` in WAL `Sync`/`Trim` entries and the view | **Delete** (GL OD-6) | Smaller entries and rows. |
| `DATA/QUARANTINE`, `LKQUAR01`, `read_quarantine`, `write_quarantine` (`wal.rs:41, 269-309, 590, 617-619`) | **Merge** into `Lose(s)` entries and a `gone` row flag (OD-D6) | One durable format, one magic and one refusal rule fewer. |
| Ignored ledger fill before a complete `Synced` (`mod.rs:1285-1292`) | **Merge** into the gate | The ack waits for leaves (D18, OD-D5). |
| `SyncMode::Fsync` in production; silent `F_FULLFSYNC` fallback | **Restrict** to `cfg(feature = "testing")`; refuse to start unless qualified (OD-D1) | An ack under a voided premise is a G4 violation no proof can see. |
| `119-stream-journal/WALBridge.lean` (`replied_stream_image_survives_torn_tail`) | **Retire** | A special case of D6. |
| `117-shared-wal/SharedWAL.lean` | **Mark historical** | Theorem R discharges its stated open obligation. |
| `offline::{inspect, verify}` | **Layer (ops)** | They must open storage through the same `recover` (they already open "as the keeper does at startup", `offline.rs:5-9`). |
| `offline::forget` | **Layer (G11 maintenance)**; kept distinct from `Lose` | It keeps the chain for chain reads (§0.3). It becomes an offline `Forget(s)` entry through the same log instead of a direct checkpoint rewrite (`offline.rs:476`). |
| `offline::forge_certified` | **Keep under `testing`** | It is the H9 harness. |
| Durable-end marker; per-fragment header check; ledger; checkpoint; `KEEPER` identity file and `LOCK` | **Keep** | Forced (0.1.7); per-stream loss (TJ §15.2); G6/G10/G11; G6/G13; "a lost disk is a new identity". |
| Ingress classes, envelopes, payload worker, pinned packs, row-log compaction, the 4,096-leaf frontier interval, `backlogged` | **Implementation** | None of them can release a reply or change a recovered image. Each is free under the laws. |

Net effect: **one release site** (`Effect::Release`), down from twelve. Read pages and proof
scans become `ReadPlan`s that the shell runs only after their `Release`, which is what the code
already does for pages (`mod.rs:1308-1310`) and proofs ("The run loop starts the scan after
this round's preceding changes are durable", `mod.rs:987-988`).

---

## 3. Core laws and the Lean model

### 3.1 Lean files

| File | Verdict | Content |
| --- | --- | --- |
| `Logkeeper/Kernel/Durable/Gate.lean` (new) | New | `Event`, `Effect`, `Gate`, `advance` (executable, `Decidable` guards); D1–D4. |
| `Logkeeper/Kernel/Durable/Disk.lean` (new) | New | `StoragePremise`, `Disk`, `Life`, `applyLife`, `image`, `crash`, `recover`, effect semantics; D5–D7, D10–D17. |
| `Logkeeper/Kernel/Durable/Refinement.lean` (new) | New | D6 (the full statement), D18, D19, theorem R. Imports the abstract keeper. |
| `StreamWAL.lean` | Keep and restate | Keep the codecs, `scan`, `quarantine`, `durablePrefix`, `Rotation`, `Publication` and every theorem. Add `DurableEndWire`, the `lost` case of `byteFrame` (today `none => .damaged`, `:347-351`), and D14. Generalize `Rotation` from the assumed `boundary` (`:397`) to `load ∘ snapshot` (D15). Delete the three round-event declarations after S4. |
| `DurableAcceptor.lean` | Keep | The abstract target. Add `vanish` as a step (the abstract image of `Gone`). |
| `StreamIO.lean` (boundary 1 restates it as `Kernel/System.lean`) | Restate, owned by boundary 1 | Add `Action.lose (k)` with `Keeper.gone`, and `deliver` requires `¬gone`. The doc of `restart` cites theorem R instead of "the trace replay checks the WAL image". This boundary supplies the action's specification. |
| `StreamTrace.lean` | Extend | Durable rows (`planned`, `written`, `synced`, `renamed`, `published`, `release`, `failed`, `crash`, `recover`, `lose`). Drop the `StreamReplacement` import (GL #24). |

### 3.2 Model

```lean
namespace Logkeeper.Kernel.Durable
variable {S σ E R : Type} [DecidableEq S] (apply : σ → E → σ)

structure StoragePremise where            -- TJ §15.1; a hypothesis, never an axiom
  syncKeeps    : ...   -- S1
  dirKeeps     : ...   -- S2
  renameAtomic : ...   -- S3
  crcDetects   : ...   -- S4
  failedUnspec : ...   -- S5

inductive Step : Keeper → Event → Option Keeper → Prop        -- `none` = identity lost
  | admit   : ¬k.halted → k.img s ≠ .gone →                         -- reply r computed from k.img
      Step k (.admit s e r) (some { k with disk.log := k.disk.log ++ [(s, .op e)],
        img := update k.img s (applyLife apply (k.img s) (.op e)),
        held := k.held ++ [(r, k.disk.log.length + 1)] })
  | answer  : ¬k.halted →                                           -- refusal, observation, NotFound
      Step k (.answer r) (some { k with held := k.held ++ [(r, k.disk.log.length)] })
  | lose    : ¬k.halted →
      Step k (.lose s) (some { k with disk.log := k.disk.log ++ [(s, .lose)], img := update k.img s .gone })
  | sync    : ¬k.halted → Step k .sync (some { k with disk.synced := k.disk.log.length })
  | rename  : ¬k.halted → Step k .rename (some { k with disk.pending := some k.disk.synced })
  | publish : ¬k.halted → k.disk.pending = some n → Step k .publish (some { k with disk.pub := n })
  | release : ¬k.halted → (r, n) ∈ k.held → n ≤ k.disk.pub →
      Step k (.release r) (some { k with held := k.held.erase (r, n) })
  | fail    : Step k .fail (some { k with halted := true })
  | crash   : j = k.disk.pub ∨ some j = k.disk.pending →                    -- S3: old or new end
      Step k (.crash j) (some (recover k.disk j))                           -- held := [], halted := false
  | damageBody   : i < k.disk.pub → Step k (.damageBody i) (some (rot k i)) -- frame i classifies `lost`
  | damageHeader : i < k.disk.pub → Step k (.damageHeader i) none
  | checkpoint   : n ≤ k.disk.pub → Step k (.checkpoint n) (some { k with disk := rotate k.disk n })
```

`recover d j` takes `log.take j`, folds it into `img`, and treats every frame `rot` marked as
`Lose` for its stream. In `crash`, the bytes past the chosen end are dropped. That is justified
by `unpublished_suffix_is_outside_replay` (`StreamWAL.lean:322`), and the entry granularity by
`torn_tail_keeps_complete_entries` (`:208`) and `incomplete_entry_is_discarded` (`:276`).

### 3.3 Laws

Every law is a theorem over `Reachable` under `StoragePremise`.

**The gate (Verus `ensures` on `advance`, linked whole-step)**
- **D1 Output commit.** `Step k (.release r) (some k') → ∃ n, (r, n) ∈ k.held ∧ n ≤ k.disk.pub`.
  In Rust: every `Released` in an `Effect::Release` has cover ≤ `published`, and `published`
  was set only by `Published(c)` after `Synced(c')` with `c ≤ c'`.
- **D2 Ordering.** `k.disk.pub ≤ pending ≤ k.disk.synced ≤ k.disk.log.length`. All are
  monotone except under `crash` and `checkpoint`, which shift them together.
- **D3 Halt is absorbing.** `k.halted → Step k ev (some k') → ev = .crash _ ∨ k' = k`. There is
  no release, sync, rename or publish after `fail`. This is the fsyncgate rule, by S5.
- **D4 Cover is dependency.** A held reply's content is a function of `image d n` at its cover
  `n`. In the planner, a reply computed after admitting entries `1..m` of the round has
  cover ≥ the end of frame `m`. Today every cover is the round end.

**Crash and recovery (generic in σ and apply)**
- **D5 Recovery is a published prefix.** `Step k (.crash j) (some k') → ∀ s, k'.img s = image k.disk j s`,
  and `j ≥ n` for every released `(r, n)`. Proof: `durablePrefix`, `unpublished_suffix_is_outside_replay`,
  `encoded_frame_replays` (`StreamWAL.lean:312, 322, 353`), plus "end ≤ synced" (D2) and S3.
- **D6 Released replies survive (main local law).** If `(r, n)` was released, then for every
  later reachable `k₂`, including across crashes and checkpoints: either `k₂.img s = .gone`, or
  `k₂.img s` is reached from `image d n s` by applying a suffix of entries. With the keeper-rules
  lemma that `apply` is monotone on `promised`, `synced`, `tail`, `head`, `floor` and
  `chain_head`, and never changes a stored record, this gives G1-K, G2-K, G4-K and G11-K.
- **D7 Entry atomicity.** A fragmented entry changes the image exactly when its last fragment
  is at or below the chosen end, both live (`plan_round` applies only when `last`,
  `mod.rs:1230-1257`) and in replay (`incomplete_entry_is_discarded`,
  `continued_fragments_finish_after_rollover`, `fresh_segment_discards_incomplete_entries`,
  `StreamWAL.lean:276-295`).
- **D8 Live equals replay.** `plan_round` applies `decode(encode(logged(req)))`, and
  `decode ∘ encode = id` on logged requests. The Append instance is `stream_append_wire`. The
  general request codec is the open obligation.
- **D9 Projection.** `σ` contains no volatile field. So D5's equality is equality of `σ`, not
  of `π`-images. A mutant that keeps `touched` in `σ` does not type-check.

**Loss**
- **D10 Classification.** A frame in the published range is exactly one of `Intact`; `Lost s`
  (header check over `(len, stream, flags)` holds, body CRC fails); or `Refused` (every other
  case: failed header check, damaged continuation marker, short segment, bad marker). This is
  decided by the shipped `damaged_stream` (`wal.rs:261-267`), moved to `wal_bytes.rs`.
- **D11 Locality.** `lose s`, `damageBody i` with `streamAt i = s`, and `checkpoint` leave
  `img t` unchanged for every `t ≠ s`. This restates `quarantine_keeps_intact_streams`
  (`StreamWAL.lean:254`) and `replay_reads_only_its_stream` (`:379`) over `Life`.
- **D12 Gone is absorbing and silent.** `k.img s = .gone → Step k ev (some k') → k'.img s = .gone`,
  across `crash` too (by D5, since `Lose` is in the published prefix before any reply depends on
  it). Every reply naming `s` is `NotFound`, which carries no promise, vote, acceptance or
  share. `Create` and `Join` for `s` are refused for good (TJ §15.2 point 2).
- **D13 Loss before service.** A `NotFound`-because-`Gone` reply is released only after its
  `Lose` (or the damaged frame) is in the published prefix. With `Lose` in the WAL, this is a
  corollary of D1 and D4. No separate mechanism is needed.
- **D14 One pass equals filter then scan.** The Rust single-pass replay equals
  `scan ∘ quarantine` (`StreamWAL.lean:183, 244`) on every stream that is not lost.

**Checkpoint and ledger**
- **D15 Checkpoint transparency.** For every crash point of a rotation, recovery through
  `INDEX → rows → packs → WAL suffix` equals recovery over the full log. The structure exists
  (`reopen_recovers_each_stream`, `StreamWAL.lean:445`; `crash_recovers_across_index_rename`,
  `:598`). The new part is `load (snapshot l) = l` on `Life σ`, including the `gone` flag.
  Precondition: no entry is mid-fragment at the boundary (`mod.rs:815-821`).
- **D16 Retire after publish.** A segment, pack or row log is removed only after an `INDEX`
  that excludes it is durable (today `Ordered` / `publication_ordered`,
  `StreamWAL.lean:514-540`), restated over a `CheckpointMachine` with the same
  event/effect shape as `Gate`.
- **D17 Leaf before discard.** `may_discard through leaves = (through ≤ leaves)`. A record
  leaves the copy only through a trim or a floor-raising Sync planned after its leaf is durable.
  The durable ledger is a prefix of the leaves of committed records from the floor's history,
  and never extends past `head` (`ledger.rs:183-184`). Links and leaves never leave.
- **D18 Admission acknowledgement after leaves.** A complete `Synced` (the joiner's
  acknowledgement, which replaces the admission signature, GL #16) is released only when the
  fill is durable and the ledger has no gap. Otherwise the reply is `Unavailable`, and the
  writer re-sends the Sync. A gap may exist only on a copy that has never released this
  acknowledgement.
- **D19 Kept shares are a cache.** A kept share is a signature over a statement that is a
  function of `σ`-states at or below the published cover. Losing every kept share, as any
  crash before a checkpoint does (`mod.rs:1413`), changes the truth of no released reply.
  Signature validity is G10's business.

**The refinement theorem (the deliverable)**

**R `keeper_refines_atomic_durable_keeper`.** Let `Conc` be `Gate × Disk` with `crash`,
`recover`, `lose`, `damage*` and `checkpoint`, under `StoragePremise`. For every execution of
`Conc` there is an execution of the abstract system (today `StreamIO.Next` extended with
`lose k`; after boundary 1, `Kernel/System`) such that:
- (a) the released replies are exactly the `.reply` packets of `deliver` steps;
- (b) each crash maps to `restart` (a stutter), followed by `lose k` for every stream newly
  `Gone`;
- (c) each admitted but unreleased entry inside the recovered prefix maps to a `deliver`
  whose reply packet is then removed by `drop`;
- (d) each admitted entry outside the recovered prefix maps to no step at all (a lost request,
  allowed by A-crash).

Proof: a forward simulation whose abstract state is the image of the *published* prefix.
`admit`, `answer` and `lose` stutter. `publish` executes the entries in `(pub, n]` in log order
on the abstract keeper, and determinism of `decide`/`apply` gives identical replies. `release`
delivers. `crash` maps to `restart`. D1–D19 are the lemmas. R turns `StreamIO`'s two premises
(`:322-325`, `:365-366`) into conclusions, and moves FI J5 from "Modeled" to
"Shipped-linked".

**Witnesses** (in the repository's style, like `background_checkpoint_witness` and
`rename_crash_witness`):
- a reachable crash with `j = released < written`, where unreplied work is lost;
- a reachable crash with `released < j = written`, where unreplied work is kept;
- a body-damaged frame with an intact neighbour stream.

**Negative theorems:**
- `early_release_breaks_D6`: drop the `n ≤ pub` guard, and a crash yields an image shorter than
  a released one;
- `publish_after_fail_breaks_D6`: `fail` then `publish` without `crash`, under S5;
- `frame_only_loss_breaks_D6`: skip only the damaged frame, and a promise rewinds.

---

## 4. Rust shape

### 4.1 The verified kernel (pure, sans-IO)

| Function | File | Today | Verified as |
| --- | --- | --- | --- |
| `Gate::advance`, `Gate::recovered` | new `gate.rs` | Inlined in `Engine::round` and `Wal::write_round` (`mod.rs:880-1338`, `wal.rs:701-746`) | Verus `stream_durable`: D1–D4 as `ensures`, plus a `decreases` on held replies for G13. |
| `plan_round` | `gate.rs` | The `while let Some(work)` loop (`mod.rs:904-1265`), which interleaves `ledger.prepare_trim`, `ledger.page`, `ledger.proof` and pack reads | Pure over `(Images, PackView, LeafView)`. Verus: D4, D7, D8, plus `plan_round_cover_is_round_end`. |
| `may_discard` | `ledger.rs` | `prepare_trim` (`ledger.rs:209-219`) | Verus D17. |
| `replay_segment`, `recover` | `wal_replay.rs` | `replay` (`wal.rs:1093-1199`); pieces verified (`fragment_end`, `replay_routes`, `next_record_at`) | Verus D10 (with `classify`), D14 loop invariant, `recover` = fold of `applyLife`. |
| `classify` (from `damaged_stream`, `header_check`, `read_wal_frame`) | `wal_bytes.rs` | Unverified (`wal.rs:237-267`) | Verus D10: `classify(encode_fragment(s, f, p)) = Intact`; any valid header check with a bad body CRC gives `Lost s`. |
| `CheckpointMachine::advance` | `checkpoint.rs` | Ordering inlined in the worker (`wal.rs:792-948`) | Verus `stream_checkpoint`: D16. |
| `snapshot` / `load_row` | `checkpoint.rs`, `checkpoint_bytes.rs` | Bytes verified, semantics not | Verus `stream_checkpoint`: `load_row(encode_row(snapshot(l))) == l` (D15). |
| `round_end`, `replayable_prefix`, `encode/decode_durable_end`, frame codecs | `wal_layout.rs`, `wal_bytes.rs` | **Verified** | Keep unchanged. `advance` calls them. |
| `Stream::apply` | `state.rs` | Rules verified in `stream_keeper` | Signature: `fn apply(&mut σ, Entry) -> Result<Reply, Fault>`. Its laws belong to the keeper-rules boundary. |

### 4.2 The thin shell

- **`Engine::run`** (`mod.rs:623-686`): a select loop that turns channel input into `Work`,
  rotation completion into `CheckpointMachine` events, and scrub findings and read-checksum
  failures into internal `Lose(s)` work.
- **`WalIo::execute(effect) -> Event`** in `wal.rs`, about 40 trusted lines. One effect is one
  call:
  - `Write` → `Round::write_to`;
  - `Sync` → `sync_file`;
  - `Rename` → the temporary marker write, its sync, and `fs::rename`;
  - `SyncDirectory` → `sync_directory`;
  - `Release` → `oneshot::send` for each `Released`, then submit its `ReadPlan`s;
  - `Stop` → drop every sender and `std::process::exit` with a distinct code (OD-D4).

  Every `Err` becomes `Event::Failed`. There is no other control flow. The `ScheduledIo` hooks
  (`wal.rs:711-739, 757-775`; `testing/dst.rs`) wrap `execute` once, so simulated crash points
  are exactly effect boundaries.
- **Admission reserve.** Before planning, the shell samples free space. Below
  `reserve_bytes`, new mutations other than `Trim`, `End` and `Lose` get `Busy`. This is a
  planner input, not an I/O error.
- **Trusted residue**, stated in the area README: `execute` performs exactly the named
  syscall; `Released` is the only value the send path accepts. A CI grep fails on any
  `done.send(` or `reply.send(` in `src/stream/keeper/` outside `WalIo::execute` and the
  payload worker's plan runner.
- **Recovery (`Wal::open`)**: decode files, call `replay_segment` and `recover`, then plan one
  `Lose(s)` round for each newly lost stream and publish it before `Gate::recovered` serves.
  This takes the place of `write_quarantine` at `wal.rs:617-619`.
- **Format**: `LKKEEP06`, fresh storage (hard cutover). Changes: `Lose` entry kind, `gone` row
  flag, no bookmark or replay fields, no timed stages or restore state, no `QUARANTINE` file.
  `LKKEEP05` is refused with a clear error.

### 4.3 Verus

- **`verification/verus/stream_durable/`** (new; `laws.rs`, `proof.rs`, `area.json`, `README.md`):
  - `release_requires_published_cover` (D1);
  - `published_after_synced` and `positions_monotone` (D2);
  - `halt_is_absorbing` (D3);
  - `plan_cover_is_dependency` (D4);
  - `plan_last_fragment_applies` (D7);
  - `plan_applies_decoded_log_entry` (D8);
  - `life_fold_gone_absorbing` (D12);
  - `may_discard_needs_durable_leaves` (D17);
  - `synced_ack_needs_complete_ledger` (D18).
- **`verification/verus/stream_checkpoint/`** (new, split from `stream_wal`):
  `checkpoint_machine_retire_after_index` (D16) and `snapshot_load_identity` (D15).
- **`stream_wal`**: add `classify_lost_iff_header_ok_body_bad` (D10). No quarantine codec is
  needed (OD-D6).
- **`stream_wal_replay`**: add `replay_segment_invariant` (D14) and `recover_is_life_fold`.
- **General request codec**: `wal_request_round_trip` for D8. Verify the hand-written
  canonical encoder (its `AppendWireLayout` is already linked). Property-test the protobuf
  remainder until it is verified.

FI's area count goes from 8 on disk (FI lists 5, GL §6) to 10.

### 4.4 Verus-to-Lean links (`verification/link`)

| Verus spec | Lean reference | Link |
| --- | --- | --- |
| `gate::advance_spec` as a function `Gate × Event → Gate × Effects` | `Kernel.Durable.Gate.advance` | `link_gate_advance` (whole step; replaces `link_round_publication`) |
| `durable_end_wire` | `StreamWAL.DurableEndWire` (new) | `link_durable_end_wire` |
| `replayable_prefix` | `StreamWAL.durablePrefix` | `link_replayable_prefix` (exists) |
| `classify` | `StreamWAL.byteFrame` with the `lost` case | `link_classify` |
| `recover` per-stream fold | `Kernel.Durable.Disk.image` | `link_recover_fold` (needs D8) |
| `may_discard` | `Kernel.Durable.Disk.LeafBeforeDiscard` | `link_may_discard` |
| `checkpoint_machine::advance_spec` | `StreamWAL.publishEvent` / `PublishStep` | `link_checkpoint_advance` (replaces `link_publication`) |
| `replay_routes`, `next_record_at`, `frame_wire`, word codecs, append layout | as today | keep |

The bridge between this boundary's generic `apply` and the protocol's keeper step is not a link
here. Theorem R is instantiated with the abstract keeper's state and step through the
keeper-rules boundary's own links (`stream_keeper` and `StreamJournal`). This boundary exports
the generic theorem and the D8 obligation.

---

## 5. Evidence besides proofs

**Crash-point enumeration** (closes FI:72, "file metadata crash points … outside the bounded
simulation"). A harness records the `Effect` list of a seeded run. For each effect prefix, and
each crash choice the premises allow, it builds the disk image in a temporary directory and runs
the real `Wal::open`. The crash choices are:
- the unsynced segment tail is absent, half present, random bytes or zeros;
- the marker in its rename window is old or new;
- unsynced directory entries are present or absent;
- after an injected `EIO` on sync, the "page cache lies" model: the bytes stay readable in the
  process but are not durable.

It asserts D5 and D6 for every stream against an independent observer (the hashed admitted
entries and the released replies). Home: `simulation/crash.rs` (new), reusing `recovery.rs`.

**Trace replay through Lean.** `WalIo::execute` emits `(event, effect)` rows. `StreamTrace.lean`
gains a decidable `ValidDurabilityTrace`, and `run_stream_traces.py` replays every seed of
`seeded_stream_journal`, `seeded_reconfiguration` and `seeded_keeper_loss_repair` through
`Kernel.Durable.Gate.advance`. Any rejected trace fails CI.

**Loss scenarios** (`simulation/semantic.rs`):
- body damage in a frame of `X` beside frames of `Y` in the same round;
- damage in the middle fragment of a spanning entry;
- damage at a segment's first frame;
- online scrub damage of a packed record of `X`, then the loss of a second member, then
  salvage on `K`: salvage must fail closed (RTDB §4.8 R3), never certify missing data;
- a ledger gap on an admitted copy.

Each checks that `Y` stays exact, that `X` answers `NotFound` across restarts, that `List`
reports `X` as `Lost`, and that the writer or repairer replaces only that copy.

**Power-cut qualification** (TJ §15.1, `deploy/README.md#qualify-fsync`) stays the evidence for
`StoragePremise`. Add a row: "full flush supported on the qualified mount, or the keeper refuses
to start" (OD-D1). Run it on the Rex qualification hosts (M1 and M4) after `LKKEEP06`, with the
reply-before-sync negative build.

**Negative controls.** Each mutation applies to shipped source and must fail inside the named
law, link or scenario.

| # | Mutation | Must fail | Exists? |
| --- | --- | --- | --- |
| N1 | Release replies before `write_round` | D1, `link_gate_advance`, enumeration | Yes: `stream-wal-release-reply-before-covering-sync` (`controls.json:361`) |
| N2 | Publish the end before `sync_file` | D2, enumeration | Yes: `stream-wal-publish-end-before-syncing-segment` (`:345`) |
| N3 | Relax the closed-segment prefix | `link_replayable_prefix` | Yes: `stream-wal-relax-closed-durable-prefix` (`:377`) |
| N4 | After `Failed`, retry the sync and continue (fsyncgate) | D3, `EIO` enumeration | New |
| N5 | Apply `work.request` before taking the Sync leaves | D8 | New |
| N6 | Serve before the recovery `Lose(s)` round is published | D13; crash-then-`Create` accepts a forgotten stream | New |
| N7 | `classify` trusts `len` without the header check | D10, `link_classify` | New |
| N8 | Skip only the damaged frame, not the stream | `frame_only_loss_breaks_D6`, scenario | New |
| N9 | Start a rotation with a mid-fragment entry pending | D7, D15 | New |
| N10 | Retire segments before the `INDEX` rename and directory sync | D16 | Partly (regex); new as a machine control |
| N11 | Trim without durable leaves | D17 | New |
| N12 | Release a complete `Synced` when the fill failed | D18 | New |
| N13 | Release round `r+1` before round `r`'s publish | D1, D4 | New |
| N14 | Keep `touched` inside `σ` | D9 (does not compile) | New |
| N15 | Sign before `write_round` | D19 / G10-K, enumeration (share over a non-durable head fails verification after crash) | New |
| N16 | A scrub finding not forwarded as `Lose(s)` | Salvage scenario | New |
| N17 | `round_end` = `start + len + 1` | D5, `round_marker_names_the_exact_synced_end` | Partly |
| N18 | A `done.send` outside `execute` | CI grep; `Released` type error | New |
| N19 | Reply-before-sync build; `SyncMode::Fsync` on the qualification hosts | TJ §15.1 acknowledged-record reconciliation | Yes (TJ §15.1 row 1) |

Lean-side controls change `Gate.advance` (release on `Synced` instead of `Published`; drop the
halted guard) and must break `link_gate_advance` inside the named theorem.

---

## 6. Implementation steps

Each step owns the files listed. No other boundary edits them in the same wave. Rust steps are
serialized on `mod.rs`. Build only the changed crate, and format only the changed files, never
the whole workspace. The design host's disk is nearly full, so steps S1–S10 run on the Rex
qualification hosts.

| Step | Owns (exclusive) | Work | Acceptance gate |
| --- | --- | --- | --- |
| **S0** Remove the second gates | `mod.rs` (release section, `run`, `complete_rotation`), `restore.rs` (delete), `scrub.rs` (marks), the storage and reply hooks of `keeper/timed*` | Delete the timed stages, `SampleClock`, the `HeadShare` release, `Restore`/`Damaged`, the deletion-erasure replies and `SealPolicy` (§2.4). Depends on GL OD-1 and OD-4 and #12, #15. The owning boundaries delete their protocol halves. | Keeper tests pass. `git grep -n "stage_round\|rotating_restorations\|rotating_deletions\|SealPolicy" src/stream/keeper` is empty. The send sites are only `mod.rs` round release, proofs and `read_io.rs`. |
| **S1** Lean gate and disk | `verification/lean/Logkeeper/Kernel/Durable/{Gate,Disk}.lean` | D1–D5, D7, D10–D17, witnesses. | `lake build`. The axiom audit shows only `propext`, `Classical.choice`, `Quot.sound`. The three witnesses hold. The Lean controls break their theorems. |
| **S2** σ / volatile split | `state.rs` (struct, `apply` signature), `membership.rs` | `Stream { durable: σ, volatile: Activity }`; `apply(&mut σ, Entry)`. | Tests. N14 does not compile. `stream_keeper` still verifies. |
| **S3** Sans-IO gate | new `gate.rs`; `mod.rs` (`round` → `plan_round` + `advance`); `wal.rs` (`write_round` → `WalIo::execute`) | Extract the machine, the planner and the single executor. `ScheduledIo` wraps `execute`. Add the admission reserve. | New `stream_durable` area verifies. N1, N2, N4, N5, N13, N18 fail. The three seeded simulations pass on the existing seed range. |
| **S4** Link and retire the regex | `verification/link/{specs.json, Equivalences.lean, controls.json, stream_wal.py, inventory.md, README.md}` | `link_gate_advance`, `link_durable_end_wire`. Delete `round_publication_events`, `link_round_publication` and the round-event Lean declarations. | `link/run.py` passes. Every control fails inside its named theorem. |
| **S5** Loss kernel | `wal.rs` (`open`, `replay` split, delete quarantine I/O), `wal_bytes.rs` (`classify`), `wal_replay.rs`, `checkpoint.rs` (`gone` row flag), `scrub.rs` and `read_io.rs` (findings → `Lose`), `membership.rs` (`List` reports `Lost`) | D10–D14; online loss (OD-D2); `Lose` as an entry (OD-D6); format `LKKEEP06`. | `classify_*`, `link_classify` verify. N6, N7, N8, N16 fail. The loss scenarios pass. `LKKEEP05` is refused. |
| **S6** Checkpoint semantics | `checkpoint.rs`, `checkpoint_bytes.rs`, the worker part of `wal.rs` | `CheckpointMachine`; `snapshot`/`load` identity on `Life σ`. | `stream_checkpoint` verifies. `link_checkpoint_advance` replaces `link_publication`. N9, N10 fail. |
| **S7** Ledger laws | `ledger.rs`, the planner's `LeafNeed` | D17, D18 (OD-D5). Delete the ignored fill. | N11, N12 fail. `ledger_records_round_trip_and_reject_damage` passes. |
| **S8** Refinement | `Kernel/Durable/Refinement.lean`; `StreamWAL.lean` restatements; `DurableAcceptor.lean` (`vanish`); the `lose` action in `StreamIO.lean` / `Kernel/System.lean`, coordinated with boundary 1 | Theorem R, D6, D18, D19. Retire `WALBridge.lean`. | `lake build`. The G1/G2 theorems still check with `lose`. |
| **S9** Durability premise hygiene | `durability.rs`, `transport.rs`, `testing/cluster.rs`, `simulation/network.rs`, `deploy/README.md`, `docs/operator-guide.md:49` | OD-D1, OD-D4 (exit code, supervisor contract). | A production build exposes no `Fsync`. Startup refuses a mount without full flush unless it is listed as qualified. Qualification rerun on the M1 and M4 hosts. |
| **S10** Evidence in CI | new `simulation/crash.rs`, `simulation/playback.rs` export, `StreamTrace.lean` rows, `run_stream_traces.py` | §5 enumeration and trace replay. | All seeds replay. N1, N2, N17 are each caught by the enumeration without the proofs. |
| **S11** Docs | TJ §8, §15, §15.2, §16, §18; FI rows J5/J6 and the area table; `verification/verus/README.md`; `link/README.md` | Rewrite to the one-gate model, Q, H and `LKKEEP06`. FI J5 → "Shipped-linked", citing R and `link_gate_advance`. | `verification/check_journal_wire.py` and the doc link checks pass. |

Order: S0 and S2 before S3. S1 runs in parallel with S0–S2. S4 needs S1 and S3. S5 needs S3.
S8 needs S4, S5, S6 and S7. S10 can start after S3. S11 comes last.

---

## 7. Owner decisions

Each of these changes an existing product guarantee, contract or documented behaviour.

**OD-D1. The durability primitive is not a runtime knob** (changes `TransportConfig.sync_mode`
and `docs/operator-guide.md:49`; strengthens G4). *All three drafts agree.*

Options:
- (a) keep `Fsync` and the silent `F_FULLFSYNC` fallback;
- (b) `Full` only in production, with `Fsync` under `cfg(feature = "testing")` (the simulator and
  `Cluster` already install it: `simulation/network.rs:128`, `testing/cluster.rs:274`). The
  `ENOTSUP | EINVAL | ENOTTY` fallback refuses to start unless the data directory's mount is
  listed in a qualification record;
- (c) as (b), but log and continue.

**Recommend (b).** Otherwise R-G1 depends on configuration, and no proof can see it.

**OD-D2. Detected damage that cannot be recomputed locally makes the stream `Gone` on that
keeper** (changes TJ:1656 "changes no data"; completes GL #15).

Options:
- (a) report only. A copy then votes without its bytes, and G4's count overstates;
- (b) `Lose(s)` on a scrub finding;
- (c) `Lose(s)` on a scrub finding, a read-path checksum failure, a certified-leaf mismatch, or
  ledger damage below the floor of an admitted copy.

**Recommend (c).** It gives one loss mechanism, an honest G4 count, and G11's "serves its
leaves". The safety proof is the same one as for recovery-time loss (D12, theorem R). A
systematic scrub bug fails closed: the stream becomes unavailable, not unsafe. Add an alert on
the `Lose` rate.

**OD-D3. `End` and `trim` reply when the entry is durable, not after physical reclamation**
(changes TJ:1638-1645 "retires all old packs … before replying"; a consequence of GL OD-4).

Options:
- (a) keep the checkpoint-gated reply;
- (b) reply when the `End` link or the floor is durable. Physical reclamation becomes a bounded
  background duty with a `logkeeper_unreclaimed_bytes` metric. RTDB keeps cryptographic erasure
  (TJ:1645).

**Recommend (b).** No guarantee names physical retirement, and (b) deletes the second gate.

**OD-D4. Storage failure exits the keeper process; a full disk is backpressure** (changes
availability behaviour: today the WAL thread stops and the process keeps answering
`Unreachable`, `mod.rs:159-165`).

Options:
- (a) as today;
- (b) `Effect::Stop` exits with a distinct code, and the supervisor restarts the process into
  `recover`. The published marker makes this safe after `EIO`: the unpublished suffix is
  discarded (`replayable_prefix`) and the page cache is never trusted;
- (c) as (b), plus a "refuse mutations" mode for errors raised before the round's first apply
  (draft C);
- (d) as (b), plus a free-space reserve checked at admission: below it, new mutations other
  than `Trim`, `End` and `Lose` get `Busy`.

**Recommend (d).** (c) needs a premise for every partially completed effect. (d) gets the same
backpressure from a pure planner input, with one failure rule. It also makes G6's "trim needs
no space" a mechanism.

**OD-D5. A joiner's acknowledgement certifies durable leaves** (a consequence of GL #16, which
deletes the admission signature).

Options:
- (a) the acknowledgement certifies records only. Leaves below the floor are best effort, so a
  newly admitted member may be unable to serve G11 leaves;
- (b) a complete `Synced` is released only after the fill is durable and the ledger has no gap
  (D18). Otherwise the reply is `Unavailable`, and the writer re-sends the Sync.

**Recommend (b).** It is the precondition that GL's "keep the acknowledgement" relies on.

**OD-D6. The loss record is a WAL entry, and `List` reports lost copies** (changes TJ §15.2:
`DATA/QUARANTINE`, "a damaged `QUARANTINE` file stops recovery", and "leaves it out of `List`";
on-disk format `LKKEEP06`).

Options:
- (a) keep `DATA/QUARANTINE` and verify its codec;
- (b) record `Lose(s)` as a WAL entry and a `gone` row flag; delete the file; `List` reports
  `Gone` copies with status `Lost`.

**Recommend (b).** It removes a durable format, a codec proof, a publish effect and a
reply-holding rule. Loss becomes an image value under the same gate. `List` reporting is what
the takeover boundary needs to find quarantined copies on reachable keepers (GL §6, TJ §18;
`drafts/2-takeover-consumer.md:199`).

**Recorded decisions that are not owner decisions** (no product guarantee changes):
- Keep the out-of-band durable-end marker. It costs three syncs per round (segment, temporary
  marker, directory). The in-band trailer and two-slot alternatives rewind acknowledged work
  when the newest marker rots (§0.4 #5).
- Header damage, and damage to the row log, packs at load, the marker or the checkpoint, stay
  keeper loss (TJ:1749-1755).
- Covers, not rounds, are the release law. Today's shell keeps one open round.
- The ledger stays derived, with no per-round sync. D17 and D18 are its only laws.
- Identical-retry comparison keeps reading immutable packs inside planning. A checksum failure
  there is `Lose(s)`, and any other read error is `Failed`.
