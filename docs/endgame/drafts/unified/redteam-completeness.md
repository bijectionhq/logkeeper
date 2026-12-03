# Red team: completeness and simplicity of UNIFIED.md

2026-12-03. Review of `drafts/unified/UNIFIED.md` (UNI). It changes nothing. `SPEC.md` governs.

**Lens.** For each capability of `SPEC.md` and the product (exact reads, forks, change feeds, erasure, admission and fairness, deploys, many tenants, idle cost, restore drills, signed time, Bijection interfaces), is there a composition of P1 to P6 in UNI? What complexity is left that a primitive could absorb? Is anything deferred actually needed? Is any primitive really two?

**Paths.** As in UNI §0. `A2`, `A3`, `A5` are the annexes. `RT` is `/Users/sachaichbiah/code/rtdb`. `LK` is `/Users/sachaichbiah/code/logkeeper`.

**Severities.** *Blocking*: a SPEC or product capability with no composition, or a composition that breaks a stated rule. *Important*: a gap that a lane would have to invent, or a hidden cost. *Minor*: wording, a count, or an optional simplification.

## Summary

| # | Finding | Severity |
| --- | --- | --- |
| 1 | The reclamation ledger is a mutable CAS object with no primitive | Blocking |
| 2 | GC roots for sessions, `Hold`s and pins are missing from T4 and `plan_unreachable`, so exact reads at old cuts on other nodes have no safety premise | Blocking |
| 3 | The change feed has no composition | Important |
| 4 | Point-in-time restore at an arbitrary cut has no composition | Important |
| 5 | Declared loss (salvage) has no name-lifecycle transition, and T7 does not cover an unsealable log | Important |
| 6 | Region scope is missing: the anchor journal's roster, the anchor set, and the extra managed services | Important |
| 7 | Pools and tenants have no lifecycle. The stated isolation remedy costs a copy that grows with data size | Important |
| 8 | The key bucket has no replica and no backup. SPEC's replica vault and the cross-region option are dropped without saying so | Important |
| 9 | Fork detach and inherited erasure have no trigger for parked children | Important |
| 10 | Archive retention after `End` is not composed | Important |
| 11 | Crashed lifecycle operations cannot be found without a table scan. Arm a `due#` item at the intent write instead | Important |
| 12 | Reading the share key from the name item at install breaks R1 and R4 | Important |
| 13 | Deploys: the revision filter herds wakes, rollback is undefined, and there is no format-version gate | Important |
| 14 | Keeper binary deploys have no decider | Important |
| 15 | Restore drills are dropped | Minor |
| 16 | `Moving` can be deleted. The name's `pool` can be a field repaired on `Gone{rescope}` | Minor |
| 17 | P1 is two primitives: the log and the signed-time oracle | Minor |
| 18 | Reconciler replicas ("2+") with no election need an idempotence argument for each act | Minor |
| 19 | The idle-cost claim and the managed-service count are overstated | Minor |
| 20 | Storage domains can be deferred | Minor |

Capability coverage at a glance:

| Capability | Composed in UNI? | Where, or what is missing |
| --- | --- | --- |
| Exact reads at a cut | Partly | T3 and 5.2. Reader sessions as GC roots are missing (R-COMPLETENESS-1, R-COMPLETENESS-2) |
| Forks | Yes, at the head | 5.7. Detach has no trigger (R-COMPLETENESS-9) |
| Point-in-time restore | No | R-COMPLETENESS-4 |
| Change feeds | No | R-COMPLETENESS-3 |
| Erasure | Yes for one database | 5.10. Fork inheritance and parked children are missing (R-COMPLETENESS-9). Key durability is unstated (R-COMPLETENESS-8) |
| Admission and fairness | Yes | 4.5. The share-key source breaks R1 (R-COMPLETENESS-12) |
| Deploys | Nodes, yes; keepers, no | 5.5, 5.11 step 5 (R-COMPLETENESS-13, R-COMPLETENESS-14) |
| Many tenants | No | Pool lifecycle (R-COMPLETENESS-7) |
| Idle cost | Partly | Limit 2. Archive leftovers (R-COMPLETENESS-10). Claim overstated (R-COMPLETENESS-19) |
| Restore drills | No | R-COMPLETENESS-15 |
| Signed time | Named only | P1 `stamp`. Region operations missing (R-COMPLETENESS-6, R-COMPLETENESS-17) |
| Bijection interfaces | Verdicts only | Feed cursors, pins, `Lineage` and tokens across restore are missing (R-COMPLETENESS-2, R-COMPLETENESS-3, R-COMPLETENESS-5) |

---

## R-COMPLETENESS-1. The reclamation ledger is a mutable CAS object with no primitive (blocking)

**Gap.**
- UNI lists "ledgers under `data/<domain>/<inc>/…`" as P2 instances (UNI:124).
- P2's law is "a binding's bytes never change", with `If-None-Match: *` only (UNI:118-119).
- R3 forbids "S3 conditional writes used as coordination" (UNI:201).
- But the ledger is read and written by compare-and-set on the provider revision. The code says so: "The caller authenticates the envelope and verifies its provider CAS revision" (RT `rust/crates/reclaim/src/image.rs:47-48`). It also says "The ledger adapter reads this from a committed CAS value" (RT `reclaim/src/state.rs:161`).
- The writers are many:
  - the holder writes grants and settlements;
  - readers, workers and caches write sessions (`A3:422`);
  - the child writes `foreign_refs` "in the same CAS as its grants" (`A3:405`).
- A3 also states that a compromised reader or worker "can CAS the ledger" (`A3:440-445`).

So the one mutable, multi-writer object in the storage engine fits no primitive. Either P2 has a second law, or R3 is broken, or GC, forks and reader sessions have no home.

**Failure scenario.** A lane implements P2 as specified, create-only. The R3 gate (`If-None-Match` only in the P2 writer module) passes. Then the ledger adapter cannot store sessions or `foreign_refs`. Either GC stops, or someone adds an `If-Match` path outside the gate and breaks R3 in silence.

**Fix (pick one and write it into UNI).**
- (a) **Ledger as a P4 key class** `ledger#<domain>#<inc>#<shard>`: a CAS register, IAM-scoped by domain. Sessions become TTL items. Cost: table writes scale with reader sessions.
- (b) **Ledger as a P1 concern.** Sessions and `foreign_refs` become records that the holder appends, which matches the existing `Hold` record (RT `rust/crates/types/src/kernel.rs:276-289`). Readers on other nodes send a request to the holder. Cost: holder traffic, and reads on other nodes depend on the holder being awake.
- (c) **Admit a CAS object as a declared P2 variant** with its own law ("linearizable per object, writers limited to the pool's roles"), and narrow R3 to name it.

(b) is the most consistent with "authority only in P1". (a) is the cheapest.

---

## R-COMPLETENESS-2. GC roots for sessions, holds and pins are missing (blocking)

**Gap.**
- UNI's T4 premise is "unreachable from every root at or above the trim bound and from every live descendant's `foreign_refs`" (UNI:217).
- P3's `plan_unreachable(catalog, ledger, foreign_refs)` takes no holds (UNI:134).
- The collector's roots are `Head`, `Recovery`, `Session` (readers, workers, caches), `Hold`, and `Fork` (`A3:419-424`). Bijection Gap 1 (long-lived pins) is closed only by `Hold` records and Bijection's pin registry (`A3:425-431`; `design-issues-2026-12-02.md:191-192`).
- The `Hold` record carries `Retention{names, cuts, from}` and `FeedCursor{…, until}` targets (RT `types/src/kernel.rs:276-289`).

**Failure scenario.**
- A reader on node B (one of the `read_fanout` servers) runs a `FOR SYSTEM_TIME AS OF c` scan over files under root `r`.
- The holder on node A compacts, and `r` drops below the trim bound.
- A plan that follows T4 as written marks `r`'s retired files unreachable and removes them.
- B's scan fails with `missing-object`. This breaks T3's "exact reads at a cut, from any node", or forces a refusal that SPEC's EG8 does not allow while the session is live.
- In the same way, a Bijection pin (`Hold{Retention}`) on an old cut is not protected.

**Fix.** Restate T4's premise as "unreachable from every GC root": head, recovery (K = 2), live sessions, `Hold`s, and descendants' `foreign_refs`. Add `holds` and `sessions` to `plan_unreachable`'s inputs. Name where sessions live (R-COMPLETENESS-1). Add Bijection pins to the Bijection-interface table.

---

## R-COMPLETENESS-3. The change feed has no composition (important)

**Gap.** UNI never mentions the change feed, cursors or `changes`.
- OD-ST5 serves the change feed below the trim floor from files (`A3:807`, README:739). It is what keeps the log tail-only (README J6, `:52`).
- `fold::changes` exists (RT `rust/crates/fold/src/changes.rs:58`), and so do its feed and long-poll wait (`fold/src/changes/feed.rs:402`).
- P3's interface lists `read_cut` but not `changes` (UNI:134).
- Nothing says who serves a feed, on which node, how a tailing cursor learns of new commits, or what a cursor pins.

**Failure scenario.**
- A Bijection consumer tails a parked database's feed.
- No route exists for "feed" sessions, so either the holder is woken and kept awake by the long poll (an idle-cost leak), or a reader node polls `P1 read` on keepers (keeper load that grows with subscribers).
- A consumer that lags below `historyFloor` gets no defined refusal in UNI.

**Fix.** Add a composition:
- **Serve:** P3 `changes` over P2 pages and `rtdb$batches` for positions at or below the newest `Announce`. Above it, use the P1 slice (CF-1, `A3:609`).
- **Where:** any node of the pool. Tailing at the head uses `head_lin` polling with backoff, or the holder's push when the database is awake. A feed never wakes a parked database by itself; only a write does.
- **Pins:** under OD-ST5, a cursor pins nothing in P1, and the floor is `historyFloor`. State that `Hold{FeedCursor}` is retired, or name it as a GC root (R-COMPLETENESS-2).
- **Refusal:** a typed `historyFloor` refusal.

---

## R-COMPLETENESS-4. Point-in-time restore at an arbitrary cut has no composition (important)

**Gap.**
- UNI's restore is "Fork `inc → inc'` at `s`" with `Restoring{from, to, cut}` (UNI:423-424). Its fork step is "The holder ensures an `Announce` at `s`" (UNI:400).
- A flush can produce an `Announce` only at the head. For `s` below the newest `Announce`, no flush can create one.
- A3 rejects forks at arbitrary old cuts: "no guarantee forces forks at arbitrary old cuts. Bijection branches fork at the head" (`A3:99`, S9; L20).
- Archive `records` are deleted once they are wholly below the log floor (`A2:272`), so the slice `(A.through, s]` is not kept for replay either.
- SPEC has the same hole (`SPEC:579-582` relies on `SPEC:335`). UNI makes it bigger by adding a `Restoring{cut}` state that promises arbitrary cuts.

**Failure scenario.** An operator restores a database to "yesterday 14:03". There is no `Announce` at that position, and its log slice is gone. The `Restoring` state is written (step 1), and step 2 cannot complete. Completion re-runs forever, and requests by name are refused retryably the whole time (UNI:428).

**Fix.** Choose and state one of these:
- (a) **Restore only to retained roots.** `cut` must name an `Announce` at or above `historyFloor`, and the CAS in step 1 is conditional on that. This is an honest product limit, and the granularity is the flush interval.
- (b) **A fork root with an as-of filter.** The child's genesis is `(parent root, s)`, and `read_cut` applies `s` through the historical files. That is A3's rejected `ForkRoot` (FK1–FK4) and needs a decision.
- (c) **Replay from the archive.** Keep archive records for a retention window, and replay `(A.through, s]` into the child's first segment. The cost is bounded by one flush interval. This changes A2's collection rule.

---

## R-COMPLETENESS-5. Declared loss has no lifecycle transition (important)

**Gap.**
- When a segment loses its majority before archive or extend (limit 4, UNI:541; 6.2 row 2), recovery is declared-loss salvage (LK `Attest/Salvage.lean:109`, cited at UNI:448).
- It produces a successor with a new `RtIncarnation` and a `Lineage` record (RT `types/src/kernel.rs:297-300`; `A2:70`, D10, BJR:49 XC7).
- UNI's name states (UNI:156) have no transition from `Live(inc)` to `Live(inc'')` for a salvage.
- T7 needs the old incarnation `End`ed (UNI:220), but a log with no majority cannot accept `End`. T7's word "reachable" is doing undeclared work.
- Bijection's tokens and cursors expire at the new incarnation (XC7). UNI does not say what clients see.

**Failure scenario.** Two keepers of a segment die in one zone event. The owner declares the loss. Salvage creates `inc''`. There is no CAS that rebinds the name, so ingress keeps resolving to `inc`, whose log cannot be sealed. The database is unavailable until someone writes the table by hand. That is a human step outside R7 and outside the gate.

**Fix.** Add a state `Salvaging{from: inc, to: inc'', evidence}` (or reuse `Restoring` with an `evidence` field), and a transition that does not need `End` on `inc`. Its precondition is the `Lineage` record in `inc''`'s genesis. Restate T7 as "at most one incarnation is un-`End`ed and not declared lost". List the salvage as an owner step (EG23, README:208).

---

## R-COMPLETENESS-6. Region scope is missing (important)

**Gap.**
- OD-SP4 keeps a five-voter region anchor journal (`SPEC:191`). Signed time comes from it and from data journals in the region's **anchor set** (`SPEC:654`; `A2:322`).
- UNI's LK reconciler is "2+ per cell" (UNI:487). The anchor journal's keepers (ASG, roster, replacement, custody) have no reconciler in region scope.
- The anchor set is configuration in SSM, `/logkeeper/<region>/anchors` (`A2:507`; README OS-12 (5)). It is trust input to every verifier, yet it is not a primitive and not in UNI's durable-state rule R2.
- Keepers also depend on Cloud Map for discovery, SSM for runtime limits, and SQS for ASG lifecycle hooks (`A2:507`). UNI's count of 4 managed services (UNI:68) leaves them out.
- The region CA and region issuance function appear only in passing (UNI:182).

**Failure scenario.**
- An anchor-journal keeper dies. Nothing in UNI enrolls its replacement or extends the journal.
- After a second loss, `stamp` has no verified ensemble and refuses (EG20.3). Bijection's timed originals stop region-wide.
- Separately, a bad write to the SSM anchor set makes verifiers accept a wrong ensemble, and no gate or law in UNI covers it.

**Fix.**
- Add a region-scope LK reconciler (`roster` and `custody`) for the anchor journal, and put it in the component table and the down table.
- Make the anchor set either a P1 record on the anchor journal (an authority with history) or a named assumption `A-anchor` with an owner step.
- Count SSM, Cloud Map, SQS, ECS and ASG as dependencies, with their down-table rows.

---

## R-COMPLETENESS-7. Pools and tenants have no lifecycle (important)

**Gap.**
- Dedicated pools are the stated isolation remedy (UNI limit 3, UNI:540; `SPEC:540`).
- A pool in UNI needs all of these:
  - an ECS service with node and worker task roles (OD-SP14);
  - one KMS key per pool (UNI:170);
  - IAM leading-key conditions for P4 (UNI:152);
  - a storage domain (UNI:128);
  - a `writer_scope` value admitted by keepers.
- None of this is composed: there is no create-pool, delete-pool or assign-tenant operation. EG23 lists only new cells as a human step (README:208).
- Moving a tenant into a new dedicated pool means, by default, a new domain. So it is a copy "whose cost grows with data size" (UNI:128, limit 11). The prescribed remedy therefore breaks the invariant "bounded by configuration, never by data", and it is an admin operation.
- There is no tenant entity at all. The share key lives on each name (UNI:156), so a tenant with 10,000 databases has 10,000 copies of its share key and no per-tenant quota.

**Failure scenario.** A customer asks for isolation. An operator must hand-provision IAM, KMS and ECS, then copy every database byte by byte across domains. The databases are unavailable or dual-written during the copy, and nothing in UNI sequences it.

**Fix.**
- State pool creation as an owner step (infrastructure-as-code), next to "new cell", or compose it.
- Make the default **one domain per cell**, not per pool, so a move into a dedicated pool is an `extend` with a new `writer_scope` (UNI 5.12) at constant cost. Tenants that need storage isolation choose a dedicated domain at creation and accept that a later move is a copy.
- Add a `tenant#` key class (share key, quotas), and have names reference it.

---

## R-COMPLETENESS-8. Key durability and disaster recovery are dropped without saying so (important)

**Gap.**
- P5 requires a key bucket that is "unversioned, no replication, no backup plan" (UNI:170).
- SPEC's inventory includes "a replica vault, which applies `destroy` before the receipt is issued" (`SPEC:366`).
- A5 chose cross-region recovery, replicating "data, archive **and vault**", because "a ciphertext replica recovers nothing without the key vault" (`A5:83`, OD-SC11; `A5:336`, OS-SC11).
- UNI's P5 failure row covers outages only. It does not cover a wrongful `destroy` or the loss of the bucket.
- The data bucket is versioned (README:743, OD-ST9) precisely so that a wrongful delete can be recovered. That protection is void once the key is gone.

**Failure scenario.**
- A bug in disposal's plan (5.8 step 5) destroys a generation that a live descendant still reaches. Every file under it becomes permanently unreadable, and versioning does not help.
- Or a regional event loses the key bucket, and the replicated data buckets in another region cannot be decrypted.

**Fix.**
- State the trade-off in P5: keys are the single irreversible store.
- Either keep an erasure-aware replica (a second key bucket in another region, with `destroy` applied to both before the receipt, as `SPEC:366` had), or record "no cross-region recovery" as a stated limit and decide OD-SC11 again.
- Add a destroy-delay window (a `due#` item, with the destroy applied at `δ_e`) so that a plan bug can be caught before it becomes irreversible, within the erasure deadline.

---

## R-COMPLETENESS-9. Fork detach and inherited erasure have no trigger for parked children (important)

**Gap.**
- Detach "is policy": a child compaction rewrites ancestor-owned inputs (`A3:414`).
- Disposal of a dropped parent waits "until its children detach" (UNI OD-SP15 trade-off, UNI:569; 5.8 step 6).
- The parent's erasure destroys generation `g` only "once no reachable file, including descendants' `foreign_refs`, is wrapped under it" (UNI:435).
- A parked child runs nothing (EG14, UNI:379), so it never compacts, never detaches, and never rewrites the parent's erased files (SS8, "a parent ERASE is inherited", `A3:692`).

**Failure scenario.**
- Fork `P` to `C`. `C` parks for a year.
- An `ERASE` lands on `P`. `P`'s compaction rewrites its own files, but `g` stays reachable through `C`'s `foreign_refs`.
- The erasure receipt for `P` never issues, and `δ_e` is missed with no actor to blame.
- Also, a dropped `P` keeps its whole footprint for as long as `C` lives.

**Fix.**
- At fork, arm `due#…#<child>#detach` with a policy deadline.
- When `P` appends `ERASE`, arm `due#…#<child>#erase_pull` for each live child. The `Fork` records are in `P`'s ledger or catalog, so the child set is known.
- The RT reconciler's `deadlines` class then wakes the child, which compacts away the ancestor inputs.
- This is one composition (P4 `due#` → `activate` → P3 `merge_step`) and needs no new mechanism. State the bound: an erasure receipt with forks needs at most `δ_e` plus one child wake per descendant, so the fork fan-out limit ("forks and fork scope", `SPEC:604`) is also an erasure bound.

---

## R-COMPLETENESS-10. Archive retention after `End` is not composed (important)

**Gap.**
- Disposal (5.8) removes objects under `data/<domain>/<inc>`.
- The archive bucket also holds, per incarnation:
  - `leaves` and `hints`, which grow by one digest per record while the incarnation lives;
  - `records` above the floor at the time of `End`.
- These are collectable "once all its streams are `End`ed and its name has passed RT's deletion or erasure horizon" (README:198, EG13, CO-12; README:334).
- The archive collector holds its own `DeleteObject` role (README:826, OS-11).
- UNI does not say who runs that collector, under which grant (P2 deletion is "only by a current-tenure grant" in the coordinator's framing, and T4 covers data files only), or how it learns that the name horizon has passed. R5 forbids reconcilers from `remove`.

**Failure scenario.** A million databases are created and dropped. Their archive `leaves` and `hints` stay forever. Storage, and the `LIST` cost of hint walks for any id reused by mistake, grow with history. That breaks "idle databases cost only their bytes", because the bytes are kept even after drop.

**Fix.** Add disposal step 5b: the same pool node, after `Dropped` and past the horizon (a `due#` item armed at step 3), removes `archive/<…>/<inc>/*` with the keeper-role collector. Name this act in R5's list of irreversible acts and its precondition.

---

## R-COMPLETENESS-11. Crashed lifecycle operations cannot be found without a scan (important; also a simplification)

**Gap.**
- R7 says "completion re-runs from the recorded state" (UNI:205), and the RT reconciler's `lifecycle` class finishes crashed drops, restores and moves (UNI:417, :491).
- P4 has exactly one index, over due deadlines (UNI:146). There is no index over names in `Dropping`, `Restoring` or `Moving`.
- Finding them means scanning the name key class, which SPEC forbids in spirit ("Nothing scans the table", `SPEC:488`, EG4).
- Separately, create already arms a `due#…#orphan_check` item (UNI:391).

**Failure scenario.** A drop crashes after step 1. The name stays `Dropping(inc)`. The `lifecycle` class has no query that returns it, short of a full scan. A lane adds a GSI on `state`, which is a second index and a hot partition on `Live`, or adds a periodic scan.

**Fix and simplification.**
- Every intent write (R7) also creates `due#…#<inc>#lifecycle` at `now + T_lifecycle`, in the same handler. That is two writes, as create already does.
- The `deadlines` class fires it, and the handler re-runs from the name state, then deletes the item.
- The `lifecycle` class merges into `deadlines`, so the RT reconciler has one class.
- The orphan check becomes the same item with the same handler: "if the name does not bind `inc`, end it". `T_bind` and `T_lifecycle` become one timer.

---

## R-COMPLETENESS-12. Reading the share key from the name item at install breaks R1 and R4 (important)

**Gap.**
- 4.5 says "the share key is read from the name item at install" (UNI:297).
- R1 says that no write or read of an incarnation consults the name item, and it gates "no P4 client crate in … `fold`" (UNI:199).
- R4 allows only P4 *reads* on the request path, and 6.2 claims wake works for cached names during a table outage (UNI:509).
- A candidate in A8 is a node, not ingress. It has no cached name item unless ingress forwards one.
- `read_fanout` on the name item has the same question.

**Failure scenario.** During a table outage, ingress has `name#n` cached and sends `Activate`. The candidate's install needs the share key, cannot read the table, and either blocks (wake fails, against 6.2) or guesses a default (fairness silently wrong).

**Fix.** Put `share` (and `read_fanout`, if it is to be honoured by nodes) in the genesis parameters (P1). Changes go through an `extend` that the holder commits, or through an appended `Config` record. Install then reads it from P1 with no P4 dependency, and the name item keeps only `inc`, `state`, `pool`, `cell` and `lineage`.

---

## R-COMPLETENESS-13. Deploys: herding, rollback and format versions (important)

**Gap.**
- `rank` filters to members "on the newest revision seen in the pool" (UNI:140, 5.5).
- **Herding.** At the start of an ECS rolling deploy, one new-revision task exists. Every wake, failover and drain release in the pool then targets that one node. Its admission refuses (`Overloaded`), and ingress walks `k` candidates, all on the old revision and so filtered out.
- **Bad revision.** If the new revision crashes, the filter steers every database onto crashing nodes until the member TTL removes them.
- **Rollback.** An ECS rollback starts tasks on an older task definition. "Newest seen" then excludes the rollback nodes until every bad-revision member item expires.
- **Formats.** A new binary can append a record or write a page that an old binary cannot fold. After a rollback, or on failover to an old node during the deploy, P3 refuses deterministically. That trips the poison quarantine (5.14), which is keyed by binary version and so quarantines the database on every old node. Neither SPEC nor UNI has a format-version gate (the only mention is "wire format" in the genesis, `SPEC:148`).

**Failure scenario.** A deploy with a new `Publish` field rolls out to 10% of nodes and is rolled back for an unrelated bug. Databases that moved to new nodes during the deploy now fail install on every old node, and they are quarantined for a TTL each.

**Fix.**
- **Filter by compatibility, not by recency.** A member advertises the range of formats it can read. `rank` excludes nodes that cannot read the incarnation's current format, which install learns from P1.
- **Gate new formats in the log.** A holder writes a new format only after appending a `FormatFloor{v}` record. It does so only when policy (for example, every member of the pool at `≥ v` for some time) allows. Rollback below `v` is then a stated limit, and the filter enforces it.
- **Spread drains.** Drain releases go to the `rank` successor among compatible nodes, which keeps both revisions eligible during the deploy and removes the herd.
- This is a composition over P1, P3 and P4 member items, with no new service.

---

## R-COMPLETENESS-14. Keeper binary deploys have no decider (important)

**Gap.**
- 5.11 step 5 says "The keeper process restarts in place, one zone at a time. Instance-store data survives" (UNI:446).
- Nothing does this: R8 names ASG hooks for keeper *count*, not for binary rollout.
- The deployed module replaces instances when user data changes (LK `deploy/terraform/logkeeper-cluster/main.tf:124`, `user_data_replace_on_change`, which A2 and README OS-12 plan to remove). An ASG instance refresh would also terminate instances and lose the instance store.
- EG23 requires deploys with no human.

**Failure scenario.** A keeper release is pushed. Either an operator restarts keepers by hand (EG23 broken), or a launch-template change triggers an instance refresh. Every keeper's segments are then lost one instance at a time, forcing extends of every segment in the cell, with a zone-plus-one window each time.

**Fix.** Add a `deploy` policy to the LK reconciler. It is an R5 act: per zone, per keeper, check that every segment it hosts has the other two voters healthy, restart the process (SSM `SendCommand` or a supervisor reading a pinned version), and wait for catch-up. Rate it at one keeper per zone at a time. State its dependency (SSM) in the down table. Alternatively, state keeper deploys as an owner step and list it in EG23.

---

## R-COMPLETENESS-15. Restore drills are dropped (minor)

**Gap.**
- README has W7-6 (`tests/restore_drill.rs`) and OS-26, a periodic drill against the deployed archive whose failure is an owner-action alarm (README:842, :1005; EG23 at README:208).
- UNI mentions neither.
- With P5 as the single irreversible store (R-COMPLETENESS-8), a drill should also prove that a sampled parked database can be installed from P2 plus P5 alone.

**Fix.** Add `drill` as a read-only class of the LK reconciler (P1 archive `read` → `verify_snapshot`), and as a read-only class of the RT reconciler (a sampled `install` on a scratch node, with no claim). Effect set: none. Output: an alarm.

---

## R-COMPLETENESS-16. `Moving` can be deleted (minor; simplification)

**Gap.**
- The authority for a pool move is the `extend` with `writer_scope = B` (UNI:454).
- `name#.pool` is only where ingress looks first.
- A crash between the extend and the final CAS is already recovered by `Gone{rescope: B}` (UNI:457).

**Fix.**
- Treat `pool` on the name item as a hint field. Ingress tries `name.pool`. On `Gone{rescope: B}`, ingress (or the node) does `put_if(name#n: Live(inc, A) → Live(inc, B))`, which is idempotent and monotone in the log's scope.
- A pool move is then: holder `extend` → `release`.
- This deletes one state, one lifecycle-completion path and the "try B then A" rule.
- Trade-off: one extra redirect for the first client after a crashed move. And the name item's `pool` would be written by more than lifecycle operations, so R6 needs an exception: the writer is "anyone holding a definite `Unauthorized` that carries the newer scope".

---

## R-COMPLETENESS-17. P1 is two primitives (minor)

**Gap.**
- `stamp(challenge)` touches no stream (`A2:322`).
- Its law is "`f + 1` members of any verified ensemble of an anchor-set journal sign a fresh challenge" (TM4), under A-keys(f). L1 (one committed history) says nothing about it.
- `archive_cut()` and archive reads are a cold tier over P2 with their own forget law (T5).

**Fix.** Either split out **P1b Time**: interface `stamp`, law TM4, dependency on the anchor set (R-COMPLETENESS-6), failure "timed originals refuse". Or keep it inside P1 and add TM4 as a second named law. Do not present P1 as having one law.

---

## R-COMPLETENESS-18. Reconciler replicas have no idempotence argument (minor)

**Gap.**
- Both reconcilers run "2+" instances (UNI:487, :491). R3 forbids leases and leader election (UNI:201).
- Two LK `custody` instances can both claim `Custody` on the same released head. Each is granted at once (UNI:444), so they fence each other, as in P1's residual race.
- Two `roster` instances can both complete one ASG lifecycle hook, or both append `Enroll`.

**Fix.** For each R5 act, state why a duplicate is harmless:
- `Enroll` and `Retire` are idempotent by keeper id;
- the hook completion uses a token;
- custody work is partitioned by `rank(segment, reconciler members)`, using the same `rank` as everywhere else, so duplicates are rare and safe.

---

## R-COMPLETENESS-19. The idle-cost claim and the counts are overstated (minor)

**Gap.**
- SPEC says a parked database "costs only its bytes: no process, no timer, no lease" (`SPEC:52`).
- In UNI, a parked database also holds:
  - a head segment on three keepers;
  - a route item and a name item;
  - custody work after any keeper loss (limit 10);
  - its archive `leaves` and `hints` (R-COMPLETENESS-10).
- Limit 2 states the keeper part, but §1 still repeats SPEC's framing.
- The "4 managed services" count (UNI:68) leaves out ECS, ASG, SQS, SSM, Cloud Map and IAM (R-COMPLETENESS-6).

**Fix.** Restate idle cost as "bytes, plus a bounded constant per parked database: one head segment on three keepers, two table items". Recount the managed dependencies honestly.

---

## R-COMPLETENESS-20. Storage domains can be deferred (minor; simplification)

**Gap.** A storage domain is a new concept (UNI:128) whose only use is allowing cross-pool forks and moves without a copy. Its default, one domain per pool, makes it equal to the pool.

**Fix.** Either adopt R-COMPLETENESS-7's default (one domain per cell), which gives the concept a real job, or delete it: key objects by incarnation under the cell, and let IAM confine by pool through tags. Do not keep a concept whose default is a no-op.

---

## What UNI does well

- **`activate` as one path** for wake, failover, moves and drains, with no control service on it, is a real simplification. It closes SPEC's wake limit (`SPEC:466`).
- **A keeper-checked release** with `q_W` in the genesis is the right primitive change. It removes a whole claim kind and an unchecked security hole.
- **Rule R5's narrow effect sets** (reconcilers never `end`, `remove` or `destroy`) turn an operational risk into a gate.
- **Keeping the key a primitive** (P5) with a destruction law is correct. Most of the findings above are about making its durability and its fork interactions explicit, not about merging it.
- **`due#` items** are already the right tool for idle obligations. Findings 9, 10 and 11 use only that tool, which is evidence the primitive set is close to sufficient.
