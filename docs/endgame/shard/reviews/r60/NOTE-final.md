# R60: fork, restore and declared loss at N > 1 (final)

This amends SHARD-v2. It is grounded in RTDB origin/main, which carries the guard commits 32727d2bfe and 1e16928f76 plus the lane's fixes for G1 and G2. The note took three adversarial review rounds (`review.md`, `review-rev2.md`, `review-rev3.md`), and every finding is mapped in §10. Nothing here is built.

## Owner summary

R60 makes fork, restore and declared loss work for a database spread over several shards. Until it lands, those operations are refused: `rtdb.shard/restore-unsupported-sharded`.

**What changes.**
- Most of the machinery already exists in `rtdb-shard/src/fork.rs` but was never wired. R60 wires it and adds the missing piece: losing one shard while the others survive.
- **Restore and losing a shard (home survives).** The whole database rolls back, in place, to one consistent version C on the single version line. It keeps its name, id and shard layout. The lost shard is replaced by a successor built from its last durable state.
- **Fork, and losing home.** These produce a new database born at one shard, which the placement policy then splits again without copying data.
- **Why the whole database.** Restoring only the lost shard's cells is rejected, because it can keep an effect whose cause was lost.

**The guarantee.**
- The new state is exactly the database's state at C, and no cross-shard transaction is ever half applied.
- Erased data never comes back. The erase ledger outlives every log, and inherited files are re-purged before anything is served.
- No version number is ever reused.
- Once a shard loss is declared and every surviving shard has acknowledged it, no write that was acknowledged afterwards is undone. If home itself is lost, survivors' acknowledgements from before the declaration fall into the lost interval. This is the same contract as a declared loss today.

**The cost.**
- No data is copied.
- A restore or loss costs a short write pause: client commits are refused and pending acknowledgements are held. The pause lasts one flush round of the shards that hold unflushed rows, plus the wait for open cross-shard transactions.
- How much a loss undoes is bounded by how far the lost shard's last durable root lagged. A new age-triggered flush keeps that lag to about two full Marks of the version line. If the shard had nothing unflushed, nothing is undone.
- A lost shard that nobody has declared yet blocks only the work that involves it.
- Steady-state overhead is one register update per 2^32 versions.

**What a user sees.** A restore receipt that states:
- the cut C and its time;
- the undone interval of the version line, and which owners had writes in it;
- the cause: a restore, a named lost shard with its durable frontier and successor, or a lost home with its successor and first version.

Change feeds report one restore marker. Old reservation tickets are refused with a restore reason.

**Open items.**
- Erasure [PRE] 1 at N = 1 (bare cursor positions across a successor).
- Erasure [PRE] 3 (destroyed disks of lost keepers).
- One tracked check: every unit byte, derived files included, is sealed under the unit key.
- The N = 2 tests and the TLA+ obligations listed in §9.

## 0. Base: what exists

**The N > 1 mechanism, built but not wired.** `rtdb-shard/src/fork.rs` contains:
- `roots_for_fork`, `shards_to_flush` and `child_catalog`. A fork child is born at N = 1 and lists each owner's root under its cap.
- `restore`: home's gating global `Restored`, through `begin_global_after_slot` and `Home::decided_below` (A20). It includes the R59 folds.
- `ShardWriter::apply_restored`, through `restored_shard`.
- `Sharded::{fork_roots, restore}` and `ShardedCore::{shard_fork_roots, restore_shards}`.

None of these has a production caller. The guard refuses every lifecycle path that would reach them.

**What the N = 1 restore does that the sharded path lacks** (`writer/multi/restore.rs`):
- the floor and the cut proof;
- the kept fork;
- the census;
- the sealed opening (the restore chain);
- the deadline reconcile;
- `HeldAnswers::retire_before`;
- `register_roots` and publish.

**What a restore keeps.**
- `DbHead::restored` rewinds only lineage caps, definitions, text epochs, row addresses, staging and the source.
- Placement is kept, and with it `UnitScopes`, the reservation book, Adoption, Marks and owed `ScopedGrant`s. Retention, erasure and census are kept too.
- Adapter receipts are rows of `rtdb$receipts`, so a restore rewinds them with the data.
- The erase ledger and the masking mark live outside every log.
- A restore at vr starts a new incarnation. Both `redeem_local_conflict` (`writer/multi/turns.rs:118–124`) and home's book (`home/reservations.rs:188–214`) refuse anything from another incarnation.

**N = 1 declared loss.** The pieces are:
- Logkeeper `End{Lost{successor}}`;
- `fork_lost` from the durable checkpoint;
- `ForkOrigin::SucceedsLoss`, whose family mask reads the predecessor's ledger;
- the aligned offset d (A6).

An N = 1 purge settles only after the unit's keyrings are punctured in both regions (`database/src/adapter.rs:206–252`).

## 1. The cut

An incarnation boundary is one version C on home's line. The new state is the database's state at C.

**Laws.**
- **RC1, prefix.** The new state equals the state at some C.
- **RC2, atomic `Xact`.** Each `Xact(v)` is applied whole or not at all.
  - For v ≤ C, every share is in surviving durable state: a participant's root at frontier ≥ v holds its copy (X5), and a grant pair is one frame.
  - For v > C, every share is undone at every owner.
- **RC3, decided.**
  - Every `Xact(v ≤ C)` is decided from surviving durable state. An undecided `Xact(v ≤ f_s)` that names s cannot exist: s's copy is durable (X5), so the record was too.
  - Every `Xact(v > C)` that names a lost owner is decided **undone by cut** at the version of `ShardSuccession`. No other outcome is ever written for it.
- **RC4, complete.** Every owner is complete through C (V5′) from durable state alone.
- **RC5, floor.** C ≥ the authoritative history floor. The N > 1 floor raise is clamped to the minimum, over owners, of their durable root frontier.
- **RC6, ties.** C := `batch_at(t(C+1) − 1µs)`, so the time cap never keeps a frame above C (V11). Under strict times this is the identity.

**Choosing C.**

| Operation | C |
|---|---|
| Restore to T | `batch_at(T)` |
| Fork at c | c, then RC6 |
| Loss of owners L, home alive | C = min over s ∈ L of c_s, then RC6. c_s = head if `issued_s` ≤ f_s, else f_s. f_s is the frontier of s's Logkeeper `DurablePoint`, read from its `End{Lost}` head. |
| Loss including home | C = min(f_H, f_s of each other lost owner), then RC6. |

**F1: `issued_s`.** A per-owner, monotone, durable **upper bound** on every version at which s owes or receives a record. It covers:
- plain grants;
- `Xact` pairs, including escrow system `Xact`s;
- owed copies;
- `ScopedGrant` membership (R56 attaches and K12 resolutions);
- `Place` receipt and `Adopted`.

It is raised in home's Mark with `lease_v`'s discipline: durable before any such version above it, raised to `lease_v` on s's first such version within a lease, and never retracted. It is carried in every full Mark and in the root-of-roots vector. The retracting `last_grant_s` and sequencer memory are never used to choose a cut. Gating globals need no coverage, because a successor catches them up from home's log.

**Giver trim.** A giver trims the tail it handed over only once the receiver's durable checkpoint covers `Adopted`.

**F2: age-bounded flush.** At each full Mark, home sends S3 `FlushThrough{w_prev}` mail to every owner whose listed root frontier is below the previous full Mark w_prev and whose `issued_s` is above that frontier. This bounds every owner's lag, and RC5's pin, at about 2·`MARK_FULL_EVERY` Marks of the line. The bound is in versions. An idle home writes no Mark, but then the line does not advance either. No decision reads a clock.

## 2. Declared loss of owners while home survives: the whole database, in place

**Decision.** The whole database is restored to C. Two alternatives are rejected:
- **Restoring only the lost cells.** A shard that a transaction only reads is never a participant (fe77a35bd2), and a client's read-then-write leaves no record. A cells-only restore can therefore keep an effect whose cause is gone.
- **Partial rollback.** A lost coordinator's durable `Commit` may already be copied at a survivor. Only a whole-database cut can be proven correct.

The procedure is one durable procedure. Each step is a home record that a failed-over home replays.

**L1: Declare.**
1. The desk's `DeclareLost` takes a shard-database target with its `LossEvidence`.
2. Logkeeper seals s's head `End{Lost{successor: s′}}`.
3. s′ is born by `fork_lost` (or `put_unflushed_loss_successor`).
4. Home appends `ShardLossDeclared{shard, lost_db, successor_db, c0}`, where c0 = min over the declared owners of c_s, so C ≤ c0.
   - The record gates grants and does **not** wait on A20, because it decides what A20 waits for.
   - From this record on:
     - *Restoring* is derived on every replay. New client commits are refused Busy `rtdb.shard/restoring`, and home speculates nothing.
     - V9′ counts s as failed over, and s's epoch e is fenced.
     - Coordinators append `Refuse` for any `Xact` that names a declared owner.
5. L1 **completes only once every surviving owner has acknowledged** the record with a keyed reply (as `RaiseFloor` does; `floor-unacked`).
   - An owner acknowledges only after it holds every acknowledgement of a version above c0. That includes batches granted before L1 and survivor-coordinated `Commit`s.
   - An owner that never acknowledges is unreachable, and M2 below applies to it.
   - Once C is fixed (L2), each held acknowledgement is answered: Definite-committed if v ≤ C, otherwise a definite not-applied `rtdb.shard/restoring` that names the cut.

**Guarantee.** From L1's completion on, no acknowledged version is undone.

If home finds a shard head already `End{Lost}` with no record, it appends the record before it grants.

**L2: Succession.** Home appends `ShardSuccession{shard: s, db: s′, epoch: e+1, cut: C}`. It gates grants and does not wait on A20. At its own version it:
- decides every `Xact(v > C)` that names s as undone by cut. From then on, `undecided_below` excludes those versions.
- discharges every grant to s below it (V5′ "fenced past");
- releases the X9 floor for every v > C that names s;
- invalidates s's items above f_s (L5).

It does not take the `Place`/fence path, so `HOME_SLOT_HELD` never applies.

**L3: Undone by cut.**
- s′ issues no X6/X7 decision for any v > C.
- No participant writes a `Void` over a `Commit`.
- s′ re-sends decisions only for v ≤ C, all of which are in its root.

**L4: s′ opens.** It catches up home's globals above its root. It applies RE2, RE4 and RE5 (§3). It serves nothing before `Restored`.

**L5: Identity and authority.**
- **Identity** is (shard, v) or (shard, item): K6 report dues, `XactFloor`, R62 delivery, staged parts, read leases, `SeatHint`s, and pulled `StagingWork` and `ScopeWork`.
- **Authority** is (database, epoch). Home accepts an answer only from the current authority and rejects epoch e outright, so a zombie seat is never credited.
- s′ re-delivers what it inherited at or below f_s, so K8 never stalls.
- Only items above f_s are invalidated; each is redone at s′ or refused.

**L6: Restore.** Once A20 holds, home appends `Restored{cap: t(C), position: C, cause: OwnersLost{…}}` and applies it as in §4. Home's next Mark is full, and *Restoring* ends.

**L7: One procedure.** A further declaration, or a restore-to-time, that arrives before `Restored` commits joins the procedure.
- c0 and C fall to the minimum, recorded by a superseding `ShardLossDeclared` / `ShardSuccession`.
- Lowering C only undoes more.
- The receipt names every cause.

**M2: an unreachable owner stalls only its own work.**
- Once X8 has expired for an owner, home alerts `rtdb.shard/owner-unreachable`.
- From then on, home begins no gating global whose A20 set contains an undecided `Xact` naming that owner, and refuses it Busy `rtdb.shard/owner-unreachable`.
- A gating global already armed and waiting on such an `Xact` is withdrawn: its version is released as a hole (`PendingGlobal::drop`), its gate is disarmed, and it is retried after the declaration.
- Healthy shards then stall only on `Xact`s that name the unreachable owner. A declaration (L1–L2) decides those.

**L8: A `Place` involving s.**
- If s is the receiver, s′ re-adopts from the giver's retained tail, which the giver-trim rule keeps.
- If s is the giver, the receiver adopts with `AdoptedTail::Lost`: its base is s's durable root and there is no tail.

### Home lost: successor D′ at N = 1

- **H1.** The desk declares D lost (`DeclareLost`).
- **H2.** Each surviving shard database gets a transient seat. The seat fences the orphaned writer, runs X6 and flushes to C. Survivors' acknowledgements above C made before H2 are undone, and the receipt states the interval. This is the N = 1 declared-loss contract:
  - no version is reused (RV2);
  - cursors in (C, F′) get `feed-restored`;
  - a client retry finds no receipt row and re-executes once.
- **H3.** D′'s root is `child_catalog(home's durable root, roots, P*)` (§5), born by `fork_lost`.
- **H4.** D′'s first version is F′ (RV2).
- **H5.** Every database that one of D's `Prepare` records created (`database_of(home, shard, version)`) ends as a retired owner of D. Each is disposed only after both `ForkMaterialized` and every carried R62 hold passing C or lapsing. The R53 window settles it by `DisposalEnd`.

## 3. What each new incarnation inherits or folds

| State | In place (restore, owner loss) | New database (fork child, D′) |
|---|---|---|
| **Escrow (R59)** | The rows restore to C. Each owner, local or remote, runs `fold_own_headroom` in `apply_restored`, so the `Restored` ship drives it. Home runs `fold_absent_owners`. | `fold_absent_owners` at runtime start or `open_writer`. |
| **Reservation book (R40)** | No fold: the incarnation rule holds. `Restored` lapses every live turn in home's same batch (`Lapsed{reason: Restored}`). Every pre-restore ticket, turn or conflict is refused `rtdb/reservation-restored`, naming the marker. A new conflict redeems fresh. Sequences resume above the highest ever issued. | Lapsed. A ticket of D is refused `rtdb/reservation-succeeded`, naming D′ and C. |
| **Receipts** | Adapter receipts are `rtdb$receipts` rows, so `Restored` caps them like data. Turn `Replay` sits behind the incarnation check. wr-order settlement keeps no receipt. No receipt from the undone interval is ever answered. | Rows above C are not inherited. |
| **Cursor holds (R62)** | Kept. A cursor in (C, vr) meets the marker (`feed-restored`). Every owner's floor stays clamped. | Carried as ancestor holds that clamp D′'s floor. A cursor at p ≤ C continues. A cursor in (C, F′) is refused `feed-restored`. |
| **Held answers (R42, R66)** | All retired at every owner and in the manifests (`retire_held_answers(home, at)`). | Not inherited. They lapse with D's disposal. |
| **Anchors, markers (R56)** | Kept as placement state. s′ rebuilds s's anchor cells (RE4). | Dropped. The registration scan at the first split re-registers. |
| **Erase ledger, mask, owed entries** | Never rewound (RE1–RE3). | Read as family through `succeeds_loss` and ancestors. Entries above C are resolved by `apply_resolution` before D′ serves. |
| **Restore chain** | One chain at home. Every owner records it (`MAX_RESTORES`). | A new chain. D′'s birth is a `RestoreCutProof::DeclaredLoss`. |
| **Row deadlines** | Each owner reconciles its own places. | Re-derived from D′'s catalog. |
| **Placement** | Unchanged, except s → s′ at epoch e+1. | Born at N = 1, listing roots filtered by P*. |

**Erasure: never rewound, never resurrected.**
- **RE1.** An erase whose ledger entry is written stays in force at every cut of every descendant or successor, whatever happens to its `Xact`, the cap or a loss.
- **RE2.** Every owner opened over an inherited root folds the ledger above that root before it serves ([PRE] 2: a write of a closed unit is refused `unit-erased`).
- **RE3.** K11 still removes undone, capped versions in survivors' files within `LEGAL_ERASURE_BOUND`. The lost database settles in the R53 window by `DisposalEnd::DeclaredLoss`.
- **RE4.** s′ re-registers its anchor cells from the markers every owner holds (the R56 registration scan, restricted to s's cells).
- **RE5: no pre-purge inheritance (N > 1).**
  - **(a) Checkpoint before receipt.** A purge receipt lands only once a durable checkpoint of every database that holds the unit covers its K11 rewrite. Each root records, per closed unit, a **purge frontier**: the position of its K11 completion. R53's `settle` counts a completed claim only after that.
  - **(b) Re-purge before serving.** Before s′ or D′ serves anything, it re-runs K11 (Bloom filter, then the exact set, then a rewrite) over its inherited files for every closed unit U where:
    - the inherited root's purge frontier for U is absent or lower than the position of the newest K11 completion for U, as recorded by the erase's progress records (`RewriteClaimed` / settlement).

    It never compares against U's ledger position.
  - Keyring puncture makes both rules defence in depth, provided every unit byte is sealed under the unit key (open item 3).

## 4. Applying the cut

- **A1: no speculation past `Restored`.**
  - Every restore enters *Restoring*, from `begin_global_after_slot` until commit.
  - It holds acknowledgements above C under L1's rule: keyed replies from every owner before the guarantee is claimed.
  - The commit bumps home's speculative generation and discards every decision taken above vr (as K10 does).
  - A home that fails over with a possibly landed `Restored` keeps gating (A21) and re-derives *Restoring*.
- **A2: flush before commit.**
  - Between begin and commit, home sends S3 `FlushThrough{vr−1}` to every owner, local or remote, that holds live rows. It then waits for each owner's `PublishShardRoot` at frontier ≥ vr−1, so the kept fork's root of roots exists before the record does.
  - `apply_restored` only checks that the live index is empty; otherwise it refuses `RESTORE_UNFLUSHED`.

## 5. Placement at the new incarnation

- **In place: the same shards.** Placement is never rewound. A receiver serves history at C from its giver's files, which it holds by reference.
- **New database: N = 1, then re-split by policy, with no copy.** A child can't inherit owner logs, because Logkeeper's fork proof allows a single parent.
- **P1.** `child_catalog(parent, roots, P*)` filters each listed root to the ranges its shard holds in P*.
  - For a fork, P* is the current placement, read from the current owners. Their catalogs reach C through inheritance by reference and merge re-admission.
  - For D′, P* := `owner_at(·, C)`, taken from the placement trail (I10) in home's durable root. That equals the root's own placement when C = f_H.
  - Every shard in P* lists a root at frontier ≥ C.
- **P2.** A merged giver's database is disposed only once home's durable checkpoint covers the merge `Place`. This applies to every merge above C.

## 6. Version floors: no version is reused

- **RV1, in place.**
  - vr comes from home's sequencer.
  - Versions in (C, vr) stay named, are marked undone, and are refused by `check_not_undone` on every owner.
- **RV2, D′.**
  - F′ = max(`version_ceiling` read from D's ended head, the highest version in any surviving shard stream) + 1. It is placed through the aligned offset d.
  - `version_ceiling` lives in the Logkeeper head annex. The annex is independent of the keepers and refuses `set_annex` on `End`.
  - Home raises the ceiling by CAS, in strides of 2^32, before any lease passes it.
- **RV3.** A home resumed under V9′ reads `version_ceiling`, and grants nothing above it until it covers the new lease.

## 7. Cost

| Operation | Cost |
|---|---|
| Restore | One gating global. Client commits are refused, and acknowledgements above C held, for one round of keyed replies plus one flush round of the owners holding rows (each at most U), plus the A20 wait (≤ X8). Held answers are retired per owner. No copy. |
| Fork | Lagging owners flush. One root-of-roots publish. The child lists N filtered roots. No copy. |
| Owner loss | Undone interval (C, vr], with f_s lagging at most about 2·`MARK_FULL_EVERY` Marks (F2). Nothing is undone if `issued_s` ≤ f_s. The write pause runs from L1 to `Restored`: two home records, one round of keyed replies, and the A20 wait. Plus RE4's marker scan of s's anchor cells and RE5(b) over s's files. |
| Undeclared lost owner | Only `Xact`s naming it stall (M2). Gating globals that need it are refused until it is declared. |
| Home loss | Undone interval (f_H, head], bounded by F2 for home. N − 1 transient flushes, RE5(b), then re-splits, none copying. |
| Steady state | One annex CAS per 2^32 versions. The `issued_s` raise rides the lease Mark. F2 sends mail only to lagging owners. A purge receipt at N > 1 waits for one checkpoint. |

## 8. N = 1 unchanged, byte for byte

**Nothing new is written at N = 1.** There is no home, so none of these exist:
- `ShardLossDeclared` or `ShardSuccession`;
- `issued_s`;
- *Restoring*, the acknowledgement hold, or keyed L1 replies;
- `FlushThrough`;
- the ceiling;
- `Lapsed{Restored}`;
- M2;
- RE5.

The reservation rule is today's incarnation rule.

**Encodings stay identical.**
- `HeadAnnex` writes v4 whenever `version_ceiling` is absent. The v5 decoder ships before any writer of v5.
- `Restored.cause`, `Mark.issued` and the cell.v1 receipt fields `cut`, `undone` and `cause` are optional and skipped when absent.
- A byte-identity test covers N = 1 restore, fork and loss. RC6 is the identity at N = 1.

**Closed or not adopted at N = 1.**
- **Receipt dedup across an undone interval: closed.** Its premise was false. Receipts are rows, and a restore rewinds them.
- **Checkpoint-before-receipt (RE5a): not adopted at N = 1.** An N = 1 purge settles only after both regions' keyrings are punctured, so an inherited pre-rewrite file holds only ciphertext under a destroyed key.
- **[PRE] 1 at N = 1** remains its own item.

## 9. Open items and obligations

1. [PRE] 1 at N = 1: bare positions across a successor.
2. [PRE] 3: the purge breadth on lost keepers' disks.
3. **Tracked check:** every byte of a unit is sealed under the unit key, derived files included (index sections, witness files, held copies), so that keyring puncture alone meets the legal bound. RE5 at N > 1 and the N = 1 position in §8 both rest on it.
4. Tests at N = 2, all owed:
   - restore-then-write: 4c9f471c56 already covers it; add the owner-loss and home-loss variants;
   - X7 under a loss: no `Void` over a `Commit`;
   - L1's keyed completion;
   - an undeclared owner past X8 (M2);
   - the receipt fields.
5. TLA+ obligations for Codex:
   - the procedure L1–L6, with a zombie seat and a home failover at every step;
   - RC2 under a loss;
   - M2's withdrawal keeping V6′.

## 10. Mapping of findings

**review.md**

| # | Disposition | Where |
|---|---|---|
| A | Guard landed (32727d2bfe, 1e16928f76). G1 and G2 fixed by a separate lane. | §0 |
| 1 | Undone by cut at the succession's version. No `Void` over a `Commit`. | RC3, L2, L3 |
| 2 | `issued_s` is a durable upper bound. | F1 |
| 3 | `ShardLossDeclared` is durable and comes first. | L1 |
| 4 | Filter by P*. | P1, P2 |
| 5 | Age-bounded flush. | F2 |
| 6 | Superseded by the incarnation rule (rev2 R4). | §3 |
| 7 | `FlushThrough{vr−1}` before commit. | A2 |
| 8 | *Restoring* for every restore, plus a generation bump. | A1 |
| 9 | RE5. | §3 |
| 10 | Identity and authority split. | L5 |
| 11 | Carried holds; disposal waits on them. | H5, §3 |
| 12 | Snap the cut down over V11 ties. | RC6 |
| 13 | One procedure. | L7 |
| 14 | X9 released. Transient seats run X6. | L2, H2 |
| 15 | v4 annex, optional fields, byte test. | §8 |
| C | RV3; a remote `fold_own_headroom` driver. | §6, §3 |

**review-rev2.md**

| # | Disposition | Where |
|---|---|---|
| R1 | The loss records gate grants but skip A20. Undone by cut takes effect at L2's version. | L1, L2, L6 |
| R2 | Acknowledgement hold, completed by M1's keyed replies. The home-loss residue is stated. | L1, A1, H2 |
| R3 | Identity (shard, v); authority (database, epoch). | L5 |
| R4 | The fold is dropped; the incarnation rule holds. Receipts are rows. | §3 |
| R5 | Purge-frontier filter. Checkpoint before receipt at N > 1. | RE5 |
| R6 | Full `issued_s` coverage. Giver trim waits for the receiver's checkpoint. | F1 |
| R7 | `FlushThrough` mail. The bound is in versions. | F2 |
| R8 | P* := `owner_at(·, C)`. | P1 |
| R9 | Superseded by M2. | L7, M2 |
| G1, G2 | Separate lane. H5 retires every database a `Prepare` created. | §0, H5 |

**review-rev3.md**

| # | Disposition | Where |
|---|---|---|
| M1 | L1 completes on every survivor's keyed acknowledgement. The guarantee is stated from that point, and also applies to A1. | L1, A1 |
| M2 | Past X8, gating globals that would wait on the unreachable owner are refused (Busy `owner-unreachable`), and those already armed are withdrawn. | L7, M2 |
| L1 | c0 = min over declared owners of c_s. | L1 |
| L2 | §8: the dedup item is closed; RE5(a) is not adopted at N = 1; the sealing check is tracked. | §8, §9 |
| L3 | RE5(b) names its comparison: the purge frontier against the newest K11 completion. | RE5 |

## 11. Seams

| Seam | Where | Change |
|---|---|---|
| S1 | `Forks::{restore_to, fork_root, fork_point, cold_fork_point, fork_lost, retained_root}` | Route to new `Plane` hooks served by `ShardedCore::{restore_shards, shard_fork_roots}`. Each guard is replaced as its path lands. |
| S2 | `apply_restored` | Empty-index check, `fold_own_headroom`, deadline reconcile, `retire_held_answers`. |
| S3 | Home mail | `FlushThrough{c}`, answered by `PublishShardRoot`. Additive in `rtdb.shard.v1`. |
| S4 | Desk `DeclareLost` | A shard target. |
| S4 | Home | `ShardLossDeclared` and `ShardSuccession` as additive `ShardRecord` tags. Both are exempt from `decided_below`. Keyed L1 replies, as for `RaiseFloor`. `undecided_below` excludes versions undone by cut. *Restoring* and the acknowledgement hold. `Refuse` for an `Xact` that names a declared owner. M2's refusal and withdrawal through `PendingGlobal::drop`. |
| S4 | s′ | Opens through `fail_over_own`'s writer path. `adopt_received` accepts `AdoptedTail::Lost`. Shard-api answers carry the (database, epoch) authority. |
| S5 | Home loss | `loss_successor_root` on a sharded checkpoint: transient seats with X6, `roots_for_fork`, `child_catalog(…, P*)`, the offset to F′, carried holds, and retiring every database a `Prepare` created. |
| S6 | Placement and flush | `Mark.issued` (F1). Giver trim waits for the receiver's checkpoint. F2 mail. RC5 floor clamp. |
| S6 | `HeadAnnex` | v5 `version_ceiling`. RV3 in `Home::resuming`. |
| S7 | Receipts | `RestoreReceipt` and the `Lost` outcome gain optional `cut`, `undone` and `cause`. |
| S8 | Erasure and the book | RE2, RE4, RE5. A per-unit purge frontier in roots. R53 `settle` requires checkpoint coverage at N > 1. `Lapsed{Restored}` in `Reservations`. |
