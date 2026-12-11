# R60 rev 2: fork, restore and declared loss at N > 1

Grounded in RTDB origin/main as of fd076cca68, plus the R60 guard (32727d2bfe, 1e16928f76): fork, restore and loss at N > 1 now refuse with `rtdb.shard/restore-unsupported-sharded`. This rev answers review.md (SOUND WITH FIXES). Every finding is mapped in §9. Nothing is built.

## 0. Base: what exists

**The N > 1 mechanism, built but not wired.** `rtdb-shard/src/fork.rs` holds it:
- `roots_for_fork`, `shards_to_flush` and `child_catalog`. The child is born at N = 1 and lists each owner's root under its cap. `DbHead::fork_child` drops the placement.
- `restore`: home's gating global `Restored`, taken through `begin_global_after_slot`. That refuses while home holds a slot, and `Home::decided_below` waits on every open `Xact` below the record (A20).
- The R59 folds.
- `ShardWriter::apply_restored`, through `restored_shard`, with a per-owner census.
- `Sharded::{fork_roots, restore}` and `ShardedCore::{shard_fork_roots, restore_shards}`. These have no production caller. The guard now refuses every lifecycle path that would reach them.

**The N = 1 steps the sharded path lacks** (`writer/multi/restore.rs`):
- the floor and the cut proof;
- the kept fork;
- the census;
- the sealed opening (the restore chain);
- the deadline reconcile;
- `HeldAnswers::retire_before`;
- `register_roots` and publish.

**What a restore keeps.** `DbHead::restored` rewinds only lineage caps, definitions, text epochs, row addresses, staging and the source. Placement is kept, and with it `UnitScopes`, the reservation book, Adoption, Marks and owed `ScopedGrant`s. Retention, erasure and census are also kept. The erase ledger and the mark live outside every log.

**N = 1 declared loss.** It already has:
- Logkeeper `End{Lost{successor}}`;
- `fork_lost` from the durable checkpoint;
- `ForkOrigin::SucceedsLoss`, whose family mask reads the predecessor's ledger;
- the aligned offset d (A6).

R60 wires this mechanism, closes its gaps, and adds loss of an owner. The guard is lifted path by path as each lands.

## 1. The cut

An incarnation boundary is one version C on home's line. The new state is the database's state at C.

**Laws:**
- **RC1, prefix.** The new state equals the state at some C on the line.
- **RC2, atomic `Xact`.** Each `Xact(v)` is either wholly present or wholly absent. For v ≤ C, every share is in surviving durable state: a participant's root at frontier ≥ v holds its copy (X5), and a grant pair is one frame, so no frontier splits it. For v > C, every share is undone at every owner.
- **RC3, decided.** Every `Xact` with v ≤ C is decided from surviving durable state. Every `Xact` with v > C that names a lost owner is decided **undone by cut** (§2, L3). No other outcome is ever written for it.
- **RC4, complete.** Every owner is complete through C (V5′) from durable state alone.
- **RC5, floor.** C ≥ the authoritative history floor. The N > 1 floor raise is also clamped to the minimum over owners of their durable root frontier. That clamp is bounded in time by F2.
- **RC6, ties.** C is snapped down to the end of the tie group before it: C := `batch_at(t(C+1) − 1µs)`, the last version with t < t(C+1). The time cap then never keeps a frame above C (V11). At N = 1, times are strict, so this changes nothing.

**Choosing C:**

| Operation | C |
|---|---|
| Restore to T | `batch_at(T)`, which is already the end of its tie group |
| Fork at c | c, then RC6 |
| Loss of owners L, home alive | C = min over s ∈ L of c_s, then RC6. c_s = head if `issued_s` ≤ f_s, else f_s. f_s is the frontier at s's Logkeeper `DurablePoint`, read from its `End{Lost}` head. |
| Loss including home | C = min(f_H, f_s for each other lost s), then RC6. No surviving record of home bounds the grants home made to them. |

**F1: `issued_s`.** `issued_s` is a per-owner, monotone, durable **upper bound** on every version ever granted to s.
- It is raised in home's Mark, in the same discipline as `lease_v`: durable before any grant to s above it, raised to `lease_v` when s first takes a grant inside a lease. It is never retracted.
- It is carried in every full Mark and in the root-of-roots vector.
- Neither the retracting `last_grant_s` nor sequencer memory is ever used to choose a cut.
- The shortcut "nothing of s is lost" holds only when `issued_s` ≤ f_s.

**F2: a flush bound by age.** A full Mark asks each owner to flush when its oldest unflushed frame lies below the previous full Mark.
- This bounds f_s's lag behind the line to about two full-Mark periods, plus one flush, for every owner, a quiet one included.
- It also bounds the undone interval of a loss (§7) and RC5's floor pin.
- No decision reads a clock: the trigger is a Mark count.

## 2. Declared loss of owners while home survives: the whole database, in place

**Decision.** The whole database is restored to C. A cells-only restore, and the steer's partial rollback, are rejected:
1. Shards that a transaction only reads are never participants (fe77a35bd2), and a client's read-then-write leaves no record. A partial cut can therefore keep an effect without its cause, which is not a prefix (RC1).
2. A lost coordinator's durable `Commit` may already be copied at a survivor. Only a cut below it is consistent.

No partial cut can be proven correct. The whole-database cut can.

**The procedure.** It is one durable procedure. Each step is a home record that a failed-over home replays. Nothing in it lives only in memory.

- **L1: Declare.** The desk's `DeclareLost` takes a shard database as its target, with its `LossEvidence`.
  - Logkeeper seals s's head `End{Lost{successor: s′}}`. s′ is born by `fork_lost`, or by `put_unflushed_loss_successor`.
  - Home then appends a gating global `ShardLossDeclared{shard, lost_db, successor_db}`. From that record:
    - *Restoring* is derived on every replay. While *Restoring*, every client commit is refused Busy `rtdb.shard/restoring`, and home speculates nothing.
    - V9′ counts s as failed over.
    - s's epoch e is fenced.
  - If home finds a shard head already `End{Lost}` with no matching record, it appends the record itself before it grants. This covers a home failover between the seal and the record.
- **L2: Succession.** Home appends `ShardSuccession{shard: s, db: s′, epoch: e+1, cut: C}`, with C from §1. The record:
  - discharges every grant to s below it (V5′ "fenced past");
  - releases the X9 floor for every v > C that names s, since those versions are undone;
  - rejects every message from s at epoch e;
  - invalidates every completion of s above f_s (L5).
- **L3: Undone by cut.** From `ShardSuccession` on, every `Xact(v)` with v > C that names s is **decided undone by cut**.
  - `decided_below` counts it as decided.
  - s′ issues no X6/X7 decision for it.
  - No participant writes a `Void` over a `Commit`. A participant's durable copy simply falls inside the undone interval.
  - s′ re-sends decisions only for v ≤ C. All of those are in its root, because C ≤ f_s.
- **L4: s′ opens.** s′ catches up home's globals above its root. It applies RE2, RE4 and RE5 (§3), and serves nothing before `Restored`.
- **L5: Keys.** Every shard mail item, answer and completion is keyed by (shard, database, epoch). This covers:
  - `PublishShardRoot`, `XactFloor` and read leases;
  - `SeatHint`s;
  - pulled `StagingWork` and `ScopeWork`;
  - K6 report dues;
  - R62 delivery.

  The succession invalidates s's staged parts, read leases, X9 floors and report dues above f_s, so each is redone at s′ or refused. A zombie seat of s can no longer be credited, and s′ never meets s's "already done".
- **L6: Restore.** Once A20 holds, home appends `Restored{cap: t(C), position: C, cause: OwnersLost{…}}`. The cut is applied as in §4. Home's next Mark is full, and *Restoring* ends.
- **L7: One procedure.** A further declaration, or a restore-to-time, that arrives before `Restored` commits joins the procedure. C becomes the min of the candidates, recorded by a superseding `ShardSuccession`, and the receipt names every cause. A20 cannot deadlock on an owner that is lost but not yet declared: X8 bounds that wait, and once the owner is declared, L3 decides its `Xact`s.
- **L8: A `Place` that involves s.**
  - If s is the receiver, s′ adopts it, since `Adopted` is keyed by the `Place` version.
  - If s is the giver, the receiver adopts with `AdoptedTail::Lost`: the base is s's durable root and there is no tail. Everything above the base is undone.

**Home lost: successor D′ at N = 1.**
1. **H1: Declare.** The existing desk `DeclareLost` of D.
2. **H2: Flush the survivors.** Each surviving shard database gets a transient seat. The seat fences the orphaned writer and runs X6 before it flushes, so its owed copies at v ≤ C are in its root (X5). It then flushes to C.
3. **H3: Build the root.** D′'s root is `child_catalog(home's durable root, roots, P*)` (§5), born by `fork_lost`.
4. **H4: Version floor.** D′'s first version is F′ (RV2).
5. **H5: Retire D's shard databases.** They end as retired owners of D. They are disposed only after `ForkMaterialized` **and** once every carried R62 hold has passed C or lapsed (§3). The R53 window settles them by `DisposalEnd`.

## 3. What each new incarnation inherits or folds

| State | In place (restore, owner loss) | New database (fork child, D′) |
|---|---|---|
| **Escrow (R59)** | The rows restore to C. Each owner, local or remote, runs `fold_own_headroom` as part of `apply_restored`, and home runs `fold_absent_owners`. The `Restored` ship is therefore the driver: only an owner may give its headroom back. | `fold_absent_owners` runs at runtime start or `open_writer`, unchanged. |
| **Reservation book (R40)** | **Folded to C** (the one placement-map register a restore rewinds, as data is). Each `Reserved`, `Redeemed` and `Ended` event above C is undone. A turn reserved above C lapses with the reason `restored`. A redemption consumed above C becomes redeemable again. A turn reserved at or below C whose settlement is undone is live again, under its original lapse instant. A dedup of an attempt that settled above C answers a restore-kind refusal naming the marker, never its receipt. Sequences resume above the highest ever issued, so no ticket is reused. | Lapsed. A D ticket at D′ is refused `rtdb/reservation-succeeded`, naming D′ and C. Turns are bound to (database, incarnation). |
| **Cursor holds (R62)** | Kept. A cursor in (C, vr) meets the marker (`feed-restored`). Every owner's floor stays clamped, s′ included. | **Carried** into D′ as ancestor holds that clamp D′'s floor. A cursor at p ≤ C continues. A cursor in (C, F′) is refused `feed-restored` with the `SucceedsLoss` marker. |
| **Held answers (R42, R66)** | All retired: `retire_held_answers(home, at)` at every owner and on the manifests, s's database included. | Not inherited, so redemption fails. They lapse with D's disposal. |
| **Anchors and markers (R56)** | Kept as placement state. s′ rebuilds s's anchor cells by RE4. | Dropped. The registration scan at the first split re-registers. |
| **Erase ledger, mask, owed entries** | Never rewound (RE1–RE3). | Read as family through `succeeds_loss` and the ancestors. Entries above C are resolved by `apply_resolution` before D′ serves. |
| **Restore chain** | One chain at home. Every owner records it (`MAX_RESTORES`), and s′ folds home's restores above its root. | A new chain. D′'s birth is a `RestoreCutProof::DeclaredLoss`. |
| **Row deadlines** | Each owner reconciles its own places. | Re-derived from D′'s catalog. |
| **Placement** | Unchanged, except s → s′ at epoch e+1. | Born at N = 1, listing roots filtered by P* (§5). |

**Erasure: never rewound, never resurrected.**
- **RE1.** An erase whose ledger entry is written stays in force at every cut of every descendant or successor. This holds whatever happens to its `Xact`, the cap or a loss.
- **RE2.** Every owner opened over an inherited root folds the ledger above that root before it serves: s′, D′, and a restored owner.
  - This is [PRE] 2: a write of a closed unit is refused `unit-erased`.
  - Tests are owed at N = 2 for restore (4c9f471c56), owner loss and home loss.
- **RE3.** K11 still finds undone, capped versions in survivors' files, and removes them within `LEGAL_ERASURE_BOUND`. The lost database is settled in the R53 window by `DisposalEnd::DeclaredLoss`. Its keepers' disks fall under [PRE] 3.
- **RE4.** s′ re-registers its anchor cells from markers held by any owner (the R56 registration scan, restricted to s's cells).
- **RE5: no pre-purge inheritance.**
  - **Re-apply K11 first.** Before s′ or D′ serves anything, it runs K11 over every inherited file against every closed unit whose ledger position lies above the inherited root's masking position (the newest masking position at or below that root). It does this by Bloom filter, then the exact set, then rewrite. Its purge receipt stays pending until that pass completes.
  - **Pin rewrites with a checkpoint.** An owner's K11 rewrite also advances its durable checkpoint within the bound, so that a pre-purge file is never held beyond the bound by a durable point alone.

## 4. Applying the cut

- **A1: No speculation past `Restored`.**
  - Every restore enters *Restoring*: from `begin_global_after_slot` until `commit`, client commits are refused.
  - The commit bumps home's speculative generation and discards any decision made above vr (as K10 does).
  - A home failover over a possibly-landed `Restored` keeps gating (A21) and re-derives *Restoring*.
- **A2: Flush before commit.** Between begin and commit, home sends S3 `FlushThrough{vr−1}` to every owner holding live rows, local or remote. It then waits for each owner's `PublishShardRoot` with frontier ≥ vr−1.
  - The kept fork's root of roots (`keep_undone`) exists before the record is written, so a kept fork never lacks its name.
  - On the shard, `apply_restored` only checks for an empty live index, refusing `RESTORE_UNFLUSHED` otherwise. It never triggers the flush.

## 5. Placement at the new incarnation

- **In place: the same shards.** Placement is never rewound. A receiver serves history at C from its giver's files, which it holds by reference.
- **A new database: born at N = 1, then re-split by policy.** No split copies data. The child can't inherit owner logs without breaking Logkeeper's single-parent fork proof.
- **P1: filter by P\*.** `child_catalog(parent, roots, P*)` filters each listed root to the ranges its shard holds in P*.
  - For a fork, P* is the current placement, and each range is read from its current owner. That owner's catalog reaches C for the range: a split receiver holds its giver's history by reference, and a merge re-admits the giver's files into home.
  - For D′, P* is the placement of home's durable root, which is the placement at C.
  - Every shard in P* lists a root at frontier ≥ C.
- **P2: disposal waits for home's checkpoint.** A merged giver's database is disposed only once home's durable checkpoint covers the merge `Place`. A home-loss cut below a merge therefore always finds the giver. This is the invariant that makes the home-loss path well defined.

## 6. Version floors: no version is reused ([PRE] 1)

- **RV1, in place.** vr comes from home's sequencer. Versions in (C, vr) stay named, are marked undone, and are refused by `check_not_undone` on every owner. Versions after vr are fresh.
- **RV2, D′.** F′ = max(`version_ceiling` read from D's ended head, the highest version in any surviving shard stream) + 1, placed through the aligned offset d.
  - `version_ceiling` lives in the Logkeeper head annex. That register is independent of keepers and refuses `set_annex` on `End`, so a zombie home can't raise it.
  - Home raises it by CAS in strides of 2^32, before any lease would pass it.
- **RV3.** A home resumed under V9′ reads `version_ceiling` and grants nothing above it until the ceiling covers its new lease.

## 7. Cost

| Operation | Cost |
|---|---|
| Restore | One gating global. Client commits are refused for one flush round of the owners holding live rows (each owner flushes at most U), plus the A20 wait (≤ X8). Held answers are retired at each owner. No copy. |
| Fork | Each lagging owner flushes, then one root-of-roots publish, then the child lists N filtered roots. No copy. |
| Owner loss | The undone interval is (C, vr], with C ≥ f_s − (two full-Mark periods + one flush) of the line (F2). If `issued_s` ≤ f_s, nothing is undone. Commits are refused from `ShardLossDeclared` until `Restored`: one succession round plus the A20 wait. There is also RE4's marker scan over s's anchor cells, and RE5's pass over s's files. |
| Home loss | The undone interval is (f_H, head], bounded by F2 for home. N − 1 transient flushes, RE5 over D′'s inherited files, then re-splits, each without copying. |
| Steady state | One annex CAS per 2^32 versions. An `issued_s` raise rides the lease Mark. F2 adds an age-triggered flush for quiet owners. |

## 8. N = 1 unchanged, byte for byte

At N = 1 there is no home, so nothing writes any of the following:
- `ShardLossDeclared`, `ShardSuccession`, `issued_s`, *Restoring*, `FlushThrough` or the ceiling;
- an F2 trigger, since there are no Marks.

**Encoding rules:**
- `HeadAnnex` keeps writing the v4 tag whenever `version_ceiling` is absent, and writes v5 only when it is present. The v5 decoder is deployed before any writer of v5, for rolling upgrades.
- `Restored.cause`, `Mark.issued` and the cell.v1 receipt fields `cut`, `undone` and `cause` are optional and skipped when absent.

**Tests:**
- A test compares the bytes of an N = 1 restore, fork and declared loss before and after the change.
- RC6 is the identity under strict times.

[PRE] 1 at N = 1 stays its own item.

## 9. Mapping of review findings

| Finding | Severity | Disposition | Where |
|---|---|---|---|
| A: unguarded on main | HIGH | Done on main: 32727d2bfe, 1e16928f76 (`restore-unsupported-sharded`). Lifted path by path as R60 lands. | §0 |
| 1: X7 under a loss contradicts a durable Commit | HIGH | Every v > C that names a lost owner is decided "undone by cut" from `ShardSuccession` on. No `Void` is written over a `Commit`. `decided_below` counts these versions. s′ re-sends decisions only for v ≤ C. | §1 RC3, §2 L3 |
| 2: u_s can't be taken from home's state | HIGH | `issued_s` is a monotone, durable upper bound (F1). C = f_s unless `issued_s` ≤ f_s. Marks and sequencer memory are never used. | §1 F1 |
| 3: *Restoring* held in memory | HIGH | A durable gating `ShardLossDeclared` comes first. *Restoring* is derived on replay, V9′ counts s as failed over, and a home that finds `End{Lost}` with no record appends one. | §2 L1 |
| 4: a new database needs placement at C | MED-HIGH | `child_catalog(…, P*)` filters by range. Disposal of a merged giver waits for home's checkpoint to cover the merge (P2). | §5 P1, P2 |
| 5: a quiet shard leaves C unbounded | MED | The age-triggered flush (F2) bounds f_s lag and the RC5 floor pin, and is stated in §7. | §1 F2, §7 |
| 6: a redemption burned by an undone attempt | MED | The book is folded to C. A redemption above C becomes redeemable again. A settled dedup answers a restore-kind refusal. Sequences are never reissued. | §3 |
| 7: kept fork against the S2 flush | MED | `FlushThrough{vr−1}` runs before commit. S2 is a check only. | §4 A2 |
| 8: speculation past `Restored` | MED | *Restoring* applies to every restore, plus a generation bump at commit. | §4 A1 |
| 9: physical erasure undone at s′ or D′ | MED | RE5: re-apply K11 before serving, and advance the checkpoint after a rewrite. | §3 RE5 |
| 10: reusing a `ShardId` aliases completions | MED | Keys are (shard, database, epoch). Epoch e is rejected, and s's completions above f_s are invalidated. | §2 L2, L5 |
| 11: a cursor at p ≤ C at D′ | MED | R62 holds are carried as ancestor holds. D's shard databases are disposed only after those holds pass C or lapse. | §2 H5, §3 |
| 12: V11 ties at C | LOW | C is snapped down to the end of its tie group (RC6). | §1 RC6 |
| 13: several losses, or a loss during a restore | LOW | One procedure, with C as the min of every candidate and a superseding succession. | §2 L7 |
| 14: X9 and transient seats | LOW | The succession releases the X9 floor above C. A transient seat runs X6 before it flushes. | §2 L2, H2 |
| 15: N = 1 bytes | LOW | v4 is written when the ceiling is absent. New fields are optional and skipped. A byte-identity test is added. | §8 |
| C: a resumed home checks the ceiling | Required | RV3. | §6 |
| C: a driver for remote `fold_own_headroom` | Required | `apply_restored` runs it at every owner. The ship is the driver. | §3 |

## 10. Seams

| Seam | Where | Change |
|---|---|---|
| S1 | `Forks::{restore_to, fork_root, fork_point, cold_fork_point, fork_lost}` | Route to new `Plane` hooks, served by `ShardedCore::{restore_shards, shard_fork_roots}`. Each guard of 32727d2bfe is replaced as its path lands. |
| S2 | `apply_restored` (`writer/adoption.rs`) | Empty-index check, `fold_own_headroom`, deadline reconcile, `retire_held_answers`. |
| S3 | home mail | `FlushThrough{c}`, answered by `PublishShardRoot`. Additive in `rtdb.shard.v1`. |
| S4 | desk `DeclareLost` | Gains a shard target. |
| S4 | home | `ShardLossDeclared`, `ShardSuccession` (additive `ShardRecord` tags folded by `ShardPlacement`), *Restoring*, L3 in `decided_below`. |
| S4 | s′ | Opens through `fail_over_own`'s writer path. `adopt_received` accepts `AdoptedTail::Lost`. Keys become (shard, database, epoch) across the shard-api messages. |
| S5 | home loss | `loss_successor_root` on a sharded checkpoint: transient seats with X6, `roots_for_fork`, `child_catalog(…, P*)`, offset to F′, carried holds, and the retirement order. |
| S6 | `Mark` | `issued` field (F1). |
| S6 | Full-Mark flush trigger | Age-based flush (F2). |
| S6 | Floor raise | RC5 clamp. |
| S6 | `HeadAnnex` | v5 `version_ceiling` (RV2), and RV3 in `Home::resuming`. |
| S7 | Receipt | `RestoreReceipt` and the `Lost` outcome gain `cut`, `undone` and `cause`, all optional. |
| S8 | Erasure | RE2, RE4 and RE5. K11 checkpoint advance. Book fold to C in `Reservations`. |
