# SHARD-v2: one version line, one database per shard

Status: **adopted by the owner on 2026-12-09**, who ordered its implementation end to end on RTDB main. SHARD-v2 replaces the parts of SHARD-v1 it names. Everything else in SHARD-v1 stands, including the §0–§5 model and the §13 as-built record. N = 1 is unchanged.

Origin: three independent designers reviewed SHARD-v1 as implemented. Over five rounds they wrote independent reviews, settled their disagreements, and signed off. All three signed rev 3. Two splits that remained were decided by a ruling, marked **[ruling]**. Tags (A), (B) and (C) name the designer behind an edit. Section numbers in parentheses, such as "(§7)" inside §1, refer to SHARD-v1 where they name a SHARD-v1 concept.

## 1. What stays from SHARD-v1

- Home's sequencer grants `(version, time)` per batch, on arrival. There is one version line, with early binding. Shards write version-monotone streams. `Version` and `Lsn` stay distinct types.
- Also kept:
  - global-record placement (§7), with the narrowing below;
  - epochs (V9);
  - place-prefixed iids;
  - per-shard catalog roots with a split frontier/through;
  - receipts at the anchor;
  - undeclared tables at HOME;
  - E-WINDOW's principle that no decision reads a clock.
- **A13 is kept** (A). A shard stamps home's global records at their own version `vg`, and claims compare against home's versions. That is about the version line, not stage 1.
- **A21 is kept** (A), with its shipping step now going to per-shard databases:
  - a possibly-landed home global keeps gating until recovery reads it back;
  - retention-only globals are shipped and don't gate;
  - a resumed home covers its adopted frames.
- **Unchanged:** flush, park, wake, fork, restore, split and merge (A).
- **A20, restated for `Xact`** (C, blocking; wording A). The gate starts when the global's version `vg` is assigned. The global's append waits until every `Xact` below `vg` is decided. A `Place` that involves a participant waits for that participant's open `Xact` (A). Without this, a `Restored{cap=400}` at 502 could commit while `Xact(500)` is still open on a non-home coordinator. `Xact(500)` would then commit everywhere above the cap.
- **No per-shard block leases**: they break strict serializability. There is one grant order. The sequencer runs as its own task, so a hot HOME table can't delay grants. Home has a warm standby that tails home's log.

## 2. Storage: one Logkeeper database per shard; stage 1 is deleted

- Every shard owns its own Logkeeper database, home included. Stage 1, where streams were multiplexed into home's log, has no production role. The testkit runs stage 2 over in-memory logs.
- **Deleted:**
  - A1;
  - A10 (home folding every stream's witnesses);
  - A19;
  - the shared-log trim of §8 (TrimLedger, TrimGate, the 2U bound);
  - home's role as a multi-stream appender.
- The first split creates the new shard's database. That is the only cost stage 1 used to avoid.

## 3. Completeness: the home `Mark`; idle markers are deleted

- **Record:** `Mark{w, lease_v, lease_t, last_grant: Delta | Full}` in home's stream. `through_t` is dropped because it overlapped `lease_t` (A).
  - A delta lists only the shards whose `last_grant` changed since the last Mark.
  - A full Mark lists every shard. Every K-th Mark is full, and so is the Mark folded into each home root checkpoint, so a reader starting at a root never scans back to genesis (A, B, C).
- **Participants owe versions** (A, B; the gap all of them found). `last_grant_s` counts every version at which s owes a record, including a version where s is an `Xact` participant. At `(v, v+1)` the sequencer lists each predicted participant in the Mark delta at v. A participant that is idle otherwise therefore can't look complete before its copy of `Xact(v)` lands.
- **Written when:** home folds the Mark into its own batch, coalesced to one append per keeper round. It writes one:
  1. on demand, when a reader or a feed asks;
  2. at lease extension;
  3. as a backstop, every `mark_backstop` (default 100 ms, tunable), only while a follower or feed is attached and some grant is unaccounted for.

  **[ruling]** The backstop stays. A pool node that can't reach home has no other way to advance. The "attached" state is a lease-like registration that home tracks, and it expires (B's note, accepted).
- **Never written** while home is idle, or at N = 1.
- **Reader check, V5′** (C, B: one text). Take the earliest durable Mark with `w ≥ v`, plus the latest full vector at or before it. Read the vector from the root of roots if home's log is trimmed. Shard s is complete through v iff:
  - s has a frame at or above `min(last_grant_s, v)`, or is fenced past it. A participant's copy at u counts as its frame at u.

  Every participant, or its successor under X6, writes a copy at every version u it owes. The copy is the `Xact` copy, the `Refuse` copy, or a `Void` copy when u was voided (C, rev 3). So one clause is enough. There is no "coordinator fenced, therefore complete" shortcut. Without that rule, a participant's unframed plain grant below a voided u could land after a reader had already passed it (C's and A's round-5 finding). The check is conservative when `last_grant_s > v`. A frame at g proves s complete through g, by monotonicity.
- **Feed latency:**
  - with an ask: one keeper round after the ask, plus the slowest active shard's lag;
  - without one: at most `mark_backstop` plus one round.
- **Deleted:**
  - shard-written idle markers;
  - the IdleMarker section;
  - the marker table and MARKERS_KEPT;
  - the marker timer each shard runs;
  - A7;
  - A12 (invisible marker versions);
  - `prev_s`.

## 4. Cross-shard: one `Xact` record; Slot / Settle / Apply / Void are deleted

Notation: coordinator C, participant p, and v, the transaction's version.

- **X1 Hold.** The sequencer grants `(v, v+1)` to C and names the predicted participants. It sends `Hold v` to each participant, and grants that participant nothing above v until the participant **acknowledges** the hold (C). A lost message would otherwise let p resolve above v without knowing.
- **X2 Durable prefix.** p answers C's read at `v−1` only from its durable stream, and only once every grant to p below v is framed and durable or voided (C). C appends `Xact(v)` only after every participant has answered on that basis. The check runs in parallel with the reads, so it adds no serial round.
- **X3 Commit point and outcome.**
  - C always appends `Xact{v, T, outcome, writes_by_participant}`, covering both versions of its framed grant, with `outcome ∈ {Commit, Refuse}` (A). The record becoming durable is the commit point.
  - `Refuse` covers the timed window and the transaction's own refusals. Every participant still writes a copy of a `Refuse`, which carries no writes, so completeness never stalls on an idle coordinator (A).
  - A **void** exists only when C fails before its `Xact` becomes durable (X7).
- **X4 Copy before later frames.** p may resolve later work in memory over the result straight away. It appends no frame above v before its own copy of `Xact(v)`, in the same batch or an earlier one. The copy is idempotent and keyed by v.
- **X5 No ack, no root above v before the copy is durable.** A client acknowledgement of work at or above v waits for the batch that holds the copy, and so does p's root `frontier ≥ v`. A read on p at or above v waits for the decision and may take it from C's stream.
- **X6 Successor.**
  - A new writer of p reads C's stream through C's installed end before resuming or answering above v, and applies any `Xact` naming p. If home's delivery list is lost, it reads the other shards' tails.
  - A new writer of C replays its own stream and re-sends its decisions.
- **X7 Atomic outcome.** v commits iff `Xact(v)` is durable in C's stream: for a failed C, iff it is at or below C's installed end (B). So it commits everywhere or nowhere. Otherwise every participant writes a `Void` copy at v, under the X4 ordering. This `Void` copy, rather than the next plain frame, is what closes the hole. The outcome is decided only by the installed end, never by a timeout or a fence certificate.
- **X8 Hold timeout.** After `slot_window_max`, p stops waiting and applies X6, failing C over if needed. If a participant never answers C's `v−1` read within `slot_window_max`, C appends `Refuse` (B). This rule exists for liveness only.
- **X9 Trim.** C trims `Xact(v)` only once every participant's copy is durable, or every participant's root covers v.
- **X10 Readers and feeds** merge by version. If p's copy isn't in yet, they take p's writes from `Xact(v)` in C's stream. The transaction is emitted once.
- **Cost:**
  - Normal case: the X2 wait for a durable prefix, plus one peer round trip, plus one keeper round on C. The participant's whole stream is held for that window.
  - Worst case: a held participant's coordinator dies. The participant waits `slot_window_max`, plus one detection interval, plus the X6 read (B).
- **Range holds are deferred.** No format change is needed to add them later. Build them only if testkit measurement at 1–10% cross-shard traffic shows a shard saturating.

## 5. Global records and the gate (V6 narrowed)

- `Place` and `Stream` gate only the giving and receiving shards. A shard failover gates nobody.
- **[ruling]** Every visible-class global gates grants to shards other than home. That covers definitions, custody revocation, `Restored`, erase and masking.
  - Globals queued in one gate window are batched at consecutive versions.
  - Gate windows are spaced at least `gate_window_gap` apart (default 10 keeper rounds, tunable) (B).
  - Home's own pipeline still speculates past a global, as V6 already allows (B).
  - B's ack-gating is rejected: it would need to void frames already written, which breaks §7.
  - A's proposal to stop erase and masking from gating is deferred. It may come later as a relaxation, gated on an audit showing that no write decision reads masked rows.
  - The erase-campaign rate through this gate is the throughput risk to measure (A).
- Global records mixed with placed writes stay refused in a cross-shard transaction.

## 6. Time

- **Law V11:**
  - `t` is non-decreasing in v, and ties are ordered by v.
  - Time-to-version returns the last version with `t ≤ x`.
  - The sequencer still emits strict µs, so N = 1 bytes are unchanged.
  - A testkit mode that emits ties is how the law gets verified.
- **Timed cross-shard writes are admitted.**
  - The window is judged once at the coordinator, on home's witnessed bounds: `not_before ≤ witnessed_lo` and `before > witnessed_hi`.
  - The upper bound is also enforced by `admit_before` on the keeper witness of C's `Xact` append (A). If it fails, the transaction is not committed, and C appends `Refuse` at its next attempt or its successor voids it.
- **Scoped cross-shard writes stay refused**, as a stated limit, until a placed counter exists.

## 7. Home failover (V9′)

The new home:
1. reads its installed end;
2. resumes above `lease_v` and `lease_t` of the last durable Mark;
3. beacons every shard;
4. grants nothing until **every shard has either registered the new home epoch or been failed over**. Shards refuse new grants from older home epochs.

A shard that hasn't registered within one detection interval is failed over (A, B). "Failed over" means the Logkeeper head CAS installing the shard's successor has completed, and that successor registers before it accepts grants (B, C). That bounds the stall to one detection interval, which meets req 7.

**[ruling]** Every shard must register, not each shard as it comes; C's per-shard variant is rejected. Scenario: a deposed home still holds unused versions inside its lease. Suppose the new home acknowledges T1 at `v > lease_v` on a shard that has registered. A zombie could then grant T2 at `v' ≤ lease_v` on a shard that hasn't, and acknowledge it after T1. That breaks strict serializability.

A frame granted by the old home stays valid across failover iff:
1. its version and time are at or below `lease_v` / `lease_t`;
2. its shard's own Logkeeper epoch is current;
3. no grant above `lease_v` was ever issued (the lease is durable before any grant above it);
4. no grant **to a shard other than home** was issued above an uncommitted gating global (§5) (B);
5. any home-coordinated `Xact` it depends on is at or below home's installed end.

A TLA+ model that includes the zombie must check that no frame granted under an old epoch lands above the successor's first beacon version, and that strict serializability holds across failover.

## 8. Laws

- **Unchanged:** V1–V4, V8.
- **Restated:** A13, A20 (for `Xact`), A21.
- **Changed:**
  - V5′: completeness from the Mark, including owed copies (§3);
  - V6′: the narrowed gate (§5);
  - V7′: cross-shard atomicity by `Xact`, X1–X10;
  - V9′: home failover (§7).
- **New:**
  - V10: a shard's log bytes are independent of other shards' traffic;
  - V11: time (§6).
- **Removed:**
  - A1;
  - A2 (replaced by the stated X cost);
  - A7, A10, A12, A14, A19;
  - the §8 trim laws.

## 9. N = 1

At N = 1 there is:
- no Mark, lease, `Xact`, hold, `Place`, extra database or epoch record;
- the grant is today's in-process reservation;
- strict time emission;
- frames byte-identical to today's apart from the version-flag bit.

Deleting stage 1 changes no N = 1 byte.

## 10. Open: to measure, not to design

- The cross-shard stall at 0.1, 1, 5 and 10% cross-shard traffic. This decides whether range holds are built.
- `Xact` payload size.
- The participant stall across AZs. The fallback is a Calvin-style input exchange.
- Erase-campaign throughput through the §5 gate.
- Whether the sequencer needs its own process.
- The cost of creating a database at the first split, against req 6's "no data copy".

## 11. Implementation order (RTDB)

Each wave lands on RTDB main commit by commit. Waves overlap only where their files are disjoint.

1. **Wave 1**
   - *stage-2 only*: delete stage 1. Home becomes a shard with its own database (§2).
   - *Xact*: replace Slot/Settle/Apply/Void (§4), with A20 restated (§1).
   - *time*: V11 and timed cross-shard admission (§6).
2. **Wave 2**
   - *Mark*: delete idle markers. Write the home Mark with its triggers and full vectors, including owed participants. Apply V5′ in reads and feeds (§3).
3. **Wave 3**
   - *gate*: V6′ narrowing and batched gate windows (§5).
   - *failover*: V9′, the registration round, and the rules for which frames stay valid (§7).
4. **Wave 4**
   - Testkit model laws for V5′, V7′, V9′, V10 and V11.
   - TLA+ obligations for §4 and §7, filed in PROOF-TASKS and owned by Codex.
   - Shell rules rebound to the v2 law text, landed with their code.
   - The §13 as-built record.

## 12. As built (RTDB main, 2026-12-09)

Every commit below was written without a build, per the owner's implement-first rule. The final build pass runs each commit's `VERIFY-DEBT.md` line. Proofs are filed in `PROOF-TASKS.md` for Codex.

| Section | Commits | As built |
|---|---|---|
| §2 one database per shard | 464b35c565, 768b94e210, 8f47b4c4f9, d781bd3bb5, 4d55430275, 1e3e9bb38c | Trim ledger and gate, the 2U bound and `batch-too-large` deleted. Each shard flushes on its own `UnpublishedGate` (unflushed bytes > U). Every split creates the receiver's database. Home appends only its own stream and refuses a foreign frame (`SHARD_STALE`). tx replay folds one stream. Park merges each own database into home. V10 test: a shard's log bytes don't depend on other shards' traffic. |
| §4 Xact | 2f01e72b57, d3ba2b23aa, 89529aab92, c173987b35 | `ShardRecord::{Xact, Copy}` (tags 52, 56); tags 43–46 retired. `shard/xacts.rs` replaces `slots.rs`. Hold acknowledged via `Home::ack_holds` (X1). `SLOT_WINDOW_MAX` drives liveness only (X8). A20 via `Home::decided_below`. X10 in `FollowerMerge::shares`. Timed cross-shard writes admitted, with `admit_before` on the Xact append. |
| §6 V11 time | d6b05076d4 | `check_record` and `SubmitFrame::decode` accept a tie. The change feed windows by position. `batch_at` documented as last `t ≤ x`. The model gets a `with_ties` mode and the `version-time` shell. |
| §3 Mark | d79735e1a1, d0476dcf81, 536b1c97bd, 95708aa9fa, af76091a78, a41ddceaba | `ShardRecord::Mark` (tag 57) replaces `VersionLease` (tag 51). Idle markers, the marker table and the multi-ordinal stream index deleted. `home/mark.rs` holds the triggers; `shard/marks.rs` holds V5′. A landed owed entry is retracted to 0. `ShardPort::register` is a TTL lease. |
| §5 V6′ gate | f945e05db2 | `shard/gate.rs` (`Armed`, `Reach`) and `reach_of`. Windows spaced `GATE_WINDOW_GAP` sequencer rounds apart, waived when no non-home shard holds a grant. |
| §7 V9′ failover | b2e51287cf | A resumed home holds a registry and grants nothing until every shard has registered or been failed over (`await_registration`). Shards refuse older home epochs (`register_home`). `HomeState::admit_granted_before` checks the five conditions. |

**Readings taken where the text left room** (each is noted in its commit):
- A "keeper round" in §5 is one sequencer grant batch, so no decision reads a clock.
- Gate globals take consecutive versions only within one grant batch.
- A globals-only window joins an open window rather than queueing behind it, which avoids a writer deadlock.
- `last_grant_s` may decrease after a release. Release is tied to admission plus a fence or takeover, never to a timeout. A strictly monotone value would leave an idle shard Busy after a trailing release. A model check must cover a lost reply on an own-log append followed by a release.
- Home's Mark is not held back by home's own open copy; readers exclude Marks from home's reach.
- A merge copies a tail of at most U bytes into home; data files are re-admitted by `Place` without copy (§10, req 6).
- Home's control frames no longer count toward its flush trigger.

### 12.1 Completed 2026-12-09 to 2026-12-10

| Area | Commits | As built |
|---|---|---|
| Wave 4 model laws | 30cd204b0c, fccce72723 | `model/protocol.rs`, a seeded simulator at N ∈ {1, 2, 4}. Laws V5′, V6′ (including "no grant to a non-home shard passes an armed global"), V7′ (home may coordinate), V9′ (deposed home, strict real-time order) and V10, with 13 `ProtoBugs` mutation controls. The v1 harness is deleted. |
| §7 condition 4 | f96369d007 | `HomeResume::gating_over` rebuilds the set from the old home's in-memory state. Ruling: production needs no durable witness, because condition 4 follows from the V6′ gate invariant, which the model checks. |
| Group commit | d44b2468a1 | One grant and one append per shard batch. Refusals are per request. A batch waits behind an open Xact. |
| Remote `ShardPort` | f34956e514, ba5ca69de0, c7dd391be0, 40099237a9, 2afb96671c, 6a7a39bde6, 27821a4e09 | The internal `rtdb.shard.v1` service (crate `rtdb-shard-api`, tonic) runs on the node's peer front. Only home listens and mail is pulled, so every call is keyed and safe under a lost reply. A batch is two calls, grant then submit. The role comes from the node certificate and the recorded seat. Remote split, adopt, failover, merge and peer reads are covered, with repeats judged by durable records. `adapter.v1` is unchanged. |
| Production runtime | 6cc27b803a, 92e76d78a7, a3196a41e5, 406cc8e345, eeeaac13df, 0b1cbe8d63, 6df3da78a1 | The writer seat lives in the same `Place` record. The operator `rtdb split` / `rtdb merge` go through the admin API and the lifecycle desk, and are not in `cell.v1`. The writer's wake starts the seated shards through the one `start_shards_with`. Merge re-admits the giver's files as a durable step, keyed by the `Place` version, before the giver is disposed of. |
| Errors | 5550c5cf8f, 2766bca675, 4d66723031 | Every shard error is a declared `Code`, and each text maps to exactly one kind. Decisions that cross a process match on Kind only. No new ErrorKinds; 101–119 are reserved for SHARD. |
| Index model (I10) | 898d8f4ca4, 3d848c5b9a, 3d659a59df, b8c5094b36 | `owner_at(place, cut)`. `PinnedCut` at every N holds retention, and `ReadPins` feed the flush and compaction floors. `PlacementChange` feed events. A pinned cut reads index sections through `repaired_sections_at`; a missing section refuses `section-missing`. Every shard apply path prefetches its index reads. |
| Erasure | 8fe22a78d6, e8c143b32c, a4884ed5b3, aa6b52cff9, 0896b8cc5f | `Erased{unit}`: an erase by unit is a gating global, and each shard keeps its own ledger of `UnitDigest`s. Every shard decides under the fork-family closure, read afresh before each batch on a family chain. Home resolves a family erase as a gating global, and a non-home batch before it gets `FAMILY_ERASE_UNRESOLVED`. The erase job purges every shard database of a member. |
| History floor | 7527c663ee, 64a0bad8cd, f3a0a0e438 | Shard roots record `writer_history_floor`. RaiseFloor is a gating global, and its reply waits for every shard's keyed acknowledgement; a silent shard gets Busy `floor-unacked`. The clamp is the minimum across shards and the reply names the shard. Every shard read path refuses CutRetired below the floor. |
| Expiring rows | 0986c44b0a | Already satisfied by `judge_at` at the granted time and `read_typed_at`; tests and a shell only. |

**Open (queued or waiting on RTDB):**
1. **Shard followers.** Their "floor in force now" check (`follower_floor_in_force`) and the erasure read gate (`FamilyClosure::require_resolved_at`) wait on RTDB's rt-raise-2 and er-forkrows-2 read-admission seam.
2. **Exact-seal submits** still serialise in the actor loop (lane v2-exact-batch).
3. **Flush resolution** (RTDB a6ec215f89): whether shard flushes need it (lane v2-flush-resolve).
4. **Followers use only the newest folded Mark.** Sound but conservative.
5. **Test gaps, all recorded in VERIFY-DEBT:**
   - a flushed giver's files in home's catalog after merge;
   - a host-level wake test with `options.node`;
   - shard follower reads;
   - an adopted-tail replay over an indexed table;
   - an end-to-end Purged state for a sharded member.
6. **Proofs** are filed for Codex: the TLA+ models `XactAtomic.tla` for §4 and the zombie model for §7, plus the Lean re-points.
7. **Nothing is built yet.** Every commit above waits for the final build pass.
