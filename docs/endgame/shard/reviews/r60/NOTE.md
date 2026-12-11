# R60: fork, restore and declared loss at N > 1 (design note)

Grounded in RTDB origin/main `fd076cca68` and logkeeper origin/main `1c94c248` (SHARD-v2 through §12.3, R56 §5.1). This is a design for a later implementation lane. Nothing here is built.

## 0. What the code already has (checked first)

**N > 1 mechanism, built but not wired.** `rtdb-shard/src/fork.rs` implements SHARD-v1 §8 as kept by SHARD-v2 §1:
- `roots_for_fork`, `shards_to_flush` and `child_catalog`: a fork at c flushes every placed shard whose listed root is below c. The child is born at N = 1. It lists each parent shard's root, read under the child's cap, and inherits no shard log record. `DbHead::fork_child` already drops the placement, with the comment "the child is born at one shard".
- `restore`: home's gating global `Restored`, taken through `begin_global_after_slot`, which refuses while home holds an Xact slot (A20). Each local writer with live rows flushes first. After the commit, each writer catches up, and `fold_own_headroom` and `fold_absent_owners` run (R59, fb5950006c).
- Each shard applies `Restored` in `ShardWriter::apply_restored` (`writer/adoption.rs:597`) through `HeadState::restored_shard`. It needs an empty live index and loads a per-shard census from `CensusSnapshot.entries`. Each shard records home's restores, so `check_not_undone` refuses on every shard (A13, `tx/transact/state.rs:131`).
- `Sharded::fork_roots`, `fork_catalog`, `restore` and `ShardedCore::{shard_fork_roots, restore_shards}` (`sharded.rs:1229–1264`, `1998–2004`).
- **I found no production caller.** The lifecycle reaches only home's `Forks` (`writer/multi/writer/ports.rs:607–634`):
  - `Forks::restore_to`, `fork_root`, `fork_point` and `fork_lost` contain no `is_sharded()` branch;
  - the cell desk's `DeclareLost` runs `loss_successor_root` → `fork_lost` over home's checkpoint alone (`cell/lifecycle/seats.rs:1236`).
  - So at N > 1 these paths are **unguarded and use home's root of roots as if it were the whole database.** I found no refusal for them. fd076cca68 says "restore at N > 1 stays refused", but no guard backs that.
- **Neither path covers remote seated shards.** `roots_for_fork` refuses `FORK_UNFLUSHED` for a lagging shard it holds no writer for. `apply_restored` on a remote shard with live rows fails `RESTORE_UNFLUSHED`.

**N = 1 restore, which the N > 1 path lacks** (`writer/multi/restore.rs:63–153`):
- the restorable floor and the cut proof (`RestoreCutProof::{ForkBirth, DeclaredLoss}`);
- the kept fork (`keep_undone`);
- the census snapshot;
- the sealed restore opening (`receipt_seals::record_restore_opening`, which is the restore chain);
- `reconcile_awake_row_deadlines`;
- `HeldAnswers::retire_before(at)`;
- `register_roots` and `publish_catalog`.

**What already survives a restore.**
- `DbHead::restored` (`fold-persisted/history/restore.rs`) rolls back only:
  - the lineage caps;
  - definitions;
  - text epochs;
  - row addresses;
  - staging;
  - the source.
- Retention, erasure, **placement** and census are kept ("monotone or erasure state"). Erases are never capped.
- The placement map holds these, so a restore keeps them already:
  - the R56 anchors, markers and owed `ScopedGrant`s (`UnitScopes` inside `ShardPlacement`);
  - the R40 reservation book (7284d7549e);
  - the R63 `Adoption` evidence (1c3269829c);
  - the Marks.
- The R62 cursor holds and R66 held sets are home state (814399149c, fd076cca68).
- The R53 receipt reads only the ledger and progress records (afaa1f1e4a). Its family window already names retired owner databases and the shard databases a root lists. `DisposalEnd::DeclaredLoss` exists.

**N = 1 declared loss.** These exist already:
- Logkeeper `End{Lost{successor}}`, checked by `LostEnd`;
- a successor born by `fork_lost` from the lost database's durable checkpoint (`ForkCut::DeclaredLoss`, `ForkOrigin::SucceedsLoss`);
- the successor reads its predecessor's erase ledger as family (`succeeds_loss` in `adapter_feed_family_basis`);
- aligned mode with an offset d (SHARD-v1 A6).

**R56 [PRE] 2 test.** 4c9f471c56 (unrun) covers an N = 2 in-place restore followed by a write: erase U at shard 1, restore to before the erase, write U, expect `unit-erased`.

R60 is therefore: wire the existing mechanism, close its gaps (remote owners, the N = 1 steps it skips), and add declared loss of one owner. No new restore primitive is needed.

## 1. The restore cut

**Definition.** An incarnation boundary is one version C on home's line. The new state is the database's state at C, for every place, read through the place's owner at the boundary under the cap `time(C)`. Placement is physical and is never rewound, as `DbHead::restored` already rules. A receiver holds its giver's flushed files by reference (`topology.rs:104`), so it can serve its places' history at C.

**Laws.**
- **RC1, prefix.** The new state is exactly the database's state at some version C. It is never a mix of owners at different versions.
- **RC2, atomic `Xact`.** For every `Xact(v)`:
  - if v ≤ C, every share is present. This holds because:
    - a participant's root with frontier ≥ v holds its copy (X5);
    - a coordinator's surviving prefix holds the record;
    - a grant pair (v, v+1) is one frame, so no frontier splits it.
  - if v > C, every share is undone by the cap at every owner. Each owner applies `Restored` before any later version (V6).
  - So no `Xact` is half applied (X3, X7).
- **RC3, decided.** `Restored` is appended only once every `Xact` below its version vr is decided (A20, already enforced by `begin_global_after_slot`). X8 bounds the wait. A lost coordinator's `Xact` is decided under X6 and X7 by its successor, with the installed end taken as the loss's durable point.
- **RC4, complete.** Every owner is complete through C by V5′ from surviving durable state alone: a root with frontier ≥ C, or C below the owner's first lost owed version.
- **RC5, floor (R1).** C ≥ the database's authoritative history floor.
  - For a loss to always have a cut, the R1 floor raise must also clamp to `min` over owners of their newest durable root frontier. That clamp is new; add it where `raise_restorable_floor_to` takes the shards' line floor.

**How each operation chooses C.**

| Operation | C | Owners' state at C |
|---|---|---|
| Restore to time T | `batch_at(T)`: the last version with t ≤ T (V11, so a tie group is never split) | Live owners. Each owner flushes its live rows itself before applying `Restored` (§6, S2). |
| Fork at c | c | Each placed owner's root at frontier ≥ c. A lagging remote owner is asked to flush through home's mail (S3). |
| Loss of a non-home owner s, home alive | u_s − 1. u_s is the least version of any grant to s (a plain grant, an `Xact` pair from its first version, or a participant copy) that s's durable root, the Logkeeper `DurablePoint` of s's database, does not cover. Home knows every grant from its sequencer state and Marks. | Survivors are live. s′ inherits s's durable root. If s had no grant above its durable root, C is the head and nothing is undone. |
| Loss of home | The home database's durable frontier f_H. Home's lost grants are unknowable, so this is the conservative choice. With several owners lost, take the min over the lost owners' durable frontiers. | Each surviving shard is flushed to frontier ≥ C by a transient writer seat on its own database (the existing `WriterSeat::Transient`, then `roots_for_fork` with the writers given). |

## 2. Declared loss of one owner while the others survive: the whole database, at one cut

**Decision.** The whole database is restored to C = u_s − 1. A cells-only restore is rejected.

**Why a cells-only restore is unsound.** Two counterexamples, each enough on its own:
1. **Read dependency with no record.** T1 commits on s at v1 > f_s and is acknowledged. T2 on q reads T1's row at v2 > v1 and writes q.
   - Shards a transaction only reads are never participants (fe77a35bd2), so no record links T2 to s.
   - Rolling back only s's cells leaves T2's effect without its cause. That state lies on no prefix of the version line, so strict serializability breaks.
   - A client that reads T1 and then writes q by a separate request creates the same dependency with no record of any kind.
2. **Breach of X7.** `Xact(v)` is coordinated by s with v > f_s. Its record was durable, so participant q wrote a Commit copy (X4), and then s's keepers were lost.
   - s's installed end is the loss's durable point, so X7 voids v.
   - q, however, holds a committed share. Keeping q's suffix leaves the transaction half applied.

**Why the steer's partial form is also rejected.** "Roll survivors back past the earliest `Xact` that touched the lost cells" can't be computed. Counterexample 1 leaves no `Xact` and no participant entry. The only partial cut that can be proven correct is the whole-database cut, so the proof obligation selects it.

**Shape: in place while home survives.** The database id, name, log, restore-marker chain and placement all stay. This reuses `Restored`, so feeds report one marker, `check_not_undone` refuses the undone interval, and no version is reused.
1. **Declare.** The operator declares s's database lost with `LossEvidence`, through the desk's `DeclareLost` aimed at a shard database. s's head becomes `End{Lost{successor: s′}}`. s′ is born by the existing `fork_lost` from s's durable checkpoint, or by `put_unflushed_loss_successor` when s never flushed.
2. **Stop client writes.** Home enters *Restoring*: every client commit is refused Busy `rtdb.shard/restoring`, which is retryable. Nothing acknowledged after the declaration can then be undone.
3. **Succession at vs.** Home appends a gating global `ShardSuccession{shard: s, lost: db_s, successor: db_s′, epoch: e+1, cut: C}`.
   - The placement map folds it as it folds a failover.
   - It fences s's epoch and discharges every grant to s below vs, which satisfies V5′'s "fenced past" clause.
   - It keeps the `ShardId`, so escrow blocks, held parts, `DueTarget` hints, `Adoption` evidence and the placement trail all keep naming the same owner.
   - C is recorded in it, so a home failover replays the procedure (V9′, A21).
4. **s′ opens as s's X6 successor.**
   - It reads coordinators' streams for `Xact`s naming s and re-sends its own decisions. An `Xact` coordinated by s and not in s's durable prefix is voided (X7).
   - It folds the database's erase ledger above its root (RE2) and re-registers anchors (RE4).
   - It serves nothing before it applies `Restored`.
5. **Restore at vr.** Once A20 holds, home appends `Restored{cap: time(C), position: C, cause: OwnerLost{s}}` with the per-owner `CensusSnapshot`. Every owner applies it (§6, S2). Home's next Mark is full, and home leaves Restoring.

**A `Place` in flight that involves s.**
- If s is the receiver, s′ adopts it: `Adopted` is keyed by the `Place` version.
- If s is the giver, the receiver adopts with `AdoptedTail::Lost`: the base is s's durable root and there is no tail. Everything above that base is in (C, vr) and undone.

**Home lost: a successor D′ born at N = 1.** Home's log carries the database's identity and its globals, so no in-place form exists. The N = 1 successor path is extended:
1. C = f_H.
2. Every surviving shard is flushed to C under a transient seat, which fences its orphaned writer.
3. D′'s root is `child_catalog(home's durable root, roots)`, born by `fork_lost` with `ForkCut::DeclaredLoss`. This is exactly a fork child that succeeds a loss.
4. D′'s first version is F′ (RV2).
5. D's surviving shard databases end as retired owners of D. They are disposed once D′ has materialized its inherited files (`ForkMaterialized`) and the R53 window settles their disposal.

## 3. What each new incarnation inherits or folds

"In place" covers both a restore and a non-home loss. "New database" covers a fork child and a successor after home's loss.

| State | In place | New database (fork child, or D′) |
|---|---|---|
| **Escrow blocks (R59)** | The rows are data, so they restore to C and conservation holds at C. Then every owner runs `fold_own_headroom` and `fold_absent_owners` (as `fork::restore` does today). s′ inherits s's rows, because it keeps s's `ShardId`. | The runtime start, or `open_writer` for an unplaced child, folds absent owners' blocks to home (fb5950006c, b3c7437070). Unchanged. |
| **Reservation book (R40)** | **Replayed.** It is in the placement map, which a restore never rewinds. A live turn keeps its place, and its attempt re-decides at the restored head. A turn whose attempt settled above C stays ended, and its receipt falls in the undone interval. | **Lapsed, with a reason.** `fork_child` drops the placement map. A D ticket presented to D′ is refused `rtdb/reservation-succeeded` (Expired kind), which names D′ and C. A turn is bound to (database, incarnation) (`turns.rs:64`), so the reason is decidable. |
| **Cursor holds (R62)** | Kept: retention is monotone. A cursor in (C, vr) meets the restore marker (`check_feed_resume`, `feed-restored`). The hold still clamps every owner's floor, s′ included. | Not inherited: `fork_child` drops pins. A cursor of D presented to D′ at a position p with C < p < F′ is refused `feed-restored` with D′'s `SucceedsLoss` marker. A position p ≤ C continues. |
| **Held answers (R42, R66)** | All retired. `Sharded::retire_held_answers(home, at)` runs at every owner and on home's manifests, s's database id included. This matches N = 1 (`retire_before(at)`). | Not inherited: the addresses are D's, so redemption fails as an invalid read witness. They lapse with D's disposal. |
| **Anchors and markers (R56)** | Kept, because `UnitScopes` is placement state. s's anchor changes in (u_s, vs) are lost with its log. s′ rebuilds them by RE4. | Dropped with the placement (N = 1 registers nothing). At the child's first split, the existing registration scan registers its retained versions (f727688379). |
| **Erase ledger, mask, owed entries** | Never rewound. The ledger and mark live outside every log. Home's owed `ScopedGrant` map is placement state. RE1–RE3 below. | D's ledger is read as family (`succeeds_loss` / ancestors, `AncestorMarks::Fresh`). D's entries above C are resolved at D′ through the unsharded member path (`apply_resolution`, K12) before D′ serves. |
| **Restore chain and markers** | One chain at home: `previous_marker` and the sealed opening on home's log. Each owner records the restore (`record_restore`, `MAX_RESTORES` = 64 each, so `RestoreCoverage` is identical across owners). s′ folds home's restores above its root as it catches up. | The child starts its own chain (`restores: _` in `fork_child`). D′'s birth is a `RestoreCutProof::DeclaredLoss`. |
| **Row deadlines** | Each owner reconciles its places' deadlines at the restore. This lifts N = 1's `reconcile_awake_row_deadlines` per owner. | Re-derived from D′'s catalog, as on the N = 1 loss path. Hints that name D's shards are dropped. |
| **Placement and Adoption** | Unchanged, apart from the succession's s → s′ at epoch e+1. | Born at N = 1. The placement policy then re-splits, and each split takes no copy (§5). |

**Erasure: never rewound, never resurrected (the steer's law, made explicit).**
- **RE1.** An erase whose ledger entry is written stays in force at every cut of every incarnation that descends from or succeeds the database. This holds whatever happens to its `Xact`, the restore cap or the loss. The ledger is the authority, not the `Xact` outcome.
  - Example: a scoped erase coordinated by a lost s and acknowledged (so K8 wrote its entry) stands, even though X7 voids its record.
- **RE2.** Every owner opened over an inherited root folds the ledger above that root before it serves or decides: s′, D′, and a restored owner. This uses the K9 fold set and `FamilyClosure`. A write of a closed unit is refused `unit-erased`, which is [PRE] 2, the restore-then-write rule.
  - Tests are owed at N = 2 for an in-place restore (4c9f471c56), a shard loss and a home loss.
- **RE3.** Physical removal stays independent of registration. K11 fingerprint sets find undone, capped versions of a closed unit in survivors' files, and remove them within `LEGAL_ERASURE_BOUND`.
  - The lost database is a retired member of the R53 window. It settles on its `DisposalEnd::DeclaredLoss`.
  - Its log segments died with the keepers that the operator's evidence confirms were terminated, so they fall under [PRE] 3 and need nothing new.
- **RE4.** s′ re-registers its anchor cells from markers. For each marker (U, X) at any owner whose anchor cell s′ owns, and which s′'s anchors lack, s′ writes the registration.
  - This is the R56 registration scan restricted to s's cells. It restores X12 for undone rows that are still in files.
  - Registrations that s′ lacks only widen what the erase must still reach. Safety meanwhile rests on RE1–RE3.

## 4. Version floors: no version is reused ([PRE] 1)

- **RV1, in place.** `Restored` takes vr from home's sequencer, above `lease_v`. Every later version is above vr. Versions in (C, vr) stay named, are marked undone and are refused by `check_not_undone`.
  - s′ frames only grants above vs, and its Lsns are its own.
  - So no (database, version) pair is ever reused, and a name-addressed version always means the same thing.
- **RV2, successor D′.** (D′, v) differs from (D, v) by database id. However, bare positions in `ChangeCursor.position` (data.v1) are addressed by name, so D′'s first version is F′:
  - F′ = max(the `version_ceiling` in D's head annex, the highest version in any surviving shard stream) + 1.
  - D′ is placed at F′ through the aligned offset d (A6).
  - `version_ceiling` is new: a field in `HeadAnnex` (`log/head_annex.rs`, tag v5).
    - Home raises it by a head CAS before any lease renewal would pass it, in strides of 2^32 versions. That is one CAS per 2^32 versions.
    - It lives in the Logkeeper head register, which survives the loss of the keepers, just as the erase ledger lives outside the log.
    - At N = 1 nothing writes it.
- Reading a cursor at D′:
  - a position ≤ C is an ancestor cut;
  - a position in (C, F′) is refused, as described in §3;
  - a position ≥ F′ is D′'s own.

## 5. Placement at the new incarnation

- **In place: the same shards.** A restore never rewinds placement. A loss replaces s by s′ under the same `ShardId`.
- **A new database: N = 1, then re-split.** Reasons:
  - The child can't inherit shard log records without breaking Logkeeper's single-parent fork proof and `masking_base` (SHARD-v1 §8).
  - Adopting D's shard databases would bring stream suffixes above C into a database whose versions start at F′.
  - Each re-split takes the giver's files by reference, so there is no data copy (req 6).

## 6. Seams (exact)

- **S1. Lifecycle dispatch.** `Forks::{restore_to, fork_root, fork_point, cold_fork_point, fork_lost}` (`writer/multi/restore.rs`, `fork.rs`) branch on `is_sharded()` into new `Plane` hooks (`writer/multi/plane.rs`), served by `ShardedCore::{restore_shards, shard_fork_roots}` (`sharded.rs:1998`).
  - The restore hook moves the N = 1 steps into the sharded path:
    - restorable floor;
    - kept fork, as `fork_roots(vr−1)` plus `child_catalog`, pinning home's root of roots and the shard roots it lists;
    - per-owner census;
    - sealed opening;
    - per-owner `retire_held_answers` and deadline reconcile;
    - `register_roots` and publish.
  - `fork_lost` on a sharded checkpoint takes the home-loss path (§2).
- **S2. Shard-side flush.** `ShardWriter::apply_restored` (`writer/adoption.rs:597`) flushes the shard's own live rows before `restored_shard`. A remote owner then needs no driver: the `Restored` ship is the request. In `fork::restore`, `writers` no longer need to be local.
- **S3. Remote fork flush.** A home mail item `FlushThrough{c}`, keyed by c and answered by the existing `PublishShardRoot` with frontier ≥ c. It is an additive `rtdb.shard.v1` mail variant with no new rpc. `roots_for_fork` waits on it instead of refusing `FORK_UNFLUSHED`.
- **S4. Owner loss.**
  - `cell/lifecycle/desk.rs`: `DeclareLost` gains a shard target (the shard database with its `LossEvidence`). This is an additive cell.v1 field.
  - `seats.rs` `loss_successor_root` applies unchanged to the shard database.
  - Home gains:
    - the *Restoring* state (`rtdb.shard/restoring`);
    - `ShardSuccession`, an additive `ShardRecord` tag folded by `ShardPlacement::fold_shard_record`;
    - the C computation from its grant state;
    - the `OwnerLost` cause on `Restored`.
  - s′ opens through `fail_over_own`'s writer path (`own_log.rs:543`) over the successor database.
  - `seated.rs::adopt_received` accepts `AdoptedTail::Lost`.
- **S5. Home loss.** `seats.rs::loss_successor_root` on a sharded checkpoint:
  1. transient seats on each surviving shard database, then `roots_for_fork(…, C = f_H)`;
  2. `child_catalog`;
  3. the aligned offset to F′;
  4. retire D's shard databases after `ForkMaterialized`.
- **S6. Floors.**
  - RC5's clamp in the N > 1 floor raise (`raise_restorable_floor_to`'s caller).
  - `HeadAnnex.version_ceiling` (RV2), raised from home's lease renewal (`home/own.rs`, `LEASE_VERSIONS`).
- **S7. Receipt.** `RestoreReceipt.restored` (`cell/records.rs:545`) and the `Lost` outcome gain:
  - `cut {version C, time}`;
  - `undone {from C+1, to vr}`, the interval of the version line that reads as never written, with the owners that had frames in it;
  - `cause ∈ {Restore, OwnerLost{shard, lost_db, successor_db, durable_frontier}, HomeLost{successor, F′}}`.

  All three are additive in cell.v1. They state the cut and exactly which data was lost.
- **S8. Erasure.**
  - RE2: the ledger fold before serving, at s′ and D′.
  - RE4: the marker-driven re-registration.

## 7. Cost

| Operation | Cost |
|---|---|
| Restore | One gating global, which holds non-home grants for one gate window. Each owner flushes at most U and retires held answers. No data copy. |
| Fork | Each lagging owner flushes at most U, then one root-of-roots publish (plus a mail round for remote owners). The child is born listing N roots. No copy. |
| Owner loss | The undone interval is [u_s, vr) on every owner. It is bounded by s's flush lag (s flushes at U unflushed bytes) plus the time from the physical loss to the declaration, during which grants to s stall. Client writes are refused for one succession round plus the A20 wait (≤ X8). If s held nothing unflushed, nothing is undone. |
| Home loss | The undone interval is (f_H, head], which home's U flush trigger bounds. The cost is N − 1 transient flushes, then re-splits by policy, each without copying. |
| Steady state | The only new cost is one head CAS per 2^32 versions. |

## 8. N = 1 unchanged

Every new path branches on `is_sharded()` or on placement. At N = 1:
- there is no home, so no `ShardSuccession`, *Restoring* state or annex ceiling is written;
- the `Restored` bytes are today's (a `CensusSnapshot` with the HOME entry);
- fork, restore and declared loss run today's code;
- RE1–RE3 restate N = 1 behaviour.

[PRE] 1 at N = 1 stays its own item. The annex ceiling could close it later, but that would change N = 1 behaviour, so it is not adopted here.
