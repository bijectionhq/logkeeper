# Adversarial review: SHARD-v2 §5.1 rev 2 (erase and mask as a unit-scoped Xact)

Read against SHARD-v2 on origin/main (a19d52b3), R57 RECONCILED rev 3, and NOTE.md rev 2.

Notation: `v` is the erase Xact's version, `P` is its participant set (E1), `U` is the erased unit, and `Fam` is `FamilyClosure(U)`. `G`, `R`, `Q` and `F` are shards. Unless stated otherwise, `Q` is not in `P`.

The core idea survives: ordering the mask only among the owners of family cells is enough for the cuts those owners serve. But E1 defines `P` too narrowly in three ways (closure timing, read participants, history owners), and the mask is not carried by the cell handoff. Each of these has a concrete leak.

---

## F1. Closure growth between plan and v−1: `P` is fixed before the closure it depends on is known (BREAKS)

E1 fixes `P` "at plan time" from `FamilyClosure` at v−1. But X1 sends the holds when `(v, v+1)` is granted. The closure at v−1 can only be read under those holds (X2), from the root's owner (E7). So the predicted `P` is built from home's view at grant time, and that view can be behind the closure at v−1.

Interleaving:
1. `Q` coordinates `Xact(u)`, with u < v. It attaches a new place `F′` (a fork of a family member) to `Fam`, and goes through the root's owner `p₀` as E7 requires. `F′`'s cells are owned by `Q`. `Xact(u)` is granted but not yet decided.
2. Home grants `v`. It computes `P` from the closure it knows, which does not include `F′`, so `Q ∉ P`. It sends holds to `P`.
3. `Xact(u)` commits. `p₀`'s X2 answer for `v−1` waits for it, correctly, and so the closure at v−1 contains `F′`.
4. `Xact(v)` commits. `Q` was never held. It frames above v and serves `F′`'s rows (fork rows or parent files held by reference) at cuts ≥ v with no mask.

**Fix:** split E1 into two steps.
- At grant, `P` is a prediction.
- After the X2 reads, the coordinator computes `P* = {home} ∪ owners_at(cells of Fam at v−1) ∪ part owners ∪ read owners`. If `P* ⊄ P`, it appends `Refuse` and retries at a new v.

State this as part of X11.

## F2. `P` omits the transaction's own read and claim participants (BREAKS as written)

E1 lists `P` exhaustively: home, family owners and staged-part owners. An erase transaction with writes also reads at v−1, through guards and unique claims, and R57 §5 requires a unique claim to read every owner of the place.

Interleaving:
1. `T` erases `U` and inserts `email=x` into place `X`, which is split between `Q1` (where the staged part sits) and `Q2`.
2. `P` contains `Q1` but not `Q2`, so `Q2` is never held.
3. At u < v, `Q2` commits a concurrent insert of `email=x`. `T`'s claim read at v−1 never saw `Q2` in a durable prefix, because there was no X2 on `Q2`.
4. The value is now held twice.

The same gap applies to any guard read of a cell on a shard outside `P`.

**Fix:** define `P` as the ordinary Xact participant set (owners of every cell read, guarded, claimed or written), plus `{home}`, plus the owners of every cell of `Fam` at v−1.

## F3. Reads at old cuts: the mask is applied at read admission, but those reads are served by shards that are not participants (BREAKS)

R52 places the mask at read admission. As built, `admit_replica_read` checks the *live* family closure, so the mask covers reads admitted after the erase at **any** cut, not only at cuts ≥ v. E5 argues only about cuts ≥ v.

**(a) Former owners.**
1. At u₀, a cell `c ∈ Fam` belongs to `F`. A `Place` at `vp`, with u₀ < vp < v, moves it to `p`.
2. `owners_at(v−1, c) = p`, so `F ∉ P`.
3. `F` still serves cuts below `vp`, through a pinned cut, a read lease (up to 600 s), an R30 paging continuation, a feed resume, or a follower. `ReadPins` keep its files.
4. After the erase is acknowledged, a pinned read at u₀ goes to `owners_at(u₀, c) = F`.
5. `F`'s live ledger never received `Erased{U}`, so it returns `U`'s rows.

Under §5's gate this could not happen, because every shard learned the erase before framing above it.

**(b) Participants during the hold.**
1. `Xact(v)` becomes durable at home, and the client is acknowledged. X5 makes only the participant's *own* acknowledgements wait for its copy.
2. Participant `p` has not yet received the decision.
3. A read at cut u < v is admitted at `p`. X5 makes only reads at ≥ v wait, so this one runs.
4. `p` admits it with no mask.

**Fix:**
- (a) Widen `P` to every owner of a family cell at every cut in `[read floor, v−1]`, from the placement trail. This set is bounded, because the read floor and lease TTL bound it, and it is still not "all shards". Alternatively, route old-cut admission through the cell's current owner.
- (b) Two rules:
  - While a participant holds an open scoped Xact, reads touching `Fam` wait at **every** cut for the decision.
  - The erase acknowledgement waits until every participant's copy is durable (as RaiseFloor waits for keyed acknowledgements). Without that, a participant that never received the decision cannot mask a read at u < v.

## F4. The mask is not cell-keyed, so a range-filtered handoff drops it (BREAKS)

E6 says "the receiver adopts the giver's base, which includes the copy at v, so the mask moves with the cell." But two things contradict that:
- R57 §7 makes adoption range-filtered, deciding each entry by `cell_of(base key)`.
- The R52 mask and the erase ledger are shard-level records (each shard keeps a ledger of `UnitDigest`s), not cell-keyed rows.

Interleaving:
1. `Xact(v)` commits with `G ∈ P`.
2. At `vp > v`, a `Place` moves a family cell range from `G` to `R`, with `R ∉ P`. A20 orders it correctly after v.
3. `R` adopts `G`'s files by reference, filtered to the range. The files still physically contain `U`'s rows, because the E9 purge is a due. The filter drops the ledger and mask entry, since they have no cell.
4. At cut ≥ vp, `R` serves `U`'s rows.

The physical purge has the same problem. The purge due is armed at `G`, but `R` now holds references to the files.

**Fix:** make the scoped effects in force on a family a named part of the handoff carry: every committed mask and ledger entry whose family intersects the moved range, absorbed under (giver, `Place` version) like R57 partials. `R` refuses to serve before `Adopted`, so this is atomic. Add to X11: a receiver applies every scoped effect for its cells at or below its adopt cut before it serves. The purge dues follow the file references (R57 §7's "readable until … durable at the receiver" rule extended to purge).

## F5. "Pending `Place`" is underspecified, and the wait is in the wrong place (GAP)

**(a)** A `Place` at `vp < v` that has been assigned but is not yet durable (a possibly-landed home global under A21) can be decided either way. If home computes `owners_at(v−1)` from its committed view, it misses `R` when `vp` commits. If it uses the assigned view, it names `R` wrongly when `vp` is voided. In the first case `R` owns a family cell at v−1, is not held, and serves it unmasked.

**(b)** E6 makes "the plan wait for `Adopted`". If the wait starts after the holds:
- home, as coordinator, cannot frame above v before `Xact(v)`;
- the receiver's root cannot cover a frontier ≥ v (X5).

Any adoption step that needs either of those stalls until X8 refuses. If the handoff takes longer than `slot_window_max`, the erase livelocks.

**Fix:**
- Define pending as "any `Place` with `vp < v` that is not yet decided, or decided but not `Adopted`", on family cells **or on staged-part or read cells**.
- Make the wait happen before `v` is granted, so no hold is open during it.
- Bound the wait by the X9 handoff liveness rule, with a typed retryable refusal.

## F6. E7's "read through the root's owner" must be an Xact, and "attach" must be defined (GAP)

**(a)** If the attach check is a peer read rather than an X2 read under a hold, it can be a non-durable or pre-v read. Interleaving:
1. `Q` peer-reads the closure at `p₀` while `Xact(v)` is undecided, and sees no erase.
2. `Q ∉ P` is not held, is granted u > v, and commits a fork of a family member.
3. The fork reads parent rows by reference, and those rows are now erased.

**Fix:** make an attach an Xact with `p₀` as a participant (or local at `p₀`). Then X2 at `p₀` for `u−1 ≥ v` includes the copy at v.

**(b)** "Attach" covers only joining the family. It does not cover a write at u > v of a new row of `U` (or of another closure member) into an existing family cell. That write lands on a participant, which is fine, but E7 does not say whether it is refused or masked. If the R52 mask covers only rows at versions ≤ v, the row is resurrected.

**Fix:** X12 also states that every write into `Fam` at u > v is judged against the mask at its owner at u−1.

## F7. Other transactions' staged parts published after v (GAP)

R37 parts are staged before Publish. Interleaving:
1. `T2` stages a part writing `U`'s row at cell `c`, owned by `p`, at some time before v. Its decision reads were made then.
2. `Xact(v)` erases `U`.
3. `T2`'s Publish lands at u > v and installs the part, carrying pre-erase content. Nothing in E1–E11 re-checks a part against a mask that committed between staging and Publish.

E11 also leaves the erase transaction's own staged parts outstanding after Refuse or Void. Those parts are family content held at shards, and possibly at non-participants after a handoff.

**Fix:** the Publish at u re-validates every part against the scoped effects in force at u−1, at the part's owner, which is a participant or receives the mask through the F4 carry. A part on an erased family is refused with a typed code. Staged parts of `Fam` are included in the purge.

## F8. The physical erasure set is wider than `P` (GAP)

E9 arms the irreversible effects "as dues armed by the durable `Xact(v)`", which means at the participants. Family content also lives elsewhere:
- **Coordinator streams.** Earlier `Xact(u)` records hold `writes_by_participant` for family rows in the stream of a coordinator `Q ∉ P`, until X9 trims them. X10 readers fetch these records.
- **Former owners.** Retired or unplaced databases and file references, as in F3(a).
- **Followers and replicas.** The followers of those shards.
- **Staged parts.** F7.

R57 §7 already says the erase plan covers every database that held any family cell over the whole placement trail. E9 must say that too, and add coordinator Xact payloads.

**Fix:** the purge plan is computed from the placement trail plus the set of Xact coordinators that named a family cell above the trim floor. Key shredding, if used, closes it cryptographically.

## F9. §5's precondition, the audit, is assumed rather than discharged (GAP)

§5 deferred A's relaxation "gated on an audit showing that no write decision reads masked rows". E2 asserts the conclusion: "only the shards that hold cells of the erased family can serve such a row". R57's single placer covers index entries, deadline slots, held copies and witness rows. Router sections and partials are per (place, owner), and holders are a subset of `owners_at`. But four things are not shown:
- coordinator Xact payloads (F8);
- reads at old cuts on former owners (F3);
- typed or derived tables that copy a family row's fields into a non-family place;
- held-copy (R33) sources, including the open item that an erase's hold source sits on another shard.

**Fix:** state law X13. Every byte whose visibility the family mask governs lies in a cell of a place in `Fam` (rows, derived entries, held copies, partial contributions) or in a record of a family Xact. Every placer and derivation must have a shell enforcing it, so the audit is mechanical.

## F10. Nits

- E8 should forbid writing a row of **any unit in `Fam`**, not only of "a unit it erases".
- `owners_at(v−1, c)` mixes R57's signatures. For a cell it is `owner_at(c, v−1)`, and for a place it is `owners_at(place, v−1)`.
- Home is in every erase's `P`, so routine erases hold home's whole stream for the X1 window. That moves the throughput risk from every shard to home. Measure it in place of §10's "erase-campaign throughput through the §5 gate".
- E3: the scoped Xact must also be listed in the Mark delta at v (V5′), so read-only participants owe a copy. Read-only participants are already in R56, but say so in the §3 text.

## Checked and found sound

- **Cross-shard Xacts by non-participants.** Ones at u < v that read family cells are ordered before v, because X2 at the cell owner requires every grant below v to be decided. Ones at u > v that read family cells see the copy through X2 at a participant.
- **Home failover (V9′).** An undurable `Xact(v)` is voided (X7). A non-participant frame above v depends on no erase, provided X13 holds, so removing erase from condition 4 loses nothing.
- **X6 successor.** A participant's successor applies the scoped part with the copy.
- **Feeds at ≥ v.** They merge one event at v (X10).
- **Unrelated shards granted above an undecided v.** Correct only once F1–F4 are fixed.
- **A20.** A gating global or `Place` above v waits for `Xact(v)`.

## Verdict: SOUND WITH FIXES

As written, rev 2 is unsound in four places:
- F1: the closure is predicted before v−1 is known.
- F2: `P` omits the read and claim owners.
- F3: reads at old cuts at former owners, and at participants during the hold.
- F4: the mask is lost by a range-filtered handoff.

Each has a contained fix that keeps unrelated shards ungated:
- validate `P` after the X2 reads;
- define `P` as the Xact participant set ∪ the family owners over the retained placement trail;
- make reads wait at every cut while the hold is open, and acknowledge only after every participant's copy is durable;
- carry the scoped effects with the cells.

F5–F9 are specification gaps the implementation would otherwise fill ad hoc.

---

# Addendum: fork members across databases (finish-rtdb question)

**Proposal under test.** The Xact covers only the erasing database `D` (its home and owners). Each other fork member `M` (with its own home and version line) observes the mask through R52's read-admission check against the family ledger, from "its first admission after the family mark publishes".

Verdict on the addendum: **SOUND WITH FIXES.** It fails as written. "Publication" is undefined, admission against the ledger is not linearizable, and nothing orders the mask in `M`'s own version line.

## M1. "Publication" is not defined or ordered against `Xact(v)` and the acknowledgement (BREAKS)

Three failures:
- **(a) The acknowledgement comes before publication.**
  1. `Xact_D(v)` becomes durable and the erase is acknowledged.
  2. The ledger entry is not yet written.
  3. The client then reads `M`, which serves `U`'s rows.

  Real-time order is broken: the erase was acknowledged, and yet it is not visible.
- **(b) Publication comes before `Xact_D(v)` is decided.** `Xact_D(v)` is later voided (X7). Every member is then masked, but `D` is not, so the erase happened in some members and not others.
- **(c) Home fails over in between.** `D`'s home fails over between `Xact_D(v)` and publication. Nobody re-drives the publication, and the members are never masked.

**Fix:** define publication as a durable, idempotent entry in the family ledger keyed by `(D, v)`:
- It is written only by a due armed by the durable committed `Xact_D(v)` (E9), so it is replayed by X6 or the successor home.
- The erase acknowledgement waits for publication **and** for M2's member acknowledgements.
- A void never publishes.

## M2. "First admission after publication" is not linearizable (BREAKS)

Admission checks the *member's view* of the family ledger. Today `admit_replica_read` uses a closure that is "read afresh before each batch", and is cached in between.

Interleaving:
1. Publication completes, and the erase is acknowledged (even with the M1 fix).
2. On `M` (on one of `M`'s shards, or on a follower of `M`), admission uses the ledger copy cached from before publication.
3. That admission returns `U`'s rows after the acknowledgement.

**Fix:** `M` (each of its shards and followers) may admit family reads only while it holds a **registration** on the family ledger. Publication completes only when one of two things is true for every registered holder:
- it has given a keyed acknowledgement (the RaiseFloor pattern);
- its registration has been revoked by fencing it (a Logkeeper head CAS on that member's writer).

Revocation must not rely on TTL expiry, because E-WINDOW forbids safety decisions that read a clock. A parked or unregistered member re-reads the ledger before its first admission. That makes "first admission after publication" a real ordering.

## M3. Reads and streams admitted before publication outlive it (BREAKS)

Admission is a one-time check, but several operations started before publication keep emitting rows after the acknowledgement:
- long scans;
- R30 paging continuations;
- pinned cuts under a read lease (up to 600 s);
- live feeds and subscriptions;
- feed or cursor *resumes* from a position before the erase;
- follower tails.

**Fix:**
- Every page, continuation, lease renewal and feed batch is a fresh admission.
- A live feed re-checks the ledger per emitted event, or the member acknowledgement in M2 waits until the member has re-admitted or closed its open streams on the family.
- A feed resuming at a position before the erase emits masked content as absent (or a typed `erased` tombstone), not the stored rows.

## M4. A member has no version at which the mask applies, so its later writes can resurrect content (GAP leading to BREAKS)

In `M`, the mask is applied as an admission filter, not as an event in `M`'s version line.

Interleaving:
1. In the window before `M` observes publication, a write on `M` at `m_u` updates `U`'s row, or derives a row in another unit from it (its write decision reads masked content).
2. After publication, the source is masked, but the derived row in another unit persists in `M`, and so does any history.

If the mask is defined by version ("rows ≤ v"), it means nothing in `M`, since `v` is `D`'s version.

**Fix:** observation is an ordered event in `M`. `M` applies the published entry as its **own local scoped effect at its own version `m_v`**: a local Xact or a home commit in `M`, carrying the mask under E3/E4 semantics within `M`. Then:
- `M` is atomic within its own line.
- The mask covers every version of `U`'s rows in `M` (unit-wide, not version-bounded).
- Writes into the family in `M` at `m_u > m_v` are judged against the mask at their owner (X12), and refused.

The member acknowledgement in M2 is "`M`'s local scoped commit at `m_v` is durable". With this, "atomic within the erasing database" becomes "atomic within each member at its own version, and every member's version is in place before the acknowledgement".

## M5. A member re-attaches by forking during the window (BREAKS)

Interleaving:
1. `Xact_D(v)` commits.
2. Before publication, `M` forks a new member `M′` from a family member. `M′` holds `U`'s data by reference.
3. The family membership used to plan the purge and the acknowledgements in M2 was taken before `M′` existed. `M′` is never registered, never acknowledges, and its data is never purged.

**Fix:** fork creation and publication are serialized on the family ledger record (a CAS):
- A fork that wins before publication is a member that publication must wait for and purge.
- A fork after publication inherits the mask at birth (its first local scoped effect).

The purge set is the membership at publication, plus all earlier members over the trail.

## M6. Reads across members see torn state (GAP)

If any API reads several members of the family together (a family query, or a fork comparison), it can see `D` masked and `M` unmasked, or the reverse. No single cut spans databases.

**Fix:** either state that no cross-member read API is snapshot-consistent, or make such a read refuse while any member is mid-publication (that member has not yet acknowledged). The second is preferable.

## Addendum summary

Within `D`, the Xact plus F1–F4 is sound. Across members, it is sound only if all four of these hold:
1. Publication is a due driven by the commit, keyed by `(D, v)`.
2. The acknowledgement waits for every registered member's keyed acknowledgement, with fencing (never a timeout) for members that stay silent.
3. Each member applies the mask as its own scoped commit at `m_v`, and re-admits every page, feed batch and continuation.
4. Forks are serialized against publication on the ledger record.
