# Comparison: design-minimal against SHARD-v1 (coordinator draft 1)

Author: the minimality designer, 2026-12-05. Read: `SHARD-v1.md`, `REQUIREMENTS.md` and my own `design-minimal.md`. I did not read the other reviews.

**Verdict in one line.** The draft's **one log with one orderer** is the better foundation for N ≤ about 10 and for requirements 2, 6 and 7, feeds and fresh-read simplicity.
My **one log per shard, ordered by system time with a frontier ack** is the only one of the two that meets requirement 4's "well beyond one machine" without reopening Logkeeper, and it pays for that with a database-wide ack stall when a shard fails.
Recommendation: adopt the draft now. Fix its defects (§3). Keep my per-shard-log design as the candidate stage 2, in place of the draft's Logkeeper stripes.

## 1. Where the two designs agree

| Topic | Both designs |
|---|---|
| Logkeeper | No change in the first stage. Same head register, `Writer`, seals, reader rule, `Checkpoint` and `RootBasis`. |
| N = 1 | It is the base case: no `Layout`/`Handoff` record, an empty map, the grant or time rule reduces to `max(now, prev+1)`, no cross-shard path. Proved by refinement plus a differential replay test. |
| Shard key | The iid is `prefix(locality value)[..4] ‖ entity hash[..12]`, still 16 bytes. Ranges of iid prefixes are subtrees of the existing iid trie, so a split filters whole subtrees and copies nothing. This must be fixed now. |
| Data model | An optional per-table locality declaration. Co-location is by a table-independent prefix. Secondary indexes are local by default; a global index or unique constraint is placed by its value and is cross-shard to maintain. |
| Receipts | Keyed under the route or home key, so a retry finds them and they move with a split. |
| Single-shard transactions | Resolved as today (`resolve_rounds`, `pipeline.rs:1346`). Never abort. Wait only on a cross-shard lock or intent. |
| Cross-shard transactions | May abort. They hold locks or intents on foreign keys until the outcome is applied there. |
| Authority for ownership | A log record (draft: `Layout`; mine: `Handoff`). The map seen by routers is a hint, and a wrong guess is answered `WrongShard`/`Moved`. Crash safety comes from "the record is the only commit point". |
| Scale to zero | A parked database is today's. Draft: layout in the root, shrink on wake. Mine: merge to one shard before park. |
| Time | No safety clock. The clock only chooses values inside a monotone counter. |

## 2. Where they differ, and which is better

### 2.1 The deepest difference: one ordered log, or N logs ordered by time

| Criterion | Draft (one log, orderer) | Mine (N logs, `(t, shard)` order, frontier ack) | Better |
|---|---|---|---|
| **Req 2, strict serializability** | Free. T1's ack implies T1 is appended, so T2 is appended later. No extra mechanism. | Needs SH3: ack only once every shard's committed time `F_k ≥ t`, plus registration of the database maximum at installation. | **Draft.** It needs one law fewer, and the safety argument is the existing single-writer one. |
| **Req 3, N = 1 cost** | Zero runtime cost. But the whole write path is restructured even at N = 1: the orderer/resolver split, placeholders (`PosRef`/`TimeRef`), grants, per-part watermarks, and every time-decision site evaluated over a grant (§5 of the draft lists more than 25 sites). | Zero runtime cost. Fewer code paths change at N = 1: the time rule gains `observed`, the basis token becomes time-based, and the iid. The resolver keeps its own position and time. | **Mine** on reopened code. The draft wins on API stability, because client bases stay positions and mine changes `WireBasis` to time. |
| **Req 4, single-shard cost** | +1 LAN hop each way. No keeper round, no abort. | +frontier wait: about one gossip hop plus up to one batch interval of the slowest shard. Idle shards must beacon. | **Draft.** |
| **Req 4, ceiling** | Every byte passes through one orderer NIC and one keeper triple. At 1 KiB per transaction and 10^6/s: 8 Gb/s in, about 24 Gb/s out to 3 keepers, and each keeper fsyncs 1 GB/s. Draft Q1 adds a hard cap of 10^6 tx/s from µs-unique system time. Going beyond needs stage 2 stripes, which reopen the head, seals and reader rule. | Scales linearly in bytes, keepers and time: ties across shards are allowed, so there is no µs cap. Logkeeper is untouched at any N. | **Mine.** Req 4 explicitly asks for "well beyond one machine". The draft's stage 1 is one machine's NIC by construction. |
| **Req 6, split and merge** | One `Layout` append. P pauses for one append plus the filtered tail replay. No new logs, no new registers. | `Handoff` plus `Adopt` (2 keeper rounds), and creating and waking a new Logkeeper log (a `create` CAS, `K_S`, genesis), plus orphan-cleanup rules. | **Draft.** Fewer steps, one commit point, nothing to garbage-collect. |
| **Req 7, one shard fails** | Resolver failure: the orderer reassigns by `Layout` after about one detection interval. Other shards are unaffected, except cross-shard transactions locking it. Orderer failure is today's failover. | Other shards keep committing, but **every ack in the database waits ≤ `q` + seal** until the failed shard is fenced. | **Draft**, decisively. Requirement 7 says the failure "affects that shard". |
| **Fresh reads** | Today's rule on one segment, in one round. But a non-resolver reader must apply the whole log tail up to commit to answer any range, so reader bandwidth equals the database's total write bandwidth. | Single shard: today's rule on that shard's segment, and the reader applies only that shard's bytes. Multi-shard: a parallel query, then wait until each shard is final through τ. | **Draft for latency and simplicity; mine for reader scalability.** The draft can close the gap (§4, item 6). |
| **Change feeds** | One log order. `rtdb$batches` is global and position-ordered. Resumable as today. | N-way merge by `(t, shard)`, gated by the frontier. A cross-shard batch appears on every participant and must be deduplicated. Past positions need routing to the owner at τ. | **Draft**, clearly. |
| **Cross-shard application** | One batch at one position, carrying all writes. Each foreign shard applies its part after `Bound`. | Out-of-log-order effects at `t_X = max p_k` on each participant, plus a Settle per participant. | **Draft.** Mine changes the fold, flush and live index invariants (my weakest point 3). |
| **Global state** | DDL, custody and holds in the orderer's `FoldMeta`. Batches carry `meta_at`, and L-Gate refuses a stale one. | DDL is an all-shard two-phase commit. | **Draft.** It is cheaper and has no N-way prepare. But see defect D4. |
| **Undeclared tables** | Spread by entity hash. Correct, but most multi-row transactions become cross-shard and take locks at N > 1. | Stay on the root shard forever. Never cross-shard, never scaled. | **Mine** as the default. An application that declares nothing should not silently degrade into lock traffic. Spreading should be opt-in (`LOCALITY (id)`). |
| **History point** | The position, as today. | Time, plus a shard tie-break. | **Draft.** Positions are what Logkeeper proves. |

**Net.** The draft wins on requirements 2, 6 and 7, feeds, the stall and cross-shard simplicity. Mine wins on the requirement 4 ceiling, on reader scalability, on not reopening Logkeeper at any N, and narrowly on the amount of write path reopened at N = 1. Requirement 4's ceiling is the only requirement the draft does not meet in its first stage, and the draft says so (§10).

## 3. Soundness defects, as scenarios

### In the draft

| # | Rule | Scenario | Fix |
|---|---|---|---|
| D1 | **Grant (§5), L-Bind** | A hot key is updated every ~1 ms with a default "valid from now". The grant width W must exceed resolve latency × the global rate, so W spans the previous version's boundary. The decision is ambiguous, so the resolver asks for a narrower grant and finally an exact one. By the time the batch reaches the orderer, other shards have pushed `t_max` past it, so the orderer answers `Rebind`, and this repeats. **Livelock or unbounded latency on hot time-sensitive keys at N > 1.** It also breaks "single-shard transactions cost about what they cost today". | A decision that needs an exact grant is resolved **inside the orderer's serial section**, which is the N = 1 path for that one batch, so it cannot be raced. Bound the number of rebinds. |
| D2 | **L-Lock, coordinator failure** | Coordinator shard c takes shared and exclusive locks on f's keys during `Prepare`, then its resolver dies before `Submit`. Nothing says when f releases them. Single-shard transactions on f wait on those keys indefinitely: no abort, but no progress either. | Tag each lock with `(coordinator shard, epoch)`. f releases it when a `Layout` bumps that epoch, or after an unbound-timeout that the coordinator cannot outlive, because L-Gate refuses its stale epoch. |
| D3 | **L-Gate `deps`, failure of a foreign shard** | X reads f at f's speculative head (epoch e). f's resolver is replaced (`Layout`, epoch e+1). The new holder knows nothing of X's locks and binds a single-shard write to a key X read. X is then submitted with `deps = {f: frontier_f}`. If the gate checks only that those batches are appended, X binds with a stale read and **serializability is violated**. The draft says such transactions "abort", but it never says which check catches it. | `deps` carries `(shard, epoch, frontier)`, and L-Gate refuses X if any `f.epoch` is no longer current. State it in L-Gate as check (5). |
| D4 | **L-Gate check (2), `meta_at`** | `FoldMeta` holds holds, pins and the history window (§7). If every `HistoryPin` or feed hold is "meta-changing", a feed consumer renewing a hold each second refuses every in-flight batch of every shard each second, causing a re-resolve storm. | Classify as meta-changing only the records that a resolve can read: definitions, custody revocations, store fences. Pins and holds affect retention only. |
| D5 | **Per-part flush** | `RootPublish.through = min over shards of flushed`. An idle shard with one small unflushed write never reaches the bytes threshold, so the root's `through` stops. Then trim stops, keeper segments grow, and open must read the whole log tail from that minimum, which is all shards' bytes and far more than `U`. That breaks the "wake reads at most `U`" bound (bounded-writer design). | Force a per-part flush by age as well as bytes, with the lagging part forced first. Bound the tail at open by `N·U`, or by `U` if the forcing rule is strict. |
| D6 | **Per-part flush, root exactness** | The root at `through = min` names files of part s flushed to `hi_s > through`, so it is not exact at `through` (IDEAL root rule). A replay from `through` re-applies `(through, hi_s]` for part s unless it skips per part. A fork or restore at a cut in `(through, hi_s]` relies on the time cap to hide part s's newer versions. | State the root rule per part: exact at `flushed(table, part)`, with replay skipping per part. Prove it in the L-Serial model. |
| D7 | **Placeholders and the sealing layer (Q5)** | The resolver seals before the binding is known. If this is Logkeeper's `K_S` payload sealing, whose AAD binds `segment ‖ position` (SPEC §1), the resolver can't produce it, and a reseal or roll between `Submit` and append invalidates it. That contradicts "Logkeeper does not change". If it is RTDB's own frame protection, then its AAD cannot bind the position, and a payload replayed at another position is caught only by the chain. | Say explicitly that the resolver's sealing is RTDB's layer only, and that the orderer's `Writer::append` still does the `K_S` sealing, which costs AES on all bytes at the orderer. Bind `(shard, epoch, submit nonce)` in the resolver's AAD. |
| D8 | **Resolver head-of-line blocking** | A single-shard transaction waiting on an L-Lock sits in shard f's serial pipeline. If the pipeline is FIFO like today's, every later transaction on f waits behind it, even those on unlocked keys. | Park lock-waiters outside the FIFO. Per-shard FIFO (L-Gate check 4) applies to submitted batches, not to waiting ones. |
| D9 | **Wound-wait after Submit** | An older transaction wounds X after X was submitted. Aborting X now would contradict a `Bound` that is already in the log. | Wounding is allowed only before `Submit`. After it, the younger transaction waits. |
| D10 | **Reader bandwidth** | At 10^6 tx/s, any non-resolver node serving a fresh read must fetch and decrypt the whole log tail. One reader node cannot keep up, so fresh reads from "any node of the pool" degrade. | See §4, item 6. |

### In mine

| # | Rule | Scenario | Fix |
|---|---|---|---|
| M1 | **SH3 shard set** | Splits between non-root shards are recorded only in the giver's log, and the map is only a hint. Suppose the aggregator (the root) fails over and rebuilds from the hint, which misses a new shard s'. It then acks T at t without s'. s' has a slow clock and has observed nothing above t, so it assigns t' < t to a transaction T2 that started after T's ack. **Strict serializability is violated.** | The shard set must be authoritative: every `Handoff` also requires a CAS of the map by the root (or a record in the root's log) before the taker may register. That adds a step to every split. |
| M2 | **SH3 stall** | One shard's writer pauses. Every ack in the database waits up to `q` plus the seal. Requirement 7 is not met as worded. | Only a keeper-enforced time floor, which reopens K1. |
| M3 | **Registration dependency** | A shard's failover must register with the aggregator to learn the database maximum M. If the root is down at the same time, the shard cannot assign any time until the root returns. | Accept it: the database is stalled in that case anyway. |
| M4 | **Split orphan** | The giver s crashes before its `Handoff`. Its successor keeps the range, and the pre-woken s' waits for s's old segment to be fenced. If s is merely slow, s' holds a hot writer, keepers and a `K_S` indefinitely. | s' ends itself after a bounded wait, or s' is created only after the `Handoff`, which costs about 2 storage round trips of pause. |
| M5 | **Out-of-order cross-shard effects** | `Settle(t_X)` lands after local batches with times above `t_X`. A flush cut between them must exclude X while including those later batches, and every invariant keyed on "log order = time order" (live index, `rtdb$batches`, feeds) breaks. | This is real work. The draft's one-batch, one-position design avoids it entirely. |
| M6 | **Proofs across `Adopt`** | An inclusion proof for a record inherited through an `Adopt` edge is composed by RTDB, not verified by Logkeeper's fork rule. A bug in that composition goes unproved. | Add a Lean lemma, or move the edge into Logkeeper, which reopens it. |

## 4. Recommended merged design

1. **Adopt the draft's stage 1 as the foundation:** one log, one orderer holding the `Writer`, and resolvers by iid part. The `Layout` record is authority, and positions remain the history point. This meets requirements 2, 3, 5, 6, 7 and 8, feeds and fresh reads with the least mechanism.
2. **Fix D1–D9 in the draft's text now.** The ones that change laws:
   - L-Gate gains the epoch check on `deps` (D3);
   - locks carry the coordinator's epoch (D2);
   - "meta-changing" is narrowed (D4);
   - flush is forced per part by age, and roots are exact per part (D5, D6);
   - decisions needing an exact grant run in the orderer's serial section (D1).
3. **Adopt from mine:** undeclared tables default to **one default part, held by the orderer's own resolver**, not spread by entity hash. Spreading is opt-in through `LOCALITY (id)`. This keeps applications that have not declared out of the lock path, and it changes no format.
4. **Adopt from mine:** an explicit cross-shard time rule. A cross-shard transaction with a before-T or after-T condition uses the keeper witness of its one bound batch, which the draft already moves to the orderer. State that the conjunction over participants never arises, because there is one batch. This is a simplification the draft already earns; write it down.
5. **Adopt from mine:** "all global state is either a keyed row or a definition" as the classification rule for the scope framing (F4). It gives a test for every new record kind.
6. **Close the reader gap (D10):** serve fresh reads at N > 1 through the range's resolver, which holds that range's `LiveIndex`. The read is one keeper `query` for the commit target, then the resolver answers once it has applied through the target. Past reads stay at any node. Add a plaintext part tag in the frame header (fix now, a few bytes) so that a tailing reader can skip other parts' frames without decrypting them.
7. **Replace the draft's stage 2.** Instead of Logkeeper stripes (which reopen the head, seals and the reader rule), record my per-shard-log design as the stage-2 candidate. It needs zero Logkeeper changes at any N. Its price is the frontier ack (a ≤ `q` stall on shard failure) and out-of-order settlement. Decide between the two only when the measured orderer NIC ceiling is reached.
8. **Keep stage 2 open for both options at no N = 1 cost:**
   - make the payload position- and time-free now (the draft's F3 already does this);
   - do not let any new N = 1 format assume that system time is unique across the database (draft Q1: prefer one time per batch, with ties allowed across parts).
