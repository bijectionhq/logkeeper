# R60 rev 3: fork, restore and declared loss at N > 1

Grounded in RTDB origin/main f695b32467, which includes the guard (32727d2bfe, 1e16928f76): fork, restore and loss at N > 1 refuse with `rtdb.shard/restore-unsupported-sharded`. This rev closes review-rev2.md, whose verdict was SOUND WITH FIXES. §9 maps every finding of both reviews. Guard holes G1 and G2 are being fixed on main by a separate lane. Nothing here is built.

## 0. Base: what exists

**The N > 1 mechanism, built but not wired.** `rtdb-shard/src/fork.rs` holds:
- `roots_for_fork`, `shards_to_flush` and `child_catalog`;
- `restore`, home's gating global `Restored` taken through `begin_global_after_slot`;
- `Home::decided_below` (A20);
- the R59 folds;
- `ShardWriter::apply_restored` and `restored_shard`;
- `Sharded::{fork_roots, restore}` and `ShardedCore::{shard_fork_roots, restore_shards}`.

None of these has a production caller. The guard refuses every lifecycle path that would reach them.

**The N = 1 steps the sharded path still lacks** (`writer/multi/restore.rs`):
- the floor and the cut proof;
- the kept fork;
- the census;
- the sealed opening (the restore chain);
- the deadline reconcile;
- `HeldAnswers::retire_before`;
- `register_roots` and publish.

**What a restore keeps.** `DbHead::restored` rewinds only lineage caps, definitions, text epochs, row addresses, staging and the source. Placement is kept, and with it:
- `UnitScopes`;
- the reservation book;
- Adoption;
- Marks;
- owed `ScopedGrant`s.

Retention, erasure and census are kept too. The erase ledger and the mark live outside every log.

**Incarnation.** A restore at vr starts a new incarnation. Today, at N = 1, `redeem_local_conflict` (`writer/multi/turns.rs:118–124`) refuses any conflict or turn whose incarnation differs.

**N = 1 declared loss.** These pieces exist already:
- Logkeeper `End{Lost{successor}}`;
- `fork_lost` from the durable checkpoint;
- `ForkOrigin::SucceedsLoss`, whose family mask reads the predecessor's ledger;
- the aligned offset d (A6).

R60 wires the existing mechanism, closes its gaps, and adds loss of an owner. The guard is lifted path by path as each lands.

## 1. The cut

An incarnation boundary is one version C on home's line. The new state is the database's state at C.

**Laws.**
- **RC1, prefix.** The new state equals the state at some C on the line.
- **RC2, atomic `Xact`.** Each `Xact(v)` is either wholly present or wholly absent.
  - For v ≤ C, every share is in surviving durable state. A participant's root at frontier ≥ v holds its copy (X5). A grant pair is one frame, so no frontier splits it.
  - For v > C, every share is undone at every owner.
- **RC3, decided.** Every `Xact(v ≤ C)` is decided from surviving durable state. Every `Xact(v > C)` that names a lost owner is decided **undone by cut** at the version of `ShardSuccession` (L2), and no other outcome is ever written for it.
- **RC4, complete.** Every owner is complete through C (V5′) from durable state alone.
- **RC5, floor.** C ≥ the authoritative history floor. The N > 1 floor raise is also clamped to the minimum, over owners, of their durable root frontier, which F2 bounds.
- **RC6, ties.** C := `batch_at(t(C+1) − 1µs)`, so the time cap never keeps a frame above C (V11). At N = 1, where times are strict, this is the identity.

**Choosing C.**

| Operation | C |
|---|---|
| Restore to T | `batch_at(T)` |
| Fork at c | c, then RC6 |
| Loss of owners L, home alive | C = min over s ∈ L of c_s, then RC6. c_s = head if `issued_s` ≤ f_s, otherwise f_s. f_s is the frontier of s's Logkeeper `DurablePoint`, read from its `End{Lost}` head. |
| Loss including home | C = min(f_H, f_s of each other lost owner), then RC6 |

**F1: `issued_s`.** A per-owner, monotone and durable **upper bound** on every version at which s owes or receives a record. That covers:
- a plain grant;
- an `Xact` pair;
- an owed copy;
- membership in a `ScopedGrant`'s P;
- receipt of a `Place` (its version and the receiver's `Adopted`).

It follows the same discipline as `lease_v`: it is raised in home's Mark and is durable before any such version is issued above it. It is raised to `lease_v` on s's first such version within a lease, and is never retracted. It is carried in every full Mark and in the root-of-roots vector. Neither the retracting `last_grant_s` nor sequencer memory is ever used to choose a cut.

**Giver trim.** A giver trims the tail it handed off only once the receiver's **durable checkpoint** covers the `Adopted`. Before that, a receiver lost with the tail unflushed can still re-adopt (L8).

**F2: age-bounded flush.** At each full Mark, home sends S3 `FlushThrough{w_prev}` mail to every owner whose listed root frontier is below the previous full Mark w_prev and whose `issued_s` is above that frontier. A quiet owner takes no grants, so the mail is what reaches it. This bounds each owner's lag, and with it RC5's pin, at about 2·`MARK_FULL_EVERY` Marks of the line. The bound is in versions. While home is idle no Mark is written, but then the line does not advance either. No decision reads a clock.

## 2. Declared loss of owners while home survives: the whole database, in place

**Decision.** The whole database is restored to C. Two alternatives are rejected:
- Restoring only the lost cells.
- The steer's partial rollback. It fails for two reasons:
  - A shard that a transaction only reads is never a participant (fe77a35bd2), and a client's read-then-write leaves no record at all. A partial cut can therefore keep an effect without its cause.
  - A lost coordinator's durable `Commit` may already have been copied at a survivor.

No partial cut can be proven correct; the whole-database cut can.

The procedure below is one durable procedure. Every step is a home record that a failed-over home replays.

**L1: Declare.**
1. The desk's `DeclareLost` takes a shard-database target with its `LossEvidence`.
2. Logkeeper seals s's head as `End{Lost{successor: s′}}`.
3. s′ is born by `fork_lost`, or by `put_unflushed_loss_successor`.
4. Home appends `ShardLossDeclared{shard, lost_db, successor_db, c0}`, where c0 = min f_s over the declared owners. C ≤ c0.

The record gates grants, but it **does not wait on A20**: it is one of the records that decide what A20 waits for (`PendingGlobal::commit` skips `decided_below` for this record kind). From this record on:
- *Restoring* is derived on every replay. While it holds, every new client commit is refused Busy `rtdb.shard/restoring`, and home speculates nothing.
- V9′ counts s as failed over, and s's epoch e is fenced.
- Every coordinator refuses to commit an `Xact` that names a declared owner, and appends `Refuse`.

**Acknowledgement hold.** Every acknowledgement of a version above c0 is held, on every owner. That includes a survivor's commit granted before *Restoring*, and a `Commit` appended by a survivor coordinator. Once L2 fixes C, each held acknowledgement is answered:
- Definite-committed if v ≤ C;
- otherwise a definite not-applied refusal `rtdb.shard/restoring` naming the cut.

No acknowledged version is undone after the declaration.

A home that finds a shard head already `End{Lost}` with no record appends the record before it grants. This covers a home failover that lands between the seal and the record.

**L2: Succession.** Home appends `ShardSuccession{shard: s, db: s′, epoch: e+1, cut: C}`. It gates grants and does not wait on A20. **At its own version** it:
- decides every `Xact(v > C)` that names s as undone by cut; from the moment this version is assigned, `undecided_below` excludes them, before any other global's `decided_below` is evaluated;
- discharges every grant to s below it (V5′ "fenced past");
- releases the X9 floor for every v > C that names s;
- invalidates s's items above f_s (L5).

It does not take the `Place`/fence path, so `begin_record`'s `HOME_SLOT_HELD` check does not apply.

**L3: Undone by cut.**
- s′ issues no X6/X7 decision for any v > C.
- No participant writes a `Void` over a `Commit`. A participant's durable copy simply lies in the undone interval.
- s′ re-sends decisions only for v ≤ C. Those are all in its root: C ≤ f_s, or C = head when `issued_s` ≤ f_s, in which case F1 means nothing names s above f_s.

**L4: s′ opens.** s′ catches up home's globals above its root, applies RE2, RE4 and RE5 (§3), and serves nothing before `Restored`.

**L5: Identity and authority.**
- **Identity** stays (shard, v) or (shard, item): K6 report dues, `XactFloor`, R62 delivery, staged parts, read leases, `SeatHint`s, and pulled `StagingWork` and `ScopeWork`.
- **Authority** is (database, epoch). Home accepts an answer only from the current pair, rejects epoch e outright, and so never credits a zombie seat of s.
- s′ inherits and re-delivers every item at or below f_s under its own authority. K8 then never stalls: home's owed map waits on (s, v), not on db_s.
- The succession invalidates only items above f_s. Those are redone at s′ or refused.

**L6: Restore.** Once A20 holds, home appends `Restored{cap: t(C), position: C, cause: OwnersLost{…}}` and applies it as in §4. By then every `Xact` below it is decided: by its coordinator, by s′ for v ≤ C, or by L2 for v > C. Home's next Mark is full, and *Restoring* ends.

**L7: One procedure.** A further declaration, or a restore-to-time, that arrives before `Restored` commits joins the procedure:
- c0 and C become the minimum, recorded by a superseding `ShardLossDeclared` or `ShardSuccession`.
- Lowering C only undoes more. Decisions re-sent in the dropped range fall in the undone interval.
- The receipt names every cause.

An owner that is lost but **not yet declared** stalls A20 until it is declared; X8 does not bound that wait, because its fail-over needs the lost log. Home raises the alert `rtdb.shard/owner-unreachable` after X8 expires.

**L8: A `Place` that involves s.**
- If s is the receiver, s′ re-adopts from the giver's retained tail, which the giver-trim rule keeps.
- If s is the giver, the receiver adopts with `AdoptedTail::Lost`: its base is s's durable root and there is no tail. Everything above that base is undone.

**Home lost: a successor D′ born at N = 1.**
- **H1.** The desk runs `DeclareLost` of D.
- **H2.** Each surviving shard database gets a transient seat. The seat fences the orphaned writer, runs X6 (so its owed copies at v ≤ C are in its root, X5), and then flushes to C. Survivors' acknowledgements above C made before H2 can't be held, because no home exists to fix C. They are undone, and the receipt states the interval. This is inherent to losing the record of the version line.
- **H3.** D′'s root is `child_catalog(home's durable root, roots, P*)` (§5), born by `fork_lost`.
- **H4.** D′'s first version is F′ (RV2).
- **H5.** **Every** database that one of D's `Prepare` records created (`database_of(home, shard, version)`, not only those in P*) ends as a retired owner of D. Each is disposed only after both of these:
  - `ForkMaterialized`;
  - every carried R62 hold has passed C or lapsed.

  The R53 window settles each by `DisposalEnd`.

## 3. What each new incarnation inherits or folds

| State | In place (restore, owner loss) | New database (fork child, D′) |
|---|---|---|
| **Escrow (R59)** | Rows restore to C. Each owner, local or remote, runs `fold_own_headroom` in `apply_restored`; the `Restored` ship drives it. Home runs `fold_absent_owners`. | `fold_absent_owners` at runtime start or `open_writer`, unchanged. |
| **Reservation book (R40)** | **No fold.** The incarnation rule holds as at N = 1. `Restored` lapses every live turn in home's same batch, as `Lapsed{reason: Restored}`. A ticket, turn or conflict issued before vr is refused with a restore-kind reason, `rtdb/reservation-restored`, naming the marker, never a bare `InvalidTicket`. A new conflict redeems fresh. Sequences resume above the highest ever issued. | Lapsed. A ticket from D is refused `rtdb/reservation-succeeded`, naming D′ and C. |
| **Receipt dedup** | Every dedup that can answer a stored receipt checks `check_not_undone` on the receipt's position first. That covers turn `RedemptionState::Replay`, wr-order's `publish_publication_ordered` settlement, and adapter receipts within `adapter_receipt_retention`. An undone position is answered with the restore-kind refusal naming the marker, never the stale receipt. | Same rule against D′'s birth cut. |
| **Cursor holds (R62)** | Kept. A cursor in (C, vr) meets the marker (`feed-restored`). Every owner's floor stays clamped, s′ included. | Carried as ancestor holds that clamp D′'s floor. A cursor at p ≤ C continues. A cursor in (C, F′) is refused `feed-restored` with the `SucceedsLoss` marker. |
| **Held answers (R42, R66)** | All retired: `retire_held_answers(home, at)` at every owner and on the manifests, s's database included. | Not inherited, so redemption fails. They lapse with D's disposal. |
| **Anchors, markers (R56)** | Kept as placement state. s′ rebuilds s's anchor cells by RE4. | Dropped. The registration scan at the first split re-registers. |
| **Erase ledger, mask, owed entries** | Never rewound (RE1–RE3). | Read as family through `succeeds_loss` and the ancestors. Entries above C are resolved by `apply_resolution` before D′ serves. |
| **Restore chain** | One chain at home. Every owner records it (`MAX_RESTORES`). s′ folds home's restores above its root. | A new chain. D′'s birth is a `RestoreCutProof::DeclaredLoss`. |
| **Row deadlines** | Each owner reconciles its own places. | Re-derived from D′'s catalog. |
| **Placement** | Unchanged, except s → s′ at epoch e+1. | Born at N = 1, listing roots filtered by P* (§5). |

**Erasure: never rewound, never resurrected.**
- **RE1.** An erase whose ledger entry is written stays in force at every cut of every descendant or successor, whatever happens to its `Xact`, the cap or a loss.
- **RE2.** Every owner opened over an inherited root folds the ledger above that root before it serves. This is [PRE] 2: a write of a closed unit is refused `unit-erased`. Tests are owed at N = 2 for a restore (4c9f471c56), an owner loss and a home loss.
- **RE3.** K11 still removes undone, capped versions in survivors' files within `LEGAL_ERASURE_BOUND`. The lost database is settled in the R53 window through `DisposalEnd::DeclaredLoss`. Its keepers' disks are [PRE] 3.
- **RE4.** s′ re-registers its anchor cells from markers held at any owner, using the R56 registration scan restricted to s's cells.
- **RE5: no pre-purge inheritance.**
  - **(a) Checkpoint before receipt.** A purge receipt lands only once a **durable checkpoint** of every database holding the unit covers the K11 rewrite. The root records each closed unit's purge frontier: the position of its K11 completion. R53's `settle` counts a completed claim only once that holds.
  - **(b) Re-run at birth, as defence in depth.** Before s′ or D′ serves anything, it re-runs K11 over its inherited files for every closed unit whose **purge frontier** in the inherited root is below that unit's completed purge (or absent). It filters by Bloom filter, then by the exact set, then rewrites. It is not filtered by ledger position.

## 4. Applying the cut

- **A1: no speculation past `Restored`.** Every restore enters *Restoring* from `begin_global_after_slot` until commit, and holds acknowledgements above C as L1 does. The commit bumps home's speculative generation and discards every decision taken above vr (as K10 does). A home that fails over over a `Restored` that may have landed keeps gating (A21) and re-derives *Restoring*.
- **A2: flush before commit.** Between begin and commit, home sends S3 `FlushThrough{vr−1}` to every owner, local or remote, that holds live rows, and waits for each owner's `PublishShardRoot` at frontier ≥ vr−1. So the kept fork's root of roots exists before the record does. `apply_restored` only checks that the live index is empty, refusing `RESTORE_UNFLUSHED` otherwise.

## 5. Placement at the new incarnation

- **In place: the same shards.** Placement is never rewound. A receiver serves history at C from its giver's files, which it holds by reference.
- **New database: born at N = 1, then re-split by policy.** Each split takes no copy. The child can't inherit owner logs: Logkeeper's fork proof allows a single parent only.
- **P1.** `child_catalog(parent, roots, P*)` filters each listed root to the ranges its shard holds in P*.
  - For a fork, P* is the current placement, read from current owners. Their catalogs reach C by inheritance by reference and by merge re-admission.
  - For D′, P* := `owner_at(·, C)` from the placement trail (I10) in home's durable root. This equals that root's placement when C = f_H. It differs whenever another lost owner lowers C below f_H.
  - Every shard in P* lists a root at frontier ≥ C.
- **P2.** A merged giver's database is disposed only once home's durable checkpoint covers the merge `Place`. This applies to the giver of every merge above C, so a cut below a merge always finds the giver.

## 6. Version floors: no version is reused ([PRE] 1)

- **RV1, in place.** vr comes from home's sequencer. Versions in (C, vr) stay named, are marked undone, and are refused by `check_not_undone` on every owner, including receipt dedup (§3).
- **RV2, D′.** F′ = max(`version_ceiling` read from D's ended head, the highest version in any surviving shard stream) + 1, placed through the aligned offset d. `version_ceiling` lives in the Logkeeper head annex. That annex is independent of the keepers and refuses `set_annex` on `End`. Home raises it by CAS, in strides of 2^32, before any lease passes it.
- **RV3.** A home resumed under V9′ reads `version_ceiling` and grants nothing above it until the ceiling covers its new lease.

## 7. Cost

| Operation | Cost |
|---|---|
| Restore | One gating global. Client commits are refused, and acknowledgements above C held, for one flush round of the owners holding rows (at most U each) plus the A20 wait (≤ X8). Held answers are retired per owner. No copy. |
| Fork | Lagging owners flush, then one root-of-roots publish. The child lists N filtered roots. No copy. |
| Owner loss | The undone interval is (C, vr], with f_s lagging the line by at most about 2·`MARK_FULL_EVERY` Marks (F2). Nothing is undone if `issued_s` ≤ f_s. Commits are refused, and acknowledgements above c0 held, from L1 until `Restored`: two home records plus the A20 wait, which stays bounded by X8 once every lost owner is declared. RE4 scans the markers of s's anchor cells; RE5(b) passes over s's files. |
| Home loss | The undone interval is (f_H, head], bounded by F2 for home, and includes survivors' acknowledgements made before H2. N − 1 transient flushes, RE5(b), then re-splits, none copying. |
| Steady state | One annex CAS per 2^32 versions. An `issued_s` raise rides the lease Mark. F2 sends mail only to lagging owners. A purge receipt waits for one checkpoint (RE5a). |

## 8. N = 1 unchanged, byte for byte

At N = 1 there is no home, so none of the following is written: `ShardLossDeclared`, `ShardSuccession`, `issued_s`, *Restoring*, the acknowledgement hold, `FlushThrough`, the ceiling, or `Lapsed{Restored}`. The reservation rule is today's incarnation rule.

Encoding rules for the new fields:
- `HeadAnnex` writes v4 whenever `version_ceiling` is absent. The v5 decoder ships before any writer of v5.
- `Restored.cause`, `Mark.issued` and the cell.v1 receipt fields `cut`, `undone` and `cause` are optional and skipped when absent.

A byte-identity test covers an N = 1 restore, fork and loss. RC6 is the identity.

Two rules here would change N = 1 behaviour (though not N = 1 bytes), so they are **not** adopted for N = 1 here; each is filed as its own item:
- **Receipt dedup `check_not_undone`.** At N = 1 an adapter or turn dedup can still return a receipt from an undone interval.
- **RE5(a) checkpoint-before-receipt.** It applies wherever a sharded owner holds the unit.

[PRE] 1 at N = 1 also stays its own item.

## 9. Mapping of findings

**review.md (rev 1)**

| # | Disposition | Where |
|---|---|---|
| A | The guard landed on main: 32727d2bfe, 1e16928f76. G1 and G2 are being fixed by a separate lane. | §0 |
| 1 | Undone by cut, decided at the succession's own version. No `Void` over a `Commit`. | RC3, L2, L3 |
| 2 | `issued_s`, a durable upper bound, is the cut source. | F1 |
| 3 | `ShardLossDeclared` is durable and comes first; *Restoring* is derived from it on replay. | L1 |
| 4 | `child_catalog` filters by P*. | P1, P2 |
| 5 | Age-bounded flush. | F2 |
| 6 | Superseded by rev-2 R4: no fold. Restore-kind refusals and dedup checks. | §3 |
| 7 | `FlushThrough{vr−1}` is sent before commit. | A2 |
| 8 | *Restoring* holds for every restore, and the speculative generation is bumped. | A1 |
| 9 | Checkpoint before receipt, plus a re-run filtered by purge frontier. | RE5 |
| 10 | Identity is (shard, v); authority is (database, epoch). | L5 |
| 11 | Carried holds, and disposal waits on them. | H5, §3 |
| 12 | Snap down over V11 ties. | RC6 |
| 13 | One procedure. | L7 |
| 14 | X9 released; transient seats run X6. | L2, H2 |
| 15 | v4 annex when the field is absent; optional fields; byte-identity test. | §8 |
| C | RV3; the remote `fold_own_headroom` driver. | §6, §3 |

**review-rev2.md**

| # | Severity | Disposition | Where |
|---|---|---|---|
| R1 | HIGH | L1 and L2 gate grants but skip A20; they decide what A20 waits for. L1 fixes c0. L2 decides undone by cut at its own version, and `undecided_below` excludes those versions from assignment. L2 does not take the fence/`Place` path. | L1, L2, L6 |
| R2 | MED | Every acknowledgement above c0 is held from L1 and answered once C is fixed. Coordinators append `Refuse` for an `Xact` that names a declared owner. Restores hold acknowledgements the same way. The home-loss residue is stated. | L1, A1, H2 |
| R3 | MED | Identity is (shard, v)/(shard, item); authority is (database, epoch). s′ re-delivers inherited items. Only items above f_s are invalidated. | L5 |
| R4 | MED | The fold is dropped. The incarnation rule holds at N > 1, with live turns lapsed as `Restored` and `rtdb/reservation-restored`. Every receipt dedup checks `check_not_undone` (turn Replay, wr-order settlement, adapter receipts). | §3 |
| R5 | HIGH | Filter by each unit's purge frontier. A durable checkpoint must cover the rewrite before the receipt. | RE5 |
| R6 | MED | `issued_s` covers `Place` receipt, `Adopted`, `ScopedGrant` membership and owed copies. A giver trims only after the receiver's checkpoint covers `Adopted`. | F1 |
| R7 | MED | `FlushThrough{w_prev}` mail goes to lagging owners. The bound is stated in versions. | F2, §7 |
| R8 | MED | P* := `owner_at(·, C)` from home's root's trail. It equals home's root placement unless another loss lowers C. P2 applies to every merge above C. | P1, P2 |
| R9 | LOW | The wait is bounded only by the declaration. Alert `rtdb.shard/owner-unreachable`. | L7 |
| G1, G2 | MED | Fixed on main by a separate lane. H5 retires every database a `Prepare` created. | §0, H5 |

## 10. Seams

| Seam | Where | Change |
|---|---|---|
| S1 | `Forks::{restore_to, fork_root, fork_point, cold_fork_point, fork_lost, retained_root}` | Route to new `Plane` hooks served by `ShardedCore::{restore_shards, shard_fork_roots}`. Each guard is replaced as its path lands. |
| S2 | `apply_restored` | Empty-index check, `fold_own_headroom`, deadline reconcile, `retire_held_answers`. |
| S3 | Home mail | `FlushThrough{c}`, answered by `PublishShardRoot`. Additive in `rtdb.shard.v1`. |
| S4 | Desk `DeclareLost` | Shard target. |
| S4 | Home | `ShardLossDeclared` and `ShardSuccession` as additive `ShardRecord` tags, folded by `ShardPlacement`. Both are exempt from `decided_below` in `PendingGlobal::commit`. `undecided_below` excludes undone-by-cut versions. *Restoring* and the acknowledgement hold. Coordinators append `Refuse` for an `Xact` that names a declared owner. |
| S4 | s′ | Opens through `fail_over_own`'s writer path. `adopt_received` accepts `AdoptedTail::Lost`. Shard-api answers carry an (database, epoch) authority, with identity unchanged. |
| S5 | Home loss | `loss_successor_root` on a sharded checkpoint: transient seats with X6, `roots_for_fork`, `child_catalog(…, P*)` with P* from `owner_at`, the offset to F′, carried holds, and retirement of every `Prepare`-created database. |
| S6 | `Mark` | The `issued` field (F1), with the coverage of F1. |
| S6 | Giver trim | Waits for the receiver's checkpoint. |
| S6 | F2 | Mail. |
| S6 | Floor raise | RC5 clamp. |
| S6 | `HeadAnnex` | v5 `version_ceiling`, and RV3 in `Home::resuming`. |
| S7 | Receipts | `RestoreReceipt` and the `Lost` outcome gain `cut`, `undone` and `cause`, all optional. |
| S8 | Erasure and dedup | RE2, RE4, RE5. Per-unit purge frontier in roots, and R53 `settle` checkpoint coverage. `Lapsed{Restored}` in `Reservations`. `check_not_undone` in turn Replay, wr-order settlement and adapter receipt dedup. |
