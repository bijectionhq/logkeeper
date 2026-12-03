# Critique of the three unified proposals: soundness lens

2026-12-03. Design-pass critique. Not adopted. It reviews `proposal-minimal.md` (M), `proposal-operations.md` (O) and `proposal-verification.md` (V) in `docs/endgame/drafts/unified/`.

**Lens.** Safety and liveness. Each issue below is a scenario that breaks a stated invariant, or a law that is too weak for the composition that cites it.

**Paths.** `LK` is this repository. `RT` is `/Users/sachaichbiah/code/rtdb`. `SPEC` is `docs/endgame/SPEC.md`. `A3` and `A4` are annexes 3 and 4.

**Severity.** *Blocking*: an invariant breaks under reachable conditions, so the unified design must fix it before adoption. *Important*: a liveness hole or an unsupported law. *Minor*: a gap in wording, a missing bound or extra cost.

---

## 0. Summary

| # | Proposal | Severity | One line |
| --- | --- | --- | --- |
| C-SOUNDNESS-1 | M, O, V | Blocking | Keepers grant an unguarded claim without checking anything. `expect` is checked only after the seal, so concurrent activators fence each other and can fence a live holder |
| C-SOUNDNESS-2 | M, O, V | Blocking | Drop destroys every key generation of the incarnation, and M also deletes all of its objects. Fork children still read those files, so their data is lost |
| C-SOUNDNESS-3 | O (blocking), M (important) | Blocking | Key generations stored in a versioned bucket survive deletion, which breaks erasure. S3 versioning is set per bucket, so an "unversioned prefix" cannot exist |
| C-SOUNDNESS-4 | V | Important | T8 (erasure) cites L2 (write-once), and write-once says nothing about destruction |
| C-SOUNDNESS-5 | M, V | Blocking (M) | A create-only put means "at most one binding at a time", not "at most once ever". M's cleanup of name chains lets a stale create succeed and then be ignored by readers |
| C-SOUNDNESS-6 | M | Blocking | Under lazy genesis, an activator with a stale name cache can create the log of a dropped incarnation, which then accepts writes |
| C-SOUNDNESS-7 | M | Important | No policy finishes a crashed lifecycle operation. A half-done pool move loops, because `Unauthorized` maps to `Unavailable` |
| C-SOUNDNESS-8 | M, O, V (also in SPEC) | Important | A restore that crashes between `End(inc)` and the name CAS leaves the name on an ended incarnation, and no record says which incarnation should replace it |
| C-SOUNDNESS-9 | M | Important | A drain deletes the member row first, so a database the node still holds cannot be routed until the node yields it |
| C-SOUNDNESS-10 | M | Important | Each cold routing decision runs `observe` on the keepers. A fleet-wide cache flush becomes keeper load on the commit path |
| C-SOUNDNESS-11 | O | Important | Dormant tail: the forget invariant breaks; no one watches the window before the archive confirms; anyone with the prefix can write the slot; the slot can wedge on dead keepers |
| C-SOUNDNESS-12 | O | Important | The rule allowing two voters per zone during an outage stops `ack_after_archive` while two voters still share a zone |
| C-SOUNDNESS-13 | O | Important | The quarantine hint takes a database down indefinitely after a transient failure, and any node of the pool can set it |
| C-SOUNDNESS-14 | V | Important | L5 lets the reconciler `end`, `trim` and `claim`. "No new safety obligation" does not cover acts that cannot be undone |
| C-SOUNDNESS-15 | O, V (M partly) | Important | A tenure binds a key digest. A CA that rotates keys at renewal fences every holder at every renewal |
| C-SOUNDNESS-16 | M | Important | `data/<pool>/<inc>/` paths with fixed pool roles: after a pool move or a cross-pool fork, the new pool cannot read the files, so install fails |
| C-SOUNDNESS-17 | M | Minor | Merging `HolderActive` into `Retry` makes the router try more candidates, and each try costs a refused claim round at the keepers |
| C-SOUNDNESS-18 | M | Minor | Workers share the pool role that can delete. A buggy worker can delete objects that are still reachable |
| C-SOUNDNESS-19 | M | Minor | A cold read of a name LISTs its whole chain, so the cost grows with lifecycle history |
| C-SOUNDNESS-20 | V | Minor | T6 cites "P5 liveness", which contradicts T10. P5 mixes loops inside the holder with the cell reconciler |
| C-SOUNDNESS-21 | V, O | Minor | `A-table` must require one region and strongly consistent reads for lifecycle operations |
| C-SOUNDNESS-22 | M | Minor | A fork creates `names/<child>/0`, which fails or conflicts when the child name already has history |

---

## 1. Issues

### C-SOUNDNESS-1. Unguarded claims are not checked by keepers

- **Proposals.** M (§1.1 `Yield`, §4.2-4.4), O (§3.1 step 5, §4.3 wake step 4), V (§6.3 wake fallback). **Severity: blocking.**
- **Evidence.**
  - The keeper admits a `Writer` claim with `Guard::None` unconditionally. `spec_writer_guard(None, _) = true` inside `spec_guard_admits` (LK `src/stream/keeper/kernel.rs:344-355`).
  - `expect` is not a keeper condition. The claimer compares it with `cover` only after the seal has succeeded (RT `rust/crates/tenure/src/session_rules.rs:41-47`, `:84-100`; `session.rs:452-463`). On a mismatch it withdraws with `HandoffFenced`, but its higher epoch has already fenced the previous tenure.
  - SPEC states that "a claim against an active holder is refused" and that "takeovers are spaced by `q_W`" (SPEC §10.1). That is true only for guarded claims. Today SPEC limits unguarded claims to the placer's serialized wake and move paths (SPEC §7.4, §8). All three proposals remove that serialization.
- **Scenario (wake storm).**
  1. A parked database `d` with a log-held `Release` at `r` receives bursts on many ingress nodes.
  2. Their member caches differ (M lists members from S3; O and V read cached `member#` rows). So two candidates, `c1` and `c2`, each observe `released at r`.
  3. `c1` claims unguarded at `e+1`, installs, appends, and acknowledges writes.
  4. `c2` claims unguarded at `e+2`. The seal fences `c1`. Then `cover > r`, so `c2` withdraws with `HandoffFenced` and does not release.
  5. Now the newest tenure is a withdrawn writer tenure. The next activator must claim guarded and wait `q_W`.

  **Result:** a wake storm turns into fencing, a `Fenced` for clients that were already served, and a `q_W` outage. The same pattern repeats whenever candidates diverge.
- **Second consequence.** `c1` was displaced without `q_W` of quiet. It was serving Λ-dependent reads, and A2/A4 rely on `q_W ≥ Λ/(1−ρ)` to close a displaced predecessor's view (`00-guarantees.md:449`, G16.5). An unguarded claim against a live holder skips that premise.
- **Security consequence.** A compromised pool node can fence any holder of its pool at any rate. The SPEC §10.1 blast-radius sentence is false as written.
- **Fix (one rule, and it simplifies P1).** Make release a keeper-visible tenure state and remove `Guard::None` as a separate mode:
  - `release(epoch)` commits at a quorum and marks the tenure released at each keeper;
  - a claim is admitted iff the current tenure is released, or the keeper has seen `q_W` of quiet;
  - a second claimer after a winner finds an active tenure, gets `Active`, and the router sends it back to the winner.

  This is M's Q3, made mandatory. It also answers O's Q1. The `Release` record already exists in the log (RT `rust/crates/types/src/kernel.rs:270-274`, `:295`) and `plan` already reads it (RT `tenure/src/policy.rs:24-29`). However, `Head` does not carry it (RT `tenure/src/port.rs:36-42`), and the keeper does not use it. **Liveness caveat:** a promise quorum may include a keeper that missed the release. The seal's fetch of the tail must count a committed release it learns of, or the claim must retry on another quorum.

### C-SOUNDNESS-2. Drop destroys keys and files that fork children still use

- **Proposals.** M §4.6 step 4 (P4 `destroy` of every generation of `inc`, then delete everything under `data/<pool>/<inc>/`). O §4.9 step 4 (it honours descendant ledgers for objects, but "deletes its key generations" without that check). V §6.7 step 4 ("crypto-shred the incarnation's key generations"). **Severity: blocking.**
- **Evidence.** Each file has its own data key, wrapped under the incarnation's current generation, with its key table in a catalog page (A3:451). A fork copies nothing: the child's genesis image is the parent's top page (SPEC §6.7). Release is by pull, from the child's `foreign_refs` (A3:408, FP-3, FP-4 at A3:598).
- **Scenario.**
  1. Fork `P → C`.
  2. `C` acknowledges writes and later compactions, but still references `P`'s files through its root.
  3. Drop `P`. Disposal destroys `P`'s generations, and M also deletes `P`'s files.
  4. `C`'s install or cold read finds files it cannot decrypt, or files that no longer exist. Data acknowledged in `C` up to the fork cut is lost.
- **Fix.** Disposal is the ordinary collector plan run under the final tenure:
  - a file is deleted only when it is unreachable from every live descendant's `foreign_refs` (FP-3, FP-4);
  - a key generation is destroyed only when no reachable file is wrapped under it, so the generation is part of the same reachability plan;
  - a parent with live children stays in a "disposing" state until pull release empties.

  M's "grant written before `End`" must be re-planned at disposal time, not computed before `End`.

### C-SOUNDNESS-3. Wrapped key generations survive in a versioned bucket

- **Proposals.** O §2 P2 and M7 ("wrapped key generations are create-only objects; erasure deletes them under a grant"). M §1.4 ("a dedicated unversioned, unreplicated prefix with no backup"). **Severity: blocking for O, important for M.**
- **Evidence.** The erasure inventory lists "files and noncurrent object versions" (SPEC §6.9), so the data bucket keeps versions. In a versioned bucket, a DELETE only adds a delete marker, and the wrapped generation stays readable as a noncurrent version. Anyone who can read that version, with `kms:Decrypt` on the pool key, can unwrap the destroyed generation. Versioning, replication, Object Lock and AWS Backup are all configured per bucket, so M's "unversioned prefix" cannot be built.
- **Fix.**
  - Use a dedicated key bucket per region that is unversioned, has no replication rule, no backup plan and no Object Lock. Forbid `PutBucketVersioning` and `PutBucketReplication` on it with an SCP.
  - Never write wrapped generations into the log, the archive or catalog pages: those hold only generation ids.
  - State the assumption `A-destroy`: a DELETE in an unversioned bucket leaves no readable copy.
  - Add a startup check that refuses to run if the key bucket is versioned.

### C-SOUNDNESS-4. V's T8 cites a law that does not imply erasure

- **Proposal.** V §2 P2 (L2 is write-once only) and §4 T8 ("premises: L2 (vault instance), the inventory"). **Severity: important.**
- **Evidence.** L2 says a name is never bound to two contents and is never bound again. It says nothing about the bytes being gone after `remove`. `Erase/Keys.lean:68` (`key_never_recreated`) is about re-creation, not destruction. T8's conclusion, "no copy under `k` is readable", needs a destruction premise.
- **Fix.** Adopt M's P4 Key primitive, with the law "after `destroy`, no stored copy exists". Alternatively, give the vault instance its own destruction law (`A-destroy`, C-SOUNDNESS-3). Either way, erasure needs a primitive whose law is destruction. P2 cannot be both "never mutated" and "destroyable".

### C-SOUNDNESS-5. Create-only does not mean "once over all time"

- **Proposals.** M §1.2 (its P2 law and the `names/` chain cleanup, which deletes "entries below the newest two"). V §2 L2 ("a removed name is never bound again"). **Severity: blocking for M, important for V.**
- **Evidence.** S3 `If-None-Match: *` checks whether the key exists now. After a DELETE, the same key can be created again.
- **Scenario (M).**
  1. Lifecycle actor `A` reads a chain whose head is `k−1`, `Dropped`, and stalls.
  2. The chain advances to `k+3`, and cleanup deletes `k`.
  3. `A` creates `names/n/<k> = Live{inc_A}`, which succeeds, and runs genesis.
  4. Readers take the highest seq, so `inc_A` is not the name's incarnation. But `A` reported "created", and `inc_A` has an un-`End`ed log that a stale cache can route to. SPEC §10.4's invariant breaks at the log level.
- **For V.** L2 is not a property of the backend. It holds only where names come from generators that never repeat: content digests, which are harmless when re-created with the same bytes, or ids containing an incarnation or epoch. T4's "never re-referenced" must rest on the holder's plan (`Reclaim/Safety.lean:76`), not on the store.
- **Fix.**
  - Restate the P2 law as: "at most one binding of a name at any time; the bytes of a binding never change". Separately, every name class must come from a generator that never repeats.
  - For name chains, never delete entries, and see C-SOUNDNESS-19 for keeping reads bounded. Otherwise, keep the name item on a CAS table (O and V), where a version check covers the stale writer.

### C-SOUNDNESS-6. Lazy genesis lets a dropped incarnation come back

- **Proposal.** M §4.5 ("If step 2 never ran, the first activator sees `NotFound` and runs it"). **Severity: blocking.**
- **Scenario.**
  1. Create commits `Live{inc}` and crashes before genesis.
  2. Drop moves the chain to `Dropping`, then `Dropped`. No log existed, so no `End` was appended. Then `Live{inc2}` is created.
  3. A router still caches `n → inc`, and an activator sees `NotFound` for `inc`'s log and creates it.
  4. `inc` now accepts and acknowledges writes that the name will never show. Two incarnations of `n` have logs without `End`. This is the failure OD-SP3 exists to prevent.
- **Fix.**
  - Genesis first, then the name CAS. An unbound genesis is unreachable, because routing goes through names and ids are never reused.
  - Activators never create logs. `NotFound` is answered as `Gone`.
  - Drop of an incarnation without a log is a no-op on P1, made safe by that ordering.

### C-SOUNDNESS-7. M has no lifecycle completion, and pool moves loop

- **Proposal.** M §4.10 (the policies are only `keepers`, `custody`, `deadline` and `hygiene`) and §4.4 (pool move). **Severity: important.**
- **Scenarios.**
  - **Crashed drop.** A drop crashes after `Dropping` and before `End`. The name stays `Dropping` forever, and a re-create is blocked. M has no policy that resumes it; O §5.1 priority 3 and V §6.7 step 3 do.
  - **Crashed pool move.** A pool move crashes after `extend` (new `writer_scope`) and before the name entry names the new pool.
    1. Routers send requests to old-pool nodes.
    2. Those nodes are refused at the keepers.
    3. LK maps `Unauthorized` to `Unavailable` (`src/stream/proposer/mod.rs:258-263`), not to a definite refusal, so the nodes answer neither `Gone{rescope}` nor anything else that ends the loop.
    4. Even with a definite refusal, re-reading the name chain returns the old pool.
- **Fix.**
  - Add a lifecycle-completion policy (O's priority 3).
  - Make the pool a value read from the log. Routing uses the name entry's pool as a hint, and the definite `Unauthorized` reply carries the `writer_scope` from the newest segment.
  - Change the refusal mapping as J16 requires.

### C-SOUNDNESS-8. A crashed restore loses track of the replacement incarnation

- **Proposals.** M §4.7, O §4.10, V §6.5. The same gap exists in SPEC §10.4. **Severity: important.**
- **Scenario.**
  1. Restore forks `inc'`, appends `End` to `inc`, and crashes before `Live(inc) → Live(inc')`.
  2. The name now points at an ended incarnation, and every request gets `Gone`.
  3. A completion policy cannot tell `inc'` apart from an ordinary fork child: both are `Fork` records in `inc`'s log. So the name stays unavailable until a human acts.
  4. Two concurrent restores leave an orphan, un-`End`ed `inc'`.
- **Fix.**
  - CAS the name to `Restoring{from: inc, to: inc'}` before `End(inc)`. Completion is then deterministic: `End(inc)`, then `Live(inc')`.
  - A competing restore or drop fails the CAS.
  - Completion appends `End` to orphan forks that never got bound.

### C-SOUNDNESS-9. A draining node cannot be routed to while it still holds databases

- **Proposal.** M §4.4 (drain step 1 deletes the node's own member row, then step 2 yields at a configured rate) together with C4 (the holder's address is resolved only through member rows). **Severity: important.**
- **Scenario.**
  1. A node holds 2,000 databases and gets `SIGTERM`. It deletes its member row.
  2. For every database it has not yet yielded, `observe` names a tenure key that has no address. The router sends `Activate` to the next rank candidate.
  3. That candidate claims guarded and is refused `Active`, because the holder is alive. The client sees `Retry` until that database is yielded.
  4. This lasts up to the whole drain. If ECS kills the node first, it becomes `q_W` on top.
- **Fix.**
  - Mark the row `draining` and keep its address, as O §4.5 does. Delete the row after the last yield.
  - Or, together with C-SOUNDNESS-10, let the holder publish its own address hint, ordered by epoch (O §2 P4).

### C-SOUNDNESS-10. Routing by `observe` puts routing load on the keepers

- **Proposal.** M C4 and §4.2 step 6 (any pool node computes `Redirect{holder}` from `observe(d).tenure_key`). **Severity: important (liveness and isolation of load).**
- **Scenario.**
  1. Every node routes (M T5), so a rolling deploy empties every router cache.
  2. Each cold connection costs at least one linearizable `observe` on a keeper quorum, which is a keeper round.
  3. A million-connection reconnect after a deploy or an NLB failover becomes a burst of keeper rounds. It competes with seals and appends in the keepers' fair queues, keyed by share key, so every tenant's commit latency rises.
  4. SPEC keeps routing reads on the route store, off the log tier (SPEC §9.1).
- **Fix.** Use a holder-written route hint (O P4 `route#`, conditional on epoch). Run `observe` only at the candidate, as part of the claim decision. Route by `rank` first, and let the ranked node answer `Redirect` from its own tenure knowledge. Keepers then see claim traffic, not routing traffic.

### C-SOUNDNESS-11. Problems with the dormant tail

- **Proposal.** O §4.3. **Severity: important** (O's Q2 already names this as the deciding question).
- **(a) Forget invariant.**
  - The forget rule requires the segment to be fully trimmed (SPEC §5.5).
  - A parked head is trimmed to `A₁`, so `(A₁, A₂]` is above the bound. Forgetting it makes the archive the only copy of records that are needed to install, not only to read history.
  - J6/T5 ("a forgotten segment lies below the older recovery root") is false for this segment.
  - **Fix:** park trims to `A₂`, after a third `Announce` or a flush with no data, so the parked segment is fully trimmed. Alternatively, restate T5 for the dormant terminal and prove that wake reads `(A₁, A₂]` from the archive.
- **(b) Unwatched window.**
  - Between the parked terminal committing and the archive confirming, the custodian is gone and the holder has dropped its resources (step 6).
  - If a majority of the head segment is lost in that window, nobody re-archives or extends, and the parked tail is lost.
  - **Fix:** the holder releases its resources only after the archive confirms the terminal's slice (`ack_after_archive` for the terminal).
- **(c) Who may write the slot.**
  - The slot is written by "the candidate" with S3 `put_if_absent`. Any principal with write access to the pool prefix can create it, including workers under a pool-wide session, and it can name any ensemble and any scopes.
  - Authority over the log's successor then sits outside the log, which breaks O's own R1.
  - **Fix:** successor keepers check `valid_next(parked terminal, genesis)`, with equal scopes and keepers in the cell roster, before they accept the first promise. Chain walkers reject an invalid slot. Only the node role may write the slot prefix.
- **(d) Wedged slot.**
  - If the keepers named in the slot fail before the successor commits any record, the slot can never be rewritten, because it is create-only, and the successor has no majority to extend from. Wake cannot complete.
  - **Fix:** give the slot a fallback. A successor with no committed entry may be superseded by `next@<pos>/<attempt+1>`, and chain walkers take the lowest attempt that has a committed entry. This needs a proof. If that is too much, keep the custodian, as O's own fallback says.
- **(e) Races on the slot.** Concurrent wakers on the slot reproduce C-SOUNDNESS-1 on the successor segment.

### C-SOUNDNESS-12. Two voters in one zone are acknowledged without the archive

- **Proposal.** O §6.3. **Severity: important.**
- **Scenario.**
  1. While a zone is out, the holder extends onto a second keeper in a surviving zone, so the ensemble is 2/1 across two zones.
  2. Under the rule, `ack_after_archive` stops once the extend commits.
  3. Losing the zone that holds two voters now loses the majority, and with it every acknowledged batch not yet archived. That is one failure, where OD-SP4 accepts only zone loss plus one more keeper.
- **Fix.**
  - Keep `ack_after_archive` while any voter set has two members in one zone.
  - Re-extend to 1/1/1 when the zone returns, as an obligation of the holder's own `due`.

### C-SOUNDNESS-13. The quarantine hint is not inert

- **Proposal.** O §6.4. **Severity: important.**
- **Scenarios.**
  - **Transient failure.** Two install failures caused by an S3 throttle, a KMS timeout or a memory refusal set `Quarantined`. The database then stays down until a human acts. That breaks "no step of normal operation needs a human" and EG4: the hint changes the answer from "serve" to "refuse indefinitely", not just the time it takes.
  - **Compromised node.** A compromised or buggy pool node can quarantine every database of its pool. It needs no claim to do so, so `q_W` spacing does not apply.
- **Fix.**
  - Quarantine only on a deterministic fold error, keyed by `(record position, record digest, binary version)`.
  - Only a node that holds the newest epoch may write it, using the epoch condition.
  - It expires on a TTL, and any node running a different binary version ignores it.

### C-SOUNDNESS-14. The reconciler's law permits acts that cannot be undone

- **Proposal.** V §2 P5 L5 (acts may include P1 `claim`, `extend`, `trim`, `end`). **Severity: important.**
- **Scenario.** A planning bug, or a stale observation, appends `end(inc)` on a live database.
  - T1, one writer, still holds. EG1's "no acknowledged write lost" also holds.
  - But the database is ended for good, the name's binding points at a dead log, and no theorem has been broken.
  - L5's "inherits safety from arbitrary callers" is true only because the safety theorems do not cover availability or destruction.
- **Fix.** Split L5's effect set:
  - **Reversible acts:** P4 CAS, `extend`, Steward claim, `Activate` requests that a node may refuse.
  - **Irreversible acts:** each needs a precondition read from authority. `end` requires the name to be `Dropping(inc)` or `Restoring{from: inc}`. P2 removal requires a `VerifiedGrant`. `destroy` requires the collector's plan.

  The reconciler must not make writer claims or `trim`. Add theorem T12: "an incarnation is ended only after a lifecycle CAS".

### C-SOUNDNESS-15. Certificate renewal can change the tenure key

- **Proposals.** V §10 item 6 and O Q6 (SPIRE or AWS Private CA), M P5. **Severity: important.**
- **Evidence.**
  - OD-SP1 binds the tenure to the claimer's key digest. Keepers accept writer requests only from that key (SPEC §5.2, §10.3).
  - Renewal happens at `T_cert/3`. SPIRE's workload API normally issues a new key pair with each SVID rotation. If renewal changes the key, every holder is fenced at every renewal, and every database on the node pays a re-claim.
  - M keys member rows by key digest, so a new key also orphans the node's member row.
- **Fix.**
  - Require the node key to stay the same for the life of the process. Renewal is a CSR over the same key, which AWS Private CA supports.
  - Or define a self-handoff at renewal: `release` to itself, then an unguarded claim under the new key, bounded by C-SOUNDNESS-1's keeper-checked release.
  - Key member rows by node id, not by key digest.

  Decide this before choosing a CA.

### C-SOUNDNESS-16. Pool-scoped object paths break pool moves and cross-pool forks

- **Proposal.** M §1.2 (`data/<pool>/<inc>/…`) and §3.4 (fixed ECS task role per pool, scoped to `data/<pool>/`). The tension exists in SPEC (§6.7 "a fork across pools is a fork followed by a pool move", §10.1 "STS sessions scoped to the pool's object prefix"). M makes it impossible to work around. **Severity: important.**
- **Scenario.**
  1. Pool move `A → B`. Files are create-only, so they keep their `data/A/…` names.
  2. A `B` node claims, then fails install with `AccessDenied` on the top page. Failover and wake cannot complete.
  3. A cross-pool fork child cannot read its parent's files for the same reason.
- **Fix.**
  - Key objects by incarnation only. Grant read by "storage domain", a set of pools that may share files.
  - Allow pool moves and cross-pool forks only within one storage domain.
  - Treat a move across storage domains as a copy, an admin operation whose cost is stated to grow with data size.

### C-SOUNDNESS-17. Merged verdicts amplify claim attempts

- **Proposal.** M §3.3 (`Retry{dimension}` replaces `HolderActive` and `Overloaded`; T1: "the router moves on in rank order"). **Severity: minor.**
- **Scenario.** On `HolderActive` the right action is to back off toward the live holder. If the router instead moves on, each further candidate runs a two-path check and a guarded claim. Each refused claim costs a promise round at the keepers, and a keeper that lags behind the holder may grant a partial promise. During a zone outage, a partial promise at one of the two remaining keepers fences the holder.
- **Fix.** Keep `HolderActive` distinct: back off, then retry the holder. Advance to the next candidate only on `Overloaded` or when the candidate is unreachable.

### C-SOUNDNESS-18. Workers get delete permission

- **Proposal.** M §3.4 ("Workers and nodes of a pool share one prefix policy"). **Severity: minor.**
- **Evidence.** A3:735 gives workers no `s3:DeleteObject`. Deletion is safe only through the holder's grant (SPEC §6.8). The store does not enforce that rule, so withholding delete from workers is the defence in depth.
- **Fix.** Use two task roles per pool, one for nodes and one for workers, and give the worker role no delete. This costs nothing at runtime.

### C-SOUNDNESS-19. A cold name read grows with lifecycle history

- **Proposal.** M §1.2 (`list(names/<name>/)`, then take the highest seq). **Severity: minor.**
- **Scenario.** A CI name is dropped and recreated 10⁵ times. A router that does not have the name cached LISTs 10⁵ keys to find the head. That is a cost that grows with history, not with configuration.
- **Fix.** Encode the sequence in descending order, `names/<name>/<MAX−seq>`, and LIST with `max-keys=1`. Chain entries then never need deleting, which also closes C-SOUNDNESS-5.

### C-SOUNDNESS-20. V's P5 mixes the holder agent with the cell reconciler

- **Proposal.** V §2 P5 (the instances include the tenure agent, the collector, the flush policy and the watchdog) and T6 (premise "P5 liveness"). **Severity: minor.**
- **Problem.**
  - T10 says serving and failover reference only P1, P2, P3 and P6.
  - The dependency table (V §7) says "P5 down: serving and failover continue".
  - If P5 includes the holder's own agent, "P5 down" cannot be stated.
- **Fix.** Give P5 two shells over one law: the holder agent, which is per holding and in-process, and the cell reconciler. Failover cites only the holder agent's liveness.

### C-SOUNDNESS-21. `A-table` is underspecified

- **Proposals.** V §2 P4 and T7, O T9. **Severity: minor.**
- **Problem.** T7 needs linearizable per-key compare-and-set. DynamoDB gives that for conditional writes in one region. A global table does not: its conflicts resolve as last writer wins. Reads are eventually consistent by default.
- **Fix.** `A-table` names a single-region table, conditional writes, and `ConsistentRead` for every lifecycle read. Routers may read eventually consistent.

### C-SOUNDNESS-22. Forks to a name with history

- **Proposal.** M §4.7 step 4 (`create names/<child>/0`). **Severity: minor.**
- **Fix.** Fork to a name is a create: read the head, then `create <seq+1>`, conditional on the head being absent or `Dropped`.

---

## 2. Laws versus the compositions that cite them

| Composition | Law cited | Sufficient? | Missing premise |
| --- | --- | --- | --- |
| Wake or handoff by unguarded claim (M, O, V) | P1 one tenure | **No** | A keeper-checked release (C-1) |
| Exactly one writer (T1) | P1 epoch fencing | Yes | — |
| GC removal (T4) | P1 tenure key + P3 plan + P2 | Yes for one incarnation. **No** for drop with forks | Reachability across descendants also covers key generations (C-2) |
| Erasure (T8, M §4.8, O §4.8) | P2 write-once or P2 delete | **No** | A destruction law and an unversioned key bucket (C-3, C-4) |
| One live incarnation per name (T7) | Table CAS + P1 `End` | Yes with CAS, if activators never create logs and the table is single-region | C-6, C-21 |
| The same, on an S3 chain (M) | P2 "created once" | **No**: the backend does not give it | No cleanup, or a CAS table (C-5) |
| Hints are inert (T2) | R1, R2, L5 | **No** in O | Quarantine (C-13); claim kind from a hint (C-1) |
| Reconciler is safe (L5) | Effect set | Safety yes; destruction **no** | Preconditions on irreversible acts (C-14) |
| Forget is safe (T5) with a dormant tail | Forget conjuncts | **No** | Full trim at park, or a restated T5 (C-11) |
| Zone plus one window (OD-SP4) | Three voters, one per zone | **No** under O §6.3 | `ack_after_archive` while two voters share a zone (C-12) |

---

## 3. Best ideas to keep

### From the minimality proposal (M)

1. **The claim kind is decided by the log, not by a placer.** `Yield` is today's `Release` entry (RT `types/src/kernel.rs:270`). Combined with C-SOUNDNESS-1's keeper-checked release, it deletes `Guard::None` as a separate mode, the placer's knowledge that "p left on purpose", and the stated limit at SPEC §8.
2. **Key is a primitive with a destruction law.** It is the only sound basis for erasure (C-4).
3. **Location is computed** as `rank(d, members)` for candidates. The standby needs no stored state. With O's holder-written hint, this deletes the route item's placer writes, `Prefer`, `Unprefer`, `Held` and the standby queue.
4. **Drain on `SIGTERM`**, with stragglers safe through the guard.
5. **CA hierarchy per `{cell, pool, role-class}`.** The pool and role come from the issuing CA, not from a field the requester sets. The renewal key must stay fixed (C-15).
6. **A per-policy token bucket inside one queue.**

### From the operations proposal (O)

1. **R4:** the request path uses only P1, P2, P3, P6 and cached P4 reads. Its rejection test (§6.1) should become a gate.
2. **One `activate` composition for wake and failover**, with the claim kind read from the log and a bounded number `k` of candidates.
3. **A holder-written route hint ordered by epoch.** It gives cheap routing without keeper reads (fixes C-10) and with no placer.
4. **A member row marked `draining`, not deleted** (fixes C-9).
5. **A lifecycle-completion policy** in the reconciler (fixes C-7, and C-8 with a `Restoring` state).
6. **The failure catalogue and the parked-fleet cost table.** The dormant tail is worth pursuing only after C-11 (a) to (d) are answered. Until then, keep the custodian as a reconciler policy.
7. **Poison-record awareness.** The fold's determinism makes one bad record walk the pool. The guard must be narrow and must expire (C-13).

### From the verification proposal (V)

1. **P4's law is only per-key CAS.** Inertness (T2) and one-live-incarnation (T7) are theorems, and T7 reuses `one_active_incarnation`. Keep names on a CAS table, not an S3 chain (C-5).
2. **L5 as the reconciler's whole law**, an effect set, with C-14's split between reversible and irreversible acts.
3. **Composition rules as `git grep` gates**, and theorems T1-T11 that cite only primitive laws. The table in §2 above is what those gates should catch.
4. **Time is not a primitive.** `stamp` is a P1 operation and `q_W` is keeper-local.
5. **Restate P2's law precisely:** at most one binding at a time, plus generators that never repeat (C-5). Move the grant rule into T4.
6. **Keep the router as a mode of the binary**, so the pool is resolved before any node is reached. This matters for dedicated pools (O Q4).

---

## 4. Recommended order for the unified design

1. Keeper-checked release (C-1). It is the single change most of the deletions depend on.
2. Disposal by reachability, covering key generations (C-2), and a key bucket that cannot hold versions (C-3, C-4).
3. Names on one CAS table, with genesis written before the name binding, `Restoring`, and lifecycle completion (C-5 to C-8).
4. Routing by a holder-written hint plus rank, with member rows marked draining (C-9, C-10).
5. Fix the key at renewal before choosing a CA (C-15).
6. The dormant tail only after C-11 is proven. Until then, the custodian is a reconciler policy.
