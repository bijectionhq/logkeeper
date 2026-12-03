# Red team, lens "break": adversarial executions against UNIFIED.md

2026-12-03. Reviewer of `drafts/unified/UNIFIED.md` (UNIFIED). Each finding gives a trace, the law or claim it violates, and the smallest fix. Paths: `LK` = `/Users/sachaichbiah/code/logkeeper`, `RT` = `/Users/sachaichbiah/code/rtdb`. UNIFIED line numbers refer to the file as of today.

Severity: **blocking** = data loss or a broken safety law in normal operation; **important** = a safety law broken under the stated compromise model, or a liveness claim in the down table that is false; **minor** = a narrow liveness or clarity gap.

## Summary

| Id | Severity | Area | One line |
| --- | --- | --- | --- |
| R-BREAK-1 | Blocking | Disposal (5.8, T4) | "Every **live** descendant" skips an ended but still-disposing child, so a grandchild's files and keys are destroyed |
| R-BREAK-2 | Important | Names (5.7, T7, R5) | The orphan check races a slow name CAS: create succeeds on an ended log. The orphan `end` also breaks R5's own precondition list |
| R-BREAK-3 | Important | Keys (P5) vs storage domains (P2) | KMS key and encryption context are per pool, objects are per domain: after a pool move or a cross-pool fork, the new pool cannot unwrap |
| R-BREAK-4 | Important | Steward (OD-SP11, P1) | A Custody tenure may `extend`, and the successor genesis carries a free `writer_scope`, `reader_scope` and `quiet_ms`. A compromised steward hands any parked database to any pool |
| R-BREAK-5 | Important | Route hint (P4, 5.14) | One compromised pool node writes `epoch = 2^63` and a far `quarantine.expires`. No honest holder can ever overwrite it; the database stays unwakeable after the node is revoked |
| R-BREAK-6 | Important | `activate` A6/A7 | `HolderActive` stops the candidate walk. With a stale route hint (table outage, failed A9) or an addressed release to another node, ingress loops on a dead "holder". Down table says F ✓ under table outage; it is not |
| R-BREAK-7 | Important | Release and Λ (P1, T9) | An ambiguous release (timeout after a quorum accepted it) lets the releaser resume Λ-dependent reads while the successor, granted at once, commits |
| R-BREAK-8 | Important | `rank` revision filter | A single canary on a new revision becomes the only eligible node of its pool. Every wake, failover and drain release in the pool lands on it |
| R-BREAK-9 | Minor | Interim rule (5.1) | Unguarded claim after `Release{to: me}` is check-then-act: a stale addressee fences a live successor |
| R-BREAK-10 | Minor | Admission A5 | The reserved failover share is applied before A6 knows whether the activation is a failover |
| R-BREAK-11 | Minor | Members (P4) | Rank eligibility by DynamoDB TTL deletion keeps dead nodes in `rank` for up to days |

---

## R-BREAK-1 (blocking). Disposal skips ended-but-disposing descendants

**Text.** 5.8 step 5: the disposer runs `plan_unreachable` over "the `foreign_refs` of every **live** descendant" (UNIFIED:414). T4 premise: "unreachable … from every live descendant's `foreign_refs`" (UNIFIED:217). The annex rule it replaces releases a `Fork` root only when the child's ledger shows `foreign_refs = ∅` **after the child's `End` and disposal plan** (`A3` `3-storage-engine.md:405-409`, FP-4 at `:598`).

**Trace.**
1. `P` has file `F`, wrapped under generation `kP`. Fork `P → C` at `s`. Fork `C → G` at `s'`, while `C` still reaches `F`. `G` reaches `F` through its genesis image.
2. `C` compacts and detaches from `F`. `C` keeps the durable root `Fork{G}` whose target contains `F` (`A3:398`, durable roots), so `foreign_refs(C) ∋ F`. Correct so far.
3. Drop `C`: `Live → Dropping → End(dispose) → Dropped`. `C`'s own disposal (5.8 step 6) stays *disposing*, because `G` still holds references. `C` is now ended, not live.
4. Drop `P`. Disposal of `P` reads the `foreign_refs` of every **live** descendant. `C` is not live. If the walk stops at ended nodes, it never reaches `G`; if it reads `G` directly, `G`'s `foreign_refs` are computed against `G`'s ancestors only when `G`'s collector names `P` as an ancestor, which the text does not require.
5. `F` is removed (P2) and `kP` destroyed (P5). `G` reads at any cut that reaches `F` fail. `G`'s data is lost.

**Violated.** T4 (removal is safe), EG6, and the annex's FP-3.

**Smallest fix.** Replace "live descendant" with "descendant whose ledger does not show `foreign_refs = ∅` after its `End` and disposal plan" in 5.8 step 5 and T4, exactly the annex condition. A child that has no published ledger yet counts with its genesis image as its references. The walk goes through ended descendants. Add the inc → C → G configuration to SS8 (`A3:692`).

## R-BREAK-2 (important). The orphan check ends a database that create has just bound

**Text.** Create is genesis → name CAS, with an orphan check at `now + T_bind` that ends `inc` "if `n` does not bind `inc`" (UNIFIED:390-394). R5 allows `end` only when the name is `Dropping(inc)` or `Restoring{from: inc}` (UNIFIED:203). R7 says every multi-step lifecycle operation writes its intent first (UNIFIED:205). Create writes no intent.

**Trace.**
1. Handler `L` arms `due#…#inc#orphan_check`, runs `genesis(inc)`, then stalls (GC pause, DynamoDB throttling, network partition) for longer than `T_bind`.
2. RT reconciler fires the check. A pool node reads `name#n` with `ConsistentRead`: absent. It runs `end(dispose)` on `inc`.
3. `L` resumes. `put_if(name#n: absent → Live(inc))` succeeds. Create returns success.
4. Every request: A6 sees `ended` → `Gone`. The name is `Live` on an ended log. `Live → anything` needs a drop; a re-create needs `absent | Dropped`. The tenant has an acknowledged, permanently dead database.

The same trace applies to fork-to-name (5.7 step 4). If an implementation arms the orphan check for a restore's `inc'` too (5.9 step 2 says "steps 1–3 and the genesis", ambiguous), the check sees `Restoring{to: inc'}`, which does not "bind" `inc'`, ends `inc'`; then step 3 ends `inc` with dispose, and R-BREAK-1's "live descendant" rule ignores the ended `inc'`: the whole database is destroyed.

**Violated.** R5 (the orphan `end` has no lifecycle precondition), R7, and the create contract. T7 holds vacuously (zero live incarnations), which shows T7 is too weak to catch this.

**Smallest fix.** Make create intent-first like every other lifecycle operation: `put_if(name#n: absent | Dropped → Creating(inc))` → `genesis(inc)` → `put_if(Creating(inc) → Live(inc))`. The orphan check runs `put_if(Creating(inc) → Dropped(inc))` and calls `end` only if that CAS succeeded. A name in any state that mentions `inc` (`Live`, `Creating`, `Restoring.to`, `Moving`) is "bound". R5's list then gains `Creating(inc)` after a successful abort CAS, and the orphan `end` obeys R5. C-SOUNDNESS-6 stays closed because activators still never create logs. Cost: one more state.

## R-BREAK-3 (important). Keys are per pool, objects are per domain

**Text.** P2: objects keyed by storage domain; pool moves and cross-pool forks allowed within a domain (UNIFIED:128). P5: "KMS (one key per pool, which wraps)"; `unwrap` is KMS `Decrypt` "with the pool in the encryption context" (UNIFIED:167, :170). The soundness critique fixed the object paths (C-SOUNDNESS-16) but not the key side.

**Trace (pool move).**
1. `inc` in pool A, generations `g1…gk` wrapped by KMS key `K_A` with context `pool = A`.
2. 5.12: `Moving{A, B}` → extend with `writer_scope = B` → release → `Live(inc, B)`.
3. The next wake on a pool B node: A8 `unwrap(g1)`. Pool B's task role has no grant on `K_A`, and the encryption context names A. KMS refuses. Install fails on every pool B node. Pool A nodes are refused `Unauthorized` by keepers. The database is unavailable with no path back except another move.

**Trace (cross-pool fork).** Child in pool B reads parent files wrapped under `K_A`: same refusal. Granting pool B on `K_A` instead breaks per-pool isolation for keys.

**Violated.** The availability of 5.12 and 5.7, and P5's interface as written.

**Smallest fix.** One KMS key per storage domain, with `{domain, inc}` as the encryption context. That matches limit 3 ("isolation is per storage domain for objects"). Alternative: the move rewraps each generation under `K_B` before the extend (cost bounded by the number of generations, not by data size).

## R-BREAK-4 (important). A Custody extend rewrites scopes and `q_W`

**Code.** The successor `Genesis` carries its own `writer_scope`, `reader_scope` and `params.quiet_ms` (LK `history/src/kernel/types.rs:116-136`). Claim admission reads the successor's scopes (`types.rs:185-198`). The only check on `params` I found is `quiet_ms ≥ QUIET_MIN_MS = 10 000` (`types.rs:18`, `history/src/kernel/authority.rs:516`). The custody law `custody_confined` (LK `verification/lean/Logkeeper/Kernel/Laws.lean:277-287`) restricts a Custody holder's **records**; links are admitted (`Kernel/Keeper.lean:204-208`, LK `src/stream/keeper/kernel.rs:807-811`). I found no rule that a Custody extend copies the predecessor's scopes. UNIFIED 5.11 makes the steward run `claim(Custody) → extend → release(None)` on every parked head after a keeper loss.

**Trace.**
1. Attacker compromises one steward process of the cell (role `steward`, cell-scoped by OD-SP11) and one node in any pool X of the cell.
2. For each parked database `d` in any pool: `claim(Custody)` is granted at once (the tenure is released). `extend(next_genesis{writer_scope = X, reader_scope = X, quiet_ms = 10 000})`. `release(None)`.
3. The pool X node claims `Writer` on `d` at once and reads and writes it.

**Violated.** OD-SP11's "denial of service, never a data write" (UNIFIED:565), limit 3 "per pool for claims" (UNIFIED:540), and the premise `q_W ≥ Λ/(1−ρ)` that 5.1 and T9 rely on, which nothing enforces at keepers. Any honest extend can also lower `quiet_ms` to the 10 s floor if a config is wrong.

**Smallest fix.** Two keeper checks at W8-14, inside the same reopening as OD-SP5: (a) an `Extend` link committed under a Custody tenure must copy `writer_scope`, `reader_scope`, `durability` and `params` from the predecessor, changing only `members`; (b) `q_W` is a cell constant checked at genesis and at every extend (`quiet_ms ≥ Q_cell`, with `Q_cell ≥ Λ/(1−ρ)` a deploy gate), not a value the extender picks. Writer extends that change `writer_scope` (pool moves) stay allowed.

## R-BREAK-5 (important). Route-hint poisoning outlives the compromise

**Text.** `route#<pool>#<inc>` is written under `epoch ≥ stored.epoch` (UNIFIED:157). IAM leading keys limit the writer to the pool, not to the holder or to a true epoch (UNIFIED:152). The quarantine field carries `expires`, written by the claimer, and same-version nodes refuse `Activate` until then (UNIFIED:473-474). "A wrong entry costs at most one TTL" (UNIFIED:476).

**Trace.**
1. Node N of pool A is compromised for one minute.
2. For each `inc` in pool A, N writes `route#A#inc = {epoch: 2^63, node: N, quarantine: {expires: year 3000, binary: current}}`. IAM allows it: leading key `route#A`.
3. N is revoked; its certificate expires.
4. Every later holder's A9 and park write fails `epoch ≥ stored`. Every same-version node refuses `Activate` for every database of pool A until the year 3000. Nodes on the next binary version ignore it, so the outage lasts until a deploy, and then the next poison write repeats it.

A compromised pool node could already deny service while its certificate lived. This makes the denial permanent and pool-wide after revocation, and nothing in normal operation repairs it.

**Violated.** T2's intent ("wrong hints cost time"), and the 5.14 bound.

**Smallest fix.** (a) Readers cap `quarantine.expires` at `now + quarantine_TTL_max`. (b) A6 already reads `head_lin`: a candidate that sees `route.epoch > head_lin.epoch` treats the item as forged and replaces it with `put_if(route == observed)`. Both are local, no new mechanism.

## R-BREAK-6 (important). `HolderActive` livelock on a stale or wrong hint

**Text.** A6: redirect only if the *hinted* holder is reachable; otherwise A7 claims. A7: `Active` → `HolderActive` → "back off and retry the holder, never the next candidate" (UNIFIED:318-319). A9's route write is best effort (UNIFIED:321). The down table claims failover ✓ while the table is down (UNIFIED:509).

**Trace A (table outage).**
1. Table down. Holder H1 of `d` (rank[0] in ingress I1's member cache) crashes.
2. Ingress I1's member cache has rank `[H1, C0, C1]`; C0 refuses `Overloaded` at A5, so C1 claims after `q_W` and becomes holder. A9 fails (table down).
3. Ingress I2 (same cache, or a cache refreshed after a zone loss so C1 ranks lower): hinted H1 unreachable → `Activate` C0. C0: A6 sees a writer tenure not released; hinted holder H1 unreachable → A7 claim → keepers refuse `Active` (C1 is live) → `HolderActive`.
4. I2 backs off and retries "the holder", which is H1, dead. Then A4 again to C0. Loop. Clients of `d` through I2 get no service until the table returns, although C1 serves.

**Trace B (drain release addressed to a node ingress does not try).** The draining holder releases `to = X` (its own `rank` successor) and exits. Ingress ranks with a different member view and activates Y. Y's claim is not admitted at once (release is to X) and not quiet → `Active` → `HolderActive` → retry the exited holder → loop until `q_W`, every drained database, every rolling deploy.

**Violated.** Down table row "Table" column F (UNIFIED:509), and the bound in 5.1 ("after a release the `q_W` term is zero").

**Smallest fix.** Let `head_lin` return the tenure holder's **node id** (taken from the certificate at claim, already in the tenure's identity; not the key, so C-MIGRATION-1's objection does not apply) and the release's addressee. A6 then redirects to the true holder or to the addressee. Keeper load is unchanged: A6 already calls `head_lin`.

## R-BREAK-7 (important). An ambiguous release reopens a closed view

**Text.** "A holder stops Λ-dependent reads before its release commits" (UNIFIED:108). A claim after a committed release is granted at once (UNIFIED:98), so the `q_W` spacing that normally closes a displaced holder's Λ view is gone. 5.5 allows a move to "not happen" if the holder is unreachable, and drains time out.

**Trace.**
1. Holder H sends `release(to = X)`. K1 and K2 accept it; both acknowledgements are lost. H times out.
2. If H's code treats a timed-out release as failed (the natural reading of "before its release commits": close on commit), H keeps or reopens its Λ view and answers Λ-dependent reads.
3. X claims at once on K1, K2 and commits new writes.
4. H answers Λ-dependent reads from a stale view for up to Λ. No `q_W` wait protects them.

**Violated.** T9 ("Λ-dependent reads stop … at release").

**Smallest fix.** State the rule as an order, not a time: the holder closes its Λ view and stops appends **before sending** the release, and an issued release is irrevocable. On an ambiguous outcome the holder may serve again only through a new `claim`. Add it as a lemma next to T9.

## R-BREAK-8 (important). The revision filter concentrates a pool on one canary

**Text.** `rank` takes "only members marked `Serving` and on the newest revision seen in the pool" (UNIFIED:140).

**Trace.**
1. ECS rolling deploy starts one task on revision v2 in a pool of 200 nodes.
2. Every ingress and every node that sees the v2 member item now ranks over one node. All wakes, all failovers and all drain releases (`release(to = rank successor)`) go to it. A5 refuses `Overloaded` after its budget; the walk has no other eligible candidate, so clients are refused after `k`.
3. If v2 is bad and ECS rolls back, the v2 member item keeps "newest revision" until it expires, so the filter keeps steering to failing nodes.

**Violated.** Limit 8 (placement is rendezvous plus admission) assumes many candidates; liveness of wake and failover during every deploy.

**Smallest fix.** Use the revision only as a tie-break weight, not a filter, or filter by a target revision published with the deployment and only once at least half the pool runs it. Keep `Draining` as the only hard filter.

## R-BREAK-9 (minor). Interim unguarded claim is check-then-act

**Code.** Before W8-14, keepers admit `Guard::None` unconditionally (LK `src/stream/keeper/kernel.rs:334-345`); `expect` is checked by the claimer after the seal (RT `rust/crates/tenure/src/session_rules.rs:41-47`, `policy.rs:25-47`).

**Trace.** Holder releases `to = X` at epoch e. X is slow. After `q_W`, Y claims with `Quiet{q_W}` (tenure quiet since the release), installs and commits at e+1. X, acting on its old observation, claims `Guard::None` at e+2 and fences Y at once. X's seal shows a cover past `expect`, so X returns `HandoffFenced` and does not serve. The database has no holder until `q_W` after X's promise; Y's in-flight commits fail as `Fenced`.

**Violated.** Availability only (5.1 interim rule claims to avoid fencing a live holder).

**Smallest fix.** In the interim, the addressee also claims with `Quiet{q_W}` unless it observed the release within the last `q_W/2` of its own monotonic clock. Or accept it as interim-only and say so.

## R-BREAK-10 (minor). The reserved failover share is applied too early

A5 runs admission "with a reserved failover share" before A6 reads `head_lin` (UNIFIED:317-318). At A5 the node cannot tell a failover from a wake. During a wake storm, failovers are refused from the wake share. **Fix:** classify after A6 (`released` ⇒ wake, otherwise failover), then admit; A6 is a read with no effect.

## R-BREAK-11 (minor). Member liveness by TTL deletion

`member#` has a TTL (UNIFIED:158). DynamoDB deletes expired items lazily, often days later. A crashed node stays in every `rank` until then, and `release(to = rank successor)` can address it. **Fix:** readers filter on an `expires_at` attribute against their own clock, as the landed directory already does (RT `rust/crates/directory/src/contract.rs:18`, `lease_expires_at_ms`). TTL is cleanup only.

---

## Areas checked with no finding

| Area | Why it holds |
| --- | --- |
| Claim admission vs release quorum | A claim needs a promise quorum; a release committed on a quorum intersects it in at least one keeper; a keeper that missed the release falls back to `q_W`. Safe |
| Keeper restart and `q_W` | Restart sets every stream's activity to now (LK `src/stream/keeper/sigma.rs:39-41`), so a restarted keeper cannot see false quiet |
| `q_W` floor at genesis | `quiet_ms ≥ QUIET_MIN_MS` is checked (LK `history/src/kernel/authority.rs:516`); the gap is only at extend and against Λ (R-BREAK-4) |
| Residual claim race (P1) | At most one promise per tenure per keeper; the loser costs durability margin and `q_W`, not safety. Named in UNIFIED |
| Honest route writes | `epoch ≥ stored` orders honest holders and custody; a stale old holder's background retry fails |
| Drop and End | `End` fences writers and readers; drop re-runs from `Dropping`; ConsistentRead before `end` |
| Writes accepted during restore or drop | Acknowledged writes before `End` are discarded by the operation's own meaning; no ack follows completion |
| Flush, trim, K = 2, archive, forget | Unchanged from SPEC; L2 discipline plus `trim_bound` |
| Pool move scopes and `Unauthorized` | Safe once J16 makes the refusal definite; only the key side breaks (R-BREAK-3) |
| Clock drift | Only `q_W` (keeper-local monotonic), Λ, `δ`, `stamp` decide anything; deadlines and quarantine expiry are liveness (but see R-BREAK-5 for writer-chosen expiry) |
| Custody vs wake race | One promise per tenure; the waker waits for the custody release or `q_W`. Liveness only |
| Compromised pool node destroying its pool's parked databases | Already accepted by SPEC (`SPEC:536-541`); UNIFIED makes it instant for released tenures, which is the same exposure |
