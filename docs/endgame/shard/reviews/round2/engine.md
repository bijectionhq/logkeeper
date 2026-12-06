# Round 2, engine lens: fidelity, the cross-shard protocol, and the Version/Lsn audit

Reviewer: E (engine, storage, time). Inputs: `CONVERGENCE.md`, `SHARD-v1.md` draft 2, `reviews/design-engine.md`,
`reviews/compare-engine.md`, and the D-items of `reviews/compare-ordering.md` and `reviews/compare-minimal.md`.
RTDB citations are relative to `/Users/sachaichbiah/code/rtdb/rust/crates/`.

Severity scale used throughout:

- **S1**: wrong at N > 1 or after any non-dense period. It corrupts history, loses a commit, or breaks a law.
- **S2**: a gap. The text is silent where an implementer must choose, and a natural choice is wrong.
- **S3**: wording. It is misleading, but the code that follows it would still be right.

---

## Part 1. Fidelity of draft 2 to design E

Draft 2 carries the core of E faithfully. It keeps the binding before resolve, `tx_id = v`, dense versions at N = 1, holes
without gap fill, one catalog root per shard plus a root of roots, undeclared tables at home, `Place` with an `Adopted`
handoff, and Slot/Settle as the candidate for §6. The findings below are where it lost or bent something.

### FD1 (S2). §4 makes fresh multi-shard reads depend on the sequencer

Draft 2, §4 says: "Fresh read, several shards: Take `v_r`, the sequencer's latest granted version (one hop)…"

E did not route reads through home. A write acknowledged before the read started has its version at or below the head
that the one reader rule returns on the shard that wrote it. So the maximum of the per-shard heads, over the touched
shards, is already a linearizable `v_r`.

Asking the sequencer instead has three costs:
- it adds a dependency on home to every multi-shard read;
- it contradicts §9, which says reads continue while home is down (they would continue only for single-shard reads);
- it makes `v_r` larger than needed, so reads wait on more completeness.

Replacement:

> | Fresh read, several shards | Run the one reader rule on each touched shard; `v_r` is the maximum of their heads.
> Wait until each touched shard is complete through `v_r`, then read at `v_r`. No sequencer hop: a write acknowledged
> before the read began is at or below its own shard's head. |

### FD2 (S1). V7 Lease: "no lease at N = 1" is true only while the line is dense

The N = 1 column of V7 says: "No lease is ever written, because versions never run ahead of the log". That holds only
while `v == Lsn`.

After a split and a merge back to N = 1, versions run ahead of home's Lsn, because the other streams consumed versions.
They stay ahead forever unless the sequencer rule `next = max(last + 1, next home Lsn)` lets the log catch up, which it
never does when versions lead.

So a database that was once split keeps needing the lease even at N = 1. A failover that skips the lease reissues
versions that are already durable in parked shard catalogs. The draft also lost the sequencer rule itself.

Replacement for the V7 row, and an addition to §3:

> | **V7 Lease** | A new sequencer starts above the last durable `VersionLease{through}` on home, so no version is ever
> issued twice. The sequencer grants only below `through` and extends it ahead of need, as a window of versions. | While
> the line is **dense** (`next version == next home Lsn`, true from genesis until the first split), no lease is written.
> Once a database has left dense mode it keeps its lease, also at N = 1. |
>
> §3 addition: the sequencer's next version is `max(last + 1, next home Lsn)`. At N = 1 with a dense line, this is today's
> `Authority.next` (`writer/src/multi/pipeline.rs:563`).

### FD3 (S1). Holes in stage 1: "reads the stream end" races in-flight frames

§4 Completeness says the failover "fences the old writer, reads the stream end, and every granted version above that end
is void". In stage 2 a fence is a Logkeeper fence, and that is correct.

In stage 1, however, the dead shard writer's frames are appended by **home**. A frame the old shard writer sent before
dying can reach home after the new writer has read the end. Home would then append a version that the failover had
already declared void.

The cure is that, in stage 1, the fence is itself a record in home's one log, and home refuses older-epoch frames after
it. §9 alludes to this ("a home-side reassignment by `Place`") but §4 does not tie hole closure to it.

Replacement for the §4 "closes its holes" bullet:

> - The shard's failover closes its holes. **Stage 2:** it fences the old shard writer's Logkeeper segment, reads the
>   stream end, and every granted version above that end is void. **Stage 1:** home appends `Place{places, shard,
>   epoch e+1}` to its own log. Home refuses any frame tagged with an older epoch for those places from then on, and
>   readers ignore such frames after that record. The stream end is the last frame of epoch `e` before the `Place`.
>   Either way, a stream is version-monotone, so a later append above a granted version closes it implicitly. Only the
>   tail needs the fence.

### FD4 (S2). Per-shard catalog roots need two coordinates, not one

§8 says "`FoldImage` records the version it covers". The root of roots must record, for each shard:
- **`frontier: Version`**: the shard's stream is complete through it, and every row it holds is at or below it;
- **`through: Lsn`**: the position in the log (home's log in stage 1, the shard's own in stage 2) after which replay
  resumes. Roots are also named by this position (`fold/src/placed_roots.rs:58-59, 213-214`; `root_key`).

Today `RootPublish.through` (`types/src/kernel.rs:270`) serves both roles. See audit A7 for the code that compares it with
`last_write`. In stage 1 the two are different numbers for every shard except, at times, home.

Replacement for the §8 bullet:

> - **The database root** is the home root plus `shards: [(shard, places, root ref, frontier: Version, through: Lsn)]`,
>   an absent field at N = 1 (`fold/src/pages/pages/root.rs:47-56`). `frontier` is what readers and completeness use;
>   `through` is where replay of that shard's stream resumes, and what trim uses. `RootPublish` gains `frontier`, equal to
>   `through` in dense mode.

### FD5 (S2). Stage-1 trim makes idle shards pay, and measures the lag in the wrong units

This feature is new in the draft: E had no shared log. Two corrections follow.

First, "trims below the minimum shard frontier" must use the Lsn form (FD4 `through`), not the version frontier.

Second, an **idle** shard has no frames above its root. Its replay start can therefore advance to the log tail for free.
Otherwise one idle shard pins trim, or "forced to flush" makes it publish empty roots for ever.

Also, "lagging the log tail by more than `U`" counts other shards' bytes. A shard with little traffic in a busy database
would flush constantly. The lag must be measured over the shard's own frames.

Replacement for the §8 stage-1 trim bullet:

> - stage 1: the shared log trims below `min over shards of replay_start(shard)`. Here `replay_start` is the Lsn after the
>   shard's root `through`, or the log tail if the shard has no frame above its root. A shard whose **own** frames above
>   its root exceed `U` bytes is forced to flush. A shard is never forced to flush only because other shards wrote.

### FD6 (S1). Park and merge: merged files become "inherited", which changes erase checks

§8 says: "Park: every shard merges back into home (catalog only, no data rewrite)". In today's catalog a file's
`Life.admitted` is producer-relative:

```rust
// fold/src/pages/publish.rs:36
pub fn admitted_in(&self, own: DatabaseId) -> Pos { if self.producer == own { self.admitted } else { Pos(0) } }
```

A file produced under shard B's catalog id and listed by home's catalog after the merge has `admitted_in(home) == 0`, so
it is read as inherited from an ancestor. That changes:
- `erase_witness_covers_input` (`fold/src/catalog/publish_step.rs:85-87`, called at `publish.rs:205`);
- the derived-publication check at `fold/src/pages/publish.rs:192-212`.

As a result an erase may skip a merged file that it must rewrite, or refuse a correct compaction.

Merge also lost its ordering. Places move by a global `Place`. B's unflushed tail goes to home by `Adopted`. B then ends
Terminal (stage 2: its Logkeeper database seals and is disposed under its own last checkpoint; stage 1: nothing to
dispose). Only then does home's root drop B's entry.

Replacement for the §8 Park bullet and the §9 Merge line:

> - **Merge of B into H** (and park, which merges every shard into home): a global `Place{R_B → H}` at version `v`;
>   B, caught up through `v`, hands its unflushed tail to H as `Adopted`; H's catalog **re-admits** B's live files at `v`
>   with `producer = H` and `first` unchanged (a catalog-only `Publish` with no data rewrite), so producer-relative
>   checks see them as H's own; then B's head ends Terminal. In stage 2, B's Logkeeper database is disposed under its last
>   checkpoint. Only then does the root of roots drop B's entry. The version line stays leased (V7).

### FD7 (S2). The grant lost the time floors and the timed-write frame

E's grant (refined in compare-engine E5) carries the batch's **time floors**:
- `receiver_time` (`cell/src/decide.rs:163-164`, `assign(None, head.system_time, Observed(now.max(receiver_time)))`);
- the store reading floor (`writer/src/multi/pipeline.rs:2050-2061`, `store_resolve.rs:145-148`).

The sequencer must take the maximum of these floors when it stamps `t`. Otherwise class-b decisions see a `t` below a
floor they already observed.

A timed write takes a **framed** grant `(v, v + 1)`: its receipt is at `v + 1` (`tx/src/transact/store_resolve.rs:329-333`;
`writer/src/multi.rs:215-226`, `Frame::timed`).

Replacement for §3 step 2:

> 2. The shard admits it, then asks the sequencer for a grant covering its whole arrived batch. The request carries, per
>    transaction, its time floor (receiver time, store reading floor) and whether it is timed. A timed transaction gets
>    a framed grant `(v, v + 1)`, and `v + 1` is its terminal record's version. `t` is `assign` against the database-wide
>    predecessor and the batch's maximum floor.

### FD8 (S1). F1's classification is wrong in two places

The F1 row in §11 lists "flush tail" as physical and `through` as physical. Neither is right:

- **The flush tail is logical.** `Publication.tail: Option<(Pos, Pos)>` (`types/src/kernel.rs:292`) is converted to
  `TxId` and indexes the live index (`fold/src/head.rs:224-232`, `tail_tables(table, tx(lo)?, tx(hi)?)`). The flush
  takes `through = frozen.hi().tx_id` (`writer/src/multi/flush.rs:205`). The comment at `fold/src/head.rs:224` states the
  N = 1 coincidence: "Live positions are log positions, so `hi` is the transaction the cut ends at".
- **`RootPublish.through` is both.** See FD4 and audit A7.

The proposed assertion `version == lsn` at N = 1 is also wrong after a merge back (FD2).

Replacement for the F1 row:

> | F1 | Distinct `Version` and `Lsn` types. **Logical (`Version`):** `tx_id`, basis/cut, receipts, batches and
> `rtdb$batches`, feed cursors, `last_write`, `flushed`, the flush tail `(lo, hi]`, freeze and absorb keys, erase and
> revocation positions, store versions, a root's `frontier`. **Physical (`Lsn`):** a record's place in a log, a root's
> `through` and object name, checkpoint, trim, seal and witness positions, segment bases, a fork's `at`. The seam is
> `LogCoordinates` (`tx/src/replay.rs:29-39`), today the identity, which becomes the per-stream `Lsn ↔ Version` map read
> from frames. In **dense mode** an assertion checks `version == lsn`. Work list: `reviews/round2/engine.md` Part 2b. | … |

### FD9 (S3). O1 "versions increase along every log" must say "stream"

In stage 1, home's one log interleaves streams in arrival order. Versions increase along each shard's subsequence (its
stream) but not along the log. Apply records of cross-shard Slots (Part 2a) are the one explicit exception: they name a
version reserved earlier.

Replacement:

> **O1**: versions strictly increase along every **stream** (in stage 1, the subsequence of home's log with that shard's
> place tag). The only record that names an earlier version is `Apply` or `Void` of a `Slot`, and it names that slot.

### FD10 (S2). §6 lost the parts of E that make it cheap

§6 is replaced in full by Part 2a. The draft dropped:
- participants voiding and re-granting conflicting later work (`take_redecisions`, `writer/src/multi/pipeline.rs:1196`)
  instead of blocking;
- "reads anywhere at `v − 1` are safe";
- "abort only on a write to a non-participant";
- "Settle waits for every Slot to be durable";
- the time floors in the grant.

---

## Part 2a. SHARD-v1 §6, candidate text

> ## 6. Cross-shard transactions
>
> ### 6.1 Terms
>
> - **T**: a transaction whose effects touch places on more than one shard. **C**: its coordinator, which is the shard
>   that admitted it. **P**: its participant set; C is always in P.
> - **Footprint** of T on a participant p: `H_p = (K_p, R_p)`, a set of keys and a set of key ranges. It is a
>   **superset of T's writes on p**. `K_p` holds the keys T declares or writes. `R_p` holds the range of every `Range`,
>   `Count` or `Receipt` read T makes on p, because its writes there may be derived from such a read (an `UPDATE … WHERE`,
>   an insert keyed by a count, a receipt row).
> - **Hold**: `(T, v, C, epoch_C, H_p)`, installed on p by its `Slot`.
> - Records (kinds reserved now, F9):
>   - `Slot{v, T, C, epoch_C, H_p}` in p's stream;
>   - `Settle{v + 1, T, outcome, shares}` in C's stream;
>   - `Apply{v}` and `Void{v}` in p's stream.
>
> ### 6.2 Why it is serializable without read locks
>
> T is serialized at its version `v`. It reads every shard **exactly at `v − 1`** (MVCC). No later write can change what
> T reads, so T itself never sees a phantom or a non-repeatable read, whatever it reads, on any shard.
>
> The only hazard is the other direction: a later transaction `u > v` on p that must see T's writes. Holds exist only for
> that, so they cover T's **writes** (a superset), never its reads. A `u` that writes a key T only read needs no wait:
> `u` is after T, and T read `v − 1`.
>
> ### 6.3 Protocol
>
> 0. **Reconnaissance (dependent transactions only).** When P depends on data (for example, an insert whose key is
>    computed from a read on another shard), C runs a dry resolve at any recent exact version. It takes no grant and no
>    holds, and serves `NeedReads` as exact reads. The result is a predicted participant set `P̂` and footprints `Ĥ_p`.
>    Static transactions skip this step: `P̂` and `Ĥ_p` come from their declared keys.
> 1. **Grant.** C asks the sequencer for a framed grant `(v, v + 1)` naming `P̂`, with T's time floor. The sequencer
>    stamps `t` for `v`; `v + 1` is the Settle's and carries no time. Before granting any version above `v` to a
>    participant p, it delivers `Slot v for T` to p on p's grant channel, together with `Ĥ_p`. This keeps p's stream
>    version-monotone with no extra round.
> 2. **Slot.** p appends `Slot{v, T, C, epoch_C, Ĥ_p}` at its place `v` in its stream and installs the hold. p's stream
>    is then complete through `v − 1` (O1), so exact reads of p at `v − 1` can be served.
> 3. **Read rounds.** C runs today's resolve loop (`writer/src/multi/pipeline.rs:1346`, `resolve_rounds`) at `(v, t)`.
>    - Each `NeedReads` round is served as exact reads at `v − 1`: local state on C; on another shard, a read that
>      waits for that shard to be complete through `v − 1`. Any shard may serve, participant or not.
>    - A read on a participant p **extends `H_p`** atomically with being served. If the range was already touched by a
>      `u > v` that p has resolved, p marks it **tainted** in the reply.
> 4. **Validation.** Resolve yields T's writes per shard. T aborts (`Settle{outcome: Refused}`) if any write:
>    - lands on a shard not in P (it has no Slot at `v`, and its stream may already be past `v`); or
>    - lands in a tainted range or key of some `H_p`.
>    A retry uses the resolved footprint as its `P̂`. After two such aborts the retry takes an all-shard grant, which
>    cannot miss a participant.
> 5. **Commit.** C appends `Settle{v + 1, T, Committed, shares}` once every participant's `Slot` is **durable** (each
>    participant's read reply or slot ack carries its durable mark). This record is the commit point. The shares travel
>    inside it, so a participant never needs C alive to apply. C replies to the client after the Settle is durable.
> 6. **Apply.** Each p appends `Apply{v}` with its share (or `Void{v}` on `Refused`) and releases the hold. p is complete
>    through `x ≥ v` only once its slot at `v` is applied or voided.
>
> ### 6.4 Bystanders: void and re-grant, never block the pipeline
>
> A later transaction `u` on p (with `v < v_u`) whose resolve **reads or writes** inside a live hold `H_p` (after the
> range extensions of step 3):
> - is **not** appended at `v_u`. Its version becomes a hole: p's stream is monotone, so the next append closes it.
> - goes back to admission and is re-granted after the hold releases. This reuses the re-decision path of today's
>   timed writes (`take_redecisions`, `writer/src/multi/pipeline.rs:1196`;
>   `tx/src/transact/pipeline.rs:18-32`).
>
> Work that does not conflict resolves and appends at once, so nothing waits at the head of the FIFO.
>
> Readers of p at versions `≥ v` wait for `Apply` or `Void` of the slot. That is about one C round (§6.7) and is the
> only stall that non-conflicting traffic sees.
>
> ### 6.5 Ordering and deadlock freedom
>
> T waits only on Slots with versions below `v`: its exact reads at `v − 1` need lower slots settled. It never waits on
> a higher one. Waits follow the version order, so there are no cycles and no wound-wait. A bound batch is never
> wounded after submission.
>
> ### 6.6 Failure
>
> - **C dies before `Settle`.** Every hold carries `epoch_C`. After writer silence `q`, a participant fences C's epoch:
>   - stage 2: the K2 in-scope fence on C's Logkeeper segment;
>   - stage 1: home appends `Place{C's places, epoch_C + 1}`, and the one log orders it against any Settle.
>
>   It then reads C's stream end. With no `Settle{v + 1}`, every participant appends `Void{v}`. C's successor finds the
>   same answer, and the client's `Unknown` resolves to "not committed" through its retry key, as today.
> - **C dies after `Settle`.** The participants apply from the Settle's shares. The client resolves `Unknown` to the
>   receipt.
> - **p dies before its Slot is durable.** C never commits, because step 5 requires durable Slots. C refuses after its
>   own timeout. p's failover closes `v` on p as a hole (FD3).
> - **p dies after its Slot is durable.** p's successor sees the Slot, reads C's Settle (waiting for C, or fencing it as
>   above) and appends `Apply` or `Void`.
> - **Home (the sequencer) dies.** No new grants for one detection interval, as for single-shard writes. Transactions
>   already granted finish, because Settle needs no sequencer.
> - **Foreign epochs.** p accepts a Settle only from the `epoch_C` named in its Slot, and C accepts read replies only
>   from the participant epoch it granted against.
>
> ### 6.7 Global writes
>
> A global write is an all-shard T (P = all shards) whose coordinator is home:
> - **DDL**: `H_p` is the whole key range of the affected table plus its definition;
> - **custody revocation**: the revoked group's tables;
> - **placement**: the moved places.
>
> Traffic on other tables proceeds; work on the affected table is voided and re-granted until `Apply`. Each shard pays
> one Slot and one Apply. Readers at `≥ v` wait one home round everywhere.
>
> ### 6.8 Stage 1 versus stage 2
>
> In stage 1, every Slot, Settle and Apply is a record in home's one log. A Slot that precedes the Settle in the log is
> durable whenever the Settle is, so step 5's durability check is free. The commit point is one home append, which can
> carry the shares and the Settle together. The fence of C is ordered by the same log.
>
> In stage 2 these become per-stream appends, and step 5 adds a durability ack, which is piggybacked on read replies.
>
> ### 6.9 Cost
>
> | Step | Stage 1 | Stage 2 |
> |---|---|---|
> | Grant `(v, v + 1)` | 1 hop to home (pipelined with the batch) | same |
> | Slot | piggybacked on each participant's grant reply; one home append, batched | one keeper round per participant, in parallel |
> | Reads | `k` `NeedReads` rounds, 1 hop each, at `v − 1` | same |
> | Commit | 1 home append (Settle and shares) | wait for the Slot acks, then 1 keeper round at C |
> | Apply | async | async, 1 keeper round per participant |
> | Client latency | grant + `k` hops + 1 append ≈ today + 1 hop + `k` hops | grant + max(Slot, reads) + 1 keeper round |
> | Bystander (conflicting) | void, then re-grant after Apply: latency + 1 grant | same |
> | Bystander (non-conflicting writes) | none | none |
> | Readers at `≥ v` on P | wait until Apply ≈ the commit latency above | same |
> | Abort causes | write to a non-participant; write into a tainted hold; C fenced | same |
>
> At N = 1, P = {home}: no Slot, no Settle, no hold. This is today's record (§10, "one participant ⇒ one record").

### Status of the draft-1 lock defects under this protocol

| Defect | Draft-1 issue | Status | Why |
|---|---|---|---|
| ordering D1 | coordinator's own keys unlocked | **Closed** | C is a participant of itself. Its Slot holds `H_C` against its own later work (6.1, 6.4) |
| ordering D2 | phantoms on Range, Count, Receipt reads | **Closed** | T reads at `v − 1` (no phantom for T). Range holds plus taint close it for bystanders (6.1, 6.3 step 3, 6.4) |
| ordering D3 / minimal D2 | locks leak on coordinator death | **Closed** | Holds are tagged `epoch_C`, fenced after `q`, then voided (6.6) |
| ordering D4 | `deps` point at speculative batches | **Closed** | There is no `deps`. Effects are visible only after Apply, and readers at `≥ v` wait for Apply (6.3 step 6) |
| minimal D3 | `deps` lacks a foreign-epoch check | **Closed** | A Settle is accepted only from the Slot's `epoch_C`; replies only from granted epochs (6.6) |
| minimal D8 | lock waiters block the FIFO head | **Closed** | Conflicting work is voided and re-granted. Its version becomes a free hole (6.4) |
| minimal D9 | wound-wait after Submit contradicts a bound batch | **Closed** | No wound-wait. Waits follow the version order (6.5) |
| minimal D1 | exact-grant livelock | **Mitigated** | Two retries, then an all-shard grant (6.3 step 4) |
| minimal D4 | `meta_at` storms from holds | **Still applies, reduced** | Holds are per participant and live one C round. Readers at `≥ v` do wait, which is bounded |
| ordering D8 | frame seal binds the Lsn | **Still applies** | This is not a §6 matter. F2 fixes it (AAD binds `v`); the Logkeeper batch seal binding the Lsn is correct and stays |
| ordering D9 | a segment holds 2^30 records ≈ 18 min at 10^6 tx/s | **Still applies** | Independent of §6. Roll segments by count, and treat it as a Logkeeper limit to list in §12 |

---

## Part 2b. F1 audit: every position use, classified

Legend:
- **V**: logical (`Version`). **L**: physical (`Lsn`). **MIX**: both meanings in one field or one comparison.
  **SEAM**: a conversion through `LogCoordinates`.
- Severity: **S1** breaks at N > 1 or outside dense mode; **S2** unclear, so a wrong choice is likely; **S3** a rename
  only.

### The seam

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A1 | `tx/src/replay.rs:29-39` `LogCoordinates::{position, lsn}` | SEAM | S1 | This is the identity today, and it is the right place for the split. Replace with `StreamMap` (`fn version(Lsn) -> Version` from the frame's `v` delta (F2), and `fn lsn(Version) -> Option<Lsn>` from a per-stream index). It returns `None` for a hole or another shard's version. Every call below must handle `None` |
| A2 | `writer/src/multi.rs:215-226` `frame`/`took`: the version is taken from `self.next` (Lsn) | MIX | S1 | The version comes from the sequencer grant, not the next Lsn. Replace with "`Frame::at(grant.v)` / `Frame::timed(grant.v)`; `took` advances the grant cursor; Lsn allocation stays in `Authority.next`" |
| A3 | `writer/src/multi/pipeline.rs:563` `Authority.next: Lsn`, and `:1923` `writer.next = next(head).max(next(lsn(decided_through)))` | MIX | S1 | This mixes a decided **version** (`decided_through`) into the next **Lsn**. Split it into `Sequencer.next: Version` (home) and `Authority.next: Lsn`. At `:1923`, recompute only the Lsn from `head`; the sequencer resumes from the lease or the dense rule (FD2) |
| A4 | Seam calls that are correct once A1 returns `Option` | SEAM | S3 | `writer/src/multi.rs:517`; `multi/suspension.rs:153,188,197-198,233`; `obligations.rs:16`; `reclaim.rs:135`; `store_hold.rs:216`; `erase_port.rs:55`; `funded.rs:140,160`; `park.rs:69`; `seat.rs:281`; `fork.rs:343,362`; `timed_store.rs:109,133,167`; `adapter_submit.rs:87`; `pipeline.rs:1180,1294,1661,1677-1678,1733,1779,1887-1895,1930,2203-2218,2446` |

### Records and formats

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A5 | `format/src/db_log.rs:67-71` `Settle{tx_lsn}`, `Refuse{tx_lsn}`; `writer/src/multi.rs:626-627`; `tx/src/replay.rs:748,789` (compares `tx_lsn` with `hi.tx_id`) | MIX | S1 | The field names the transaction it settles, which is an identity: **V**. Rename it to `tx: Version`, and the wire field stays `uint64`. `replay.rs:789` then compares versions directly |
| A6 | `format/src/db_log.rs:159` `FlushCut{tx_lsn}` | MIX | S1 | The doc says "froze the live rows through the transaction at `tx_lsn`", so it is a live-index key: **V**. Rename it to `through_tx: Version`. The record's own Lsn is the physical cut |
| A7 | `types/src/kernel.rs:270` `RootPublish.through`; `fold/src/pages/pages/tables.rs:171` and `fold/src/install.rs:72` `image_complete` (`last_write ≤ flushed ≤ through`); `fold/src/select.rs:6-9` `PublishPosition.through` | MIX | S1 | It is compared with `last_write`/`flushed` (V) and also used as the root's name and replay start (L). Add `frontier: Version` to `RootPublish` (= `through` in dense mode). `image_complete` uses `frontier`; `root_key`, trim and replay use `through` (FD4) |
| A8 | `types/src/kernel.rs:287-298` `Publication{base, tail, drop_markers_below, absorbs_erase}` | MIX | S2 | `base` is **L** (the catalog position the job was planned at; compared with `admitted`/`removed` at `fold/src/pages/publish.rs:237`, `pages.rs:482`). `tail`, `drop_markers_below` and `absorbs_erase` are **V**. Type them separately: `base: Lsn`, `tail: Option<(Version, Version)>`, `drop_markers_below: Option<Version>`, `absorbs_erase: Option<Version>` |
| A9 | `format/src/db_log.rs:121-135` `Restored{position, at}`; `fold/src/meta/fold_meta/restore.rs:30-35`; `writer/src/multi/restore.rs:445,562` | MIX (labeled) | S2 | `position` = the batch restored to, **V**. `at` = the head's root, **L**. `through` (restore.rs:34) = root coverage → `frontier`. Type each field. `restore.rs:562` `next(Lsn(basis))` must go through the seam |
| A10 | `fold/src/meta/fold_meta.rs:409-413` `ForkCap{at, position}`; `format` `Fork{at}`, `Forked{at}` (`db_log.rs:86-103`); `writer/src/multi/fork.rs:126`, `writer/src/domain.rs:421` `Lsn(fork.at)` | L / V | S3 | This split is already correct: `at` is **L** (the RootPublish), `position` is **V** (the cut). Type them |
| A11 | `format/src/db_log.rs:104-106` `ForkMaterialized{at}` | unclear | S2 | The doc says "a cap at or below `at`", and caps are cuts: **V**. Confirm against `fold_meta/fork_pins.rs:14` (`PinnedRoot.at`, "the position its RootPublish covers", **L**), which is a different thing under the same name |
| A12 | `format/src/db_log.rs:137-145` `EraseRecorded{at}`, `Punctured{erase}`; `fold/src/meta/fold_meta/source.rs:21-24` `EraseRef.position`; `fold/src/erase_mask/ledger.rs:7` `Erased.at`; `erasure/src/passes/erasure/plan.rs:58,73`; `format/src/publication.rs:427` `planned_before` | V (doc says L) | S2 | `EraseRef`'s doc says "the position of its record in the issuer's log". It is compared with transaction positions (`planned_before`) and with ledger entries. Define it as the erase transaction's **Version** in the issuer's line, and fix the doc |
| A13 | `format/src/db_log.rs:74-83` `StorePurgeFloor/Reclaim{keep_from}` | V | S3 | The doc already says "Store versions are transaction positions". Type it as `Version` |
| A14 | `format/src/db_log.rs:109-114` `HistoryPin{after}` | V | S3 | A feed cursor, so a version (§4) |
| A15 | `format/src/db_log/wire.rs:14` Record oneof; frame header | L | S2 | F2/F9: add the `v` delta and the place tag to the frame header, not to each record |

### Writer and append path

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A16 | `writer/src/multi/pipeline.rs:549` `Append.at: Lsn`; `:1101` `position = Lsn(write.at + 1)`; `:578-580` `witnessed_lower`; `:584-606` append with `admits_entry` at `:595`; `:665-666` `append_witnessed` | L | S3 | Correctly physical. `:1101` is Lsn arithmetic and stays |
| A17 | `writer/src/multi/pipeline.rs:2441-2450` `plan`: `at: coordinates.lsn(position)` | SEAM | S1 | With a grant, `position` is the version and `at` is the next free Lsn at append time, not a function of the version. Replace with "`at` assigned by `Authority` at append; `Entry` carries `v`" |
| A18 | `writer/src/multi/adapter_submit.rs:109` `exact_seal`: `Lsn(position)`; `writer/src/multi/cut_evidence.rs:29,67,72` `Lsn(position)`; `cell/src/agent.rs:1348` `read_kept_cut(.., Lsn(position))` | MIX (bypasses the seam) | S1 | The callers pass a receipt/basis **version** (`erasure/src/passes/adapter_erase.rs:137,207,241-246` pass `receipt.basis.position()`). Route them through `StreamMap::lsn`. RTDB reports an unavailable result for a hole or a foreign-shard version. The kept-cut objects must be keyed by version (they name a cut) |
| A19 | `writer/src/multi/flush.rs:161,176,205` `UploadedCut.through: u64` beside `through = Pos(frozen.hi().tx_id)` | MIX | S1 | Two different `through`s in one function. The local at `:205` is **V** (it feeds `flush_cut` and `TrieKey::l0`); `self.through` is the root's coverage. Rename them to `tx_through: Version` and `root_through: Lsn` (+ `frontier`) |
| A20 | `writer/src/multi/flush.rs:79-81` `Parked{through, publish_at}` | L / L | S3 | `through` becomes `frontier` (V) + `through` (L) per A7. `publish_at` is L |
| A21 | `writer/src/acknowledged.rs:5-10` `Cut.through`; `fold/src/ack.rs:7-14` `may_acknowledge(at, durable_through, ..)` | L vs V | S2 | `at` is the acknowledged transaction (V) and `durable_through` is a log position (L). Compare through the seam: `lsn(at) ≤ durable_through` |
| A22 | `writer/src/flush_cut.rs:143-185` batch rows `transaction: TxId(at)`; `writer/src/domain/jobs.rs:187` `tx_id: TxId(through)` | V / MIX | S2 | `flush_cut.rs` is V. `jobs.rs:187` makes a `TxId` from a root `through` ("The root position overflows"), so it must take `frontier` |
| A23 | `writer/src/multi/park.rs:139`, `flush.rs:279` segment `genesis.base − 1`; `suspension.rs:123` | L | S3 | Physical |
| A24 | `writer/src/multi/fork.rs:84-128, 259` filtered fork: `Lsn(state.floor + offset)` | L | S3 | Physical. The child's versions are inherited (V) and its own log starts dense |
| A25 | `writer/src/multi/pipeline.rs:2050-2061` `sample_ordering_clock` | time | S2 | Not a position, but the grant must carry this floor (FD7) |

### Transactions, resolve, time

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A26 | `tx/src/resolve.rs:29` `Resolved.at: Pos`; `:89` `tx_id(at: Pos)`; `resolve/src/resolver.rs:158,220,263,451`; `tx/src/tx_resolver.rs:173` | V | S3 | Correct. Rename `at: Pos` to `v: Version` |
| A27 | `tx/src/transact/pipeline.rs:58-71` `Frame{position, terminal}`; `:83, :103`; `tx/src/transact/state.rs:28,59,604`; `store_writer.rs:115`; `store_apply.rs:68,129`; `adapter_resolve.rs:248`; `publication.rs:129`; `tx/src/transact.rs:647` | V | S2 | All `position: u64` are transaction versions. Type them `Version`. A2 decides where they come from |
| A28 | `tx/src/transact/store_resolve.rs:329-333` `receipt_position = position + 1` for timed | V | S2 | Correct only if the grant reserved `v + 1` (FD7). Add the assertion "a timed frame's terminal is `grant.v + 1`" |
| A29 | `tx/src/transact/store_resolve.rs:~206-212` `StoreStamp{version: position}`; `:145-148` `last_reading` | V | S3 | Correct |
| A30 | `tx/src/transact/funding.rs:228-233` `original.position() >= position` | V | S3 | Correct: versions across shards compare on one line |
| A31 | `tx/src/transact/adapter_resolve.rs:153,191,193,230` `Pos(basis.position())` | V | S3 | Correct |
| A32 | `tx/src/log_entry.rs:66` `FrameKind::Terminal(original) → Lsn(original)`; `tx/src/log_entry.rs:108` `at: Lsn` | MIX | S1 | `original` names the timed transaction (V). Make it `FrameTime::Terminal(Version)`; the Lsn of the original is found through the seam |
| A33 | `tx/src/replay.rs:80-82` `Committed{floor, log_floor, head}: Lsn`; `:193,225,247,331,376,408,419` | L | S3 | Physical. A replay state also needs `frontier: Version` per stream, for completeness |
| A34 | `tx/src/replay.rs:842` `tables_through(TxId(root_publish.through))` | MIX | S1 | A root `through` used as a TxId. Use `root_publish.frontier` (A7) |
| A35 | `resolve/src/resolver/retention.rs:39-43` `collect_at(tx)`: `tx % 64 == 0` | V | S2 | With holes and sparse per-shard versions, a shard can skip every multiple of 64 for a long time. Replace with "collect every 64th transaction **appended by this stream** (a counter), or at a second boundary" (F10) |
| A36 | `format/src/decision_clock.rs:40,68-104` `through: TxId` | V | S3 | Correct |
| A37 | `tx/src/system_time.rs:26-31,108-138`; `cell/src/decide.rs:152-170, 325-332, ~405` | time | S2 | `assign` moves to the sequencer. `decide.rs` window checks read `t` from the grant. The `Guard::Version` `valid_at` default stays as is |

### Fold, catalog, live index

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A38 | `fold/src/head.rs:224-232` tail `(lo, hi)` as `TxId`, with the comment "Live positions are log positions" | V (assumes `V = L`) | S1 | The live index is keyed by version and the tail is a version range. Delete the comment and type `lo, hi: Version`. This is the F1 misclassification (FD8) |
| A39 | `fold/src/pages/pages.rs:490-492` `step(at)`: `root.at = at` (Lsn of the catalog event) | L | S2 | The catalog folds at record Lsns. Keep it L, and name it `folded_at: Lsn` |
| A40 | `fold/src/pages/pages.rs:514-530` `accepts_erase_position(root.at, at, erase)` → `fold/src/catalog/publish_step.rs:93` (`applying == erase`) | MIX | S1 | `at` (the Lsn the event is folded at) must equal `erase` (the erase transaction's position). That holds only in dense mode. Replace with `accepts_erase_position(catalog_folded: Lsn, applying: Lsn, erase: Version, erase_lsn: Lsn) = catalog_folded ≤ applying && applying == erase_lsn`, where `erase_lsn` comes from the seam. This is a Verus spec change, so queue it for Codex |
| A41 | `fold/src/pages/pages.rs:557-563` `TableFloor{through} > at` → `FloorBeyondCut` | MIX | S1 | `through` is a table floor (V) and `at` is a fold Lsn. Compare against the catalog's `frontier` instead |
| A42 | `fold/src/pages/pages/tables.rs:17-20` `Scalars{flushed, last_write, floor}`; `fold/src/pages/publish.rs:82-87` `TableCat`; `fold/src/install.rs:67-68`; `pages.rs:510-513` `BatchTouch{at}` | V | S2 | All versions. `BatchTouch.at` is the transaction's version, not the Lsn its event is folded at |
| A43 | `fold/src/pages/publish.rs:21-36` `Life{admitted, removed, first}` | L, L, V | S1 (merge) | `admitted`/`removed` are catalog Lsns and `first` is a row version. Producer-relative `admitted_in` breaks merge (FD6). Re-admit on merge |
| A44 | `fold/src/pages/pages.rs:62-106` page and root keys (`page_key`, `root_key`, `root_name`, `database_id`) | L + id | S2 | Keys must include the **shard catalog id** (derived from the database id and the shard) as well as `through: Lsn` (FD4) |
| A45 | `fold/src/pages/pages.rs:204-236` `FoldImage{intake_hw, history_floor}`; `fold/src/digest.rs:32` | V | S3 | Both versions. Add `frontier` |
| A46 | `fold/src/placed_roots.rs:58-59, 213-214, 494-495` `RootRef{through, last_masking}: Lsn` | L | S3 | Correct; add `frontier` (A7) |
| A47 | `fold/src/live/state.rs:837` `EventOrigin` block = `tx_id` | V | S3 | Correct. Event origins are versions, so they stay unique across shards |
| A48 | `fold/src/time_map.rs:~37-67` `batch_iid`, `batch_pos`, `receipt_id`; `fold/src/batch_times.rs:62-77` `batch_at` bisection | V | S2 | They are per shard (§4). The bisection must tolerate gaps: today it may assume consecutive positions. Check `batch_at`'s probe for `pos + 1` arithmetic |
| A49 | `fold/src/ready.rs:14-48` `expected_readiness(cut, head, ..)`: `head < cut ⇒ Regressed` | MIX | S1 | `cut` is a reader's version and `head` is the log head (L). Compare `stream.frontier(head)` with `cut`. This is a Verus spec |
| A50 | `fold/src/cursor.rs:14` `FrameIdentity.at`; `fold/src/cover.rs:19-20`; `fold/src/install.rs:27,92-93,109` | L | S3 | Physical (chain and evidence) |
| A51 | `fold/src/meta/fold_meta.rs:101` `RankedIndexDeclaration.position`; `:294` `ForkEdge.through`; `:367` `Pin.at`; `fold_meta/pins.rs:26` `HeldPin.at` | V, L, V, V | S2 | `ForkEdge.through` is the predecessor's root through (L); `cut_evidence.rs` compares it with a cut position (`inherited_through`, `writer/src/multi/cut_evidence.rs:~37`), which is MIX, S1. Use the predecessor root's `frontier` |
| A52 | `fold/src/meta/fold_meta/custody.rs:263` `revoked.position()` | V | S3 | Correct |

### Log and cell

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A53 | `log/src/db_log.rs:70-92, 178-196, 330-485` `Page{floor, head, records}`, `Conflict{head}`, `Trimmed{base}`, `Ended{size}`, `Held{head, last_masking}` | L | S3 | Physical; Logkeeper does not change |
| A54 | `log/src/db_log.rs:231-238` `Entry`; `:505-528` `protection.seal(lsn, time, kind, ..)`; `:683-690` `encode_entry` | L | S1 | The frame AAD binds `lsn`, but under F2 it must bind `(database, shard, v, t)`. This is ordering D8 and it still applies until F2 lands |
| A55 | `log/src/signed_time.rs:53` `FoldedWitness.through`; `log/src/head_feed.rs:105` | L | S3 | Physical |
| A56 | `log/src/restorable_floor.rs:10-12` `RestorableFloor.position`; `cell/src/head_evidence.rs:35` `Lsn(floor.position)`; `erasure/src/passes/collection.rs:482-484, 762`; `erasure/src/passes/collection/root_objects.rs:53` | unclear | S2 | It is the "inclusive restore boundary", but compared with `candidate.position` (an archive cut). Restore targets a batch, which is a version, while `head_evidence` treats it as an Lsn. Define it as `Version`, store an `Lsn` beside it for evidence, and fix the annex tag to `v2` |
| A57 | `cell/src/fresh.rs:33` `Answered.at: Lsn` | MIX | S1 | A read answers at a **version** (§4). Use `Answered{at: Version, fresh}` |
| A58 | `cell/src/lifecycle/terminal/order.rs:56-288` `Lsn(decision.expected.position)` | L | S2 | The terminal seal's expected log end is physical. Rename `expected.position` to `expected.end: Lsn` |
| A59 | `cell/src/lifecycle/fork.rs:177,294` `Lsn(cut.position)` | MIX | S1 | A fork cut is a version. Look it up through the seam, as in A18 |
| A60 | `cell/src/pool_watch.rs:63,96,112`; `cell/src/seal_history.rs:113,151,160`; `cell/src/lifecycle.rs:521,1008`; `cell/src/decide.rs:378-381` `MovedIn{end, last_masking}` | L | S3 | Physical |

### Erasure

| # | Site | Class | Sev | Finding and replacement |
|---|---|---|---|---|
| A61 | `erasure/src/passes/adapter_erase.rs:137,191,207,237-246` `receipt.basis.position()` → `adapter_frame_digest`, `exact_seal`, `erase_ledger::entry` | V → L | S1 | Same as A18. The ledger entry key is a V (fine), but the frame and seal lookups need the seam |
| A62 | `erasure/src/footprint.rs:415`, `erasure/src/passes/erasure/page_values.rs:395` `TrieKey::l0(through)`, `EventOrigin::at(.., Pos)` | V | S3 | L0 names and origins are versions. With per-shard catalogs, L0 names are unique per catalog id (A44) |
| A63 | `erasure/src/passes/erasure/audit.rs:124,386` `record.position`, `member.through` | V, MIX | S2 | `member.through` is a root coverage, so it must be `frontier` |

### Summary of the work list

- **S1 sites (fix with F1, before any N > 1 code):** A1–A3, A5–A7, A17–A19, A32, A34, A38, A40, A41, A43, A49, A51
  (`cut_evidence` inherited-through), A54, A57, A59, A61.
- **Verus specs touched (to Codex, PROOF-TASKS):** `accepts_erase_position` (A40), `expected_readiness` (A49),
  `may_acknowledge` (A21), `image_complete` (A7), `covers_cut` (unchanged, L-only).
- **Order:**
  1. introduce `Version`/`Lsn` types with the identity `StreamMap` (A1);
  2. split `RootPublish` into `frontier` and `through` (A7);
  3. rename the record fields (A5, A6, A8, A9);
  4. fix the comparisons (A38–A41, A49, A57);
  5. move allocation to the grant (A2, A3, A17).

  At step 5, the N = 1 test suite with the dense-mode assertion `version == lsn` must stay green.
