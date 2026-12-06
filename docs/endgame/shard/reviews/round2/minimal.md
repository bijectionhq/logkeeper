# Round 2 red-team of SHARD-v1 draft 2: minimality and requirements coverage

Reviewer: the minimality designer, 2026-12-05. Read: `SHARD-v1.md` (draft 2), `CONVERGENCE.md`, `REQUIREMENTS.md`, every file in `reviews/`, and the RTDB code cited below. RTDB paths are relative to `rtdb/rust/crates/`.

**Verdict.** Early binding is right, and it removes every defect I raised against draft 1. Draft 2 has no blocker in its N = 1 semantics. It does have:
- 10 major findings. Four are spec gaps that would surface in the N > 1 build: forks and restore are missing, V6 stalls every shard, the place tag is ill-defined and leaks a pseudonym, and stage-1 stale frames are not fenced. Two change fix-now formats: log-record unit names and the `v = Lsn` assertion.
- A fix-now list (F1–F11) that is about twice as large as it needs to be.

Severity:
- **B** (blocker) means the spec cannot be adopted as written.
- **M** (major) means a correctness gap or unmet requirement that must be fixed in the text before the N > 1 build.
- **m** (minor) means cost, wording or deferral.

---

## 1. Requirement coverage

| # | Mechanism in draft 2 | Cost | Status |
|---|---|---|---|
| 1 | **One history:** the version line. **Fresh reads:** the one reader rule per stream, and `v_r` from the sequencer for multi-shard reads. **Past reads:** per-shard root plus suffix. **Feeds:** k-way merge. **Erasure:** a page is punctured once every catalog referencing it has a successor or excludes the iid. **Scale to zero:** merge on park. **Isolation:** pool. **Control plane:** none. **Clock:** a label only. | Multi-shard reads take 1 hop plus waiting for completeness. | **Partly met.** Forks and in-place restore of an N > 1 database are not specified anywhere (R1). The engine design had them (§4.6); draft 2 dropped them. |
| 2 | V2 (grant only after arrival) plus V3 (serial owner at `v − 1`). Multi-shard reads use one version. | 1 grant round trip per batch. | **Met.** The argument in §3 is sound. The grant request must carry the inputs today's `assign` uses (R9). |
| 3 | The sequencer is today's reservation; absent fields; a flag-encoded delta. | A plaintext place tag on every frame, a changed AAD and unit names, and a broken `v = Lsn` identity after any split (§3). | **Mostly met.** It is exactly today only for a database that has never split (R5). |
| 4 | Single-shard work never aborts. One pipelined grant per batch. | **Ceiling:** stage 1 is one home NIC and one keeper trio. Strict µs time caps a database at 10^6 tx/s, and `lead` refuses beyond that (Q2). | **Partly met.** "Well beyond one machine" needs stage 2. 10^6 is a hard cap, not a target. Say so in §0. |
| 5 | §6 candidate (Slot/Settle), "built later". | Not stated: rounds, stalls and abort rates are given only by the engine design. | **Partly met.** Acceptable as deferred, but V4 and §6 must not contradict V6 (R3). |
| 6 | One `Place` record. Only R pauses. `Adopted` re-logs a tail of at most `U`. | Pause of about 1 keeper round plus 2 round trips. | **Partly met.** V6 classes `Place` as resolve-visible, so **every** shard pauses (R3). `Adopted` copies tail bytes (bounded); in stage 1 it need not (R12). |
| 7 | A dead shard stalls only its own places. Cross-shard reads and feeds stall for at most one detection interval. A dead home is today's failover. | – | **Partly met.** A dead shard blocks *every* shard while a resolve-visible global write is pending (R3). Stage-1 failover has no fence against the old shard's frames (R4). |
| 8 | Park merges into home: one head plus one root. | N catalog merges at park. Stage 2 leaves N ended heads until disposal. | **Met.** Add the disposal rule for ended stage-2 heads (m). |
| 9 | `U` per shard; sequencer state O(N). | – | **Partly met.** In stage 1, the open-replay bound depends on a lagging shard flushing in time. Nothing bounds it if the flush is slow (R7). |
| 10 | §7 table. | Global writes pause every shard. | **Partly met.** `rtdb$batches` "per shard" contradicts V3 and placement (R10). The per-subject custody revocation frequency is unexamined (R3). |
| 11 | `PLACE BY`; undeclared tables at `HOME`; the class is immutable. | A 96-bit hash inside a place. | **Met.** |
| 12 | The sequencer stamps `t`. Append-time checks stay with the appender. | – | **Partly met.** `assign` takes the request's `TimeReq` and the funding receiver time, and the version count (1 or 2) depends on `before`/`funded_terminal`. None of these is in the grant request (R9). |
| 13 | Verus `grant_dense_is_reserve`, TLA+, differential replay, testkit. | – | **Partly met.** "Logs equal apart from the version flag" is false: the place tag, the AAD and the unit name change bytes. Compare plaintext frames instead. There is no law for completeness or holes in the proof list (m). |

## 2. Is F1–F11 the minimal fix-now set?

Test: an item is fix-now only if it changes **persisted bytes that outlive the log** (files, catalogs, iids, client-held tokens, key-home names). Otherwise data written at N = 1 would have to be rewritten. Log frames are transient: they are trimmed after the flush, and L8 lets a frame format roll out before N > 1 is switched on.

| Item | Verdict | Why |
|---|---|---|
| **F1** `Version`/`Lsn` types | **Keep** (types only, no bytes). Drop the "`version == lsn` assertion" (R5). | – |
| **F2** frame `v` delta and place tag | **Defer.** If kept, replace the place tag with a **stream tag** (R2). | Frames are transient. At N = 1 the delta is 0 and the tag is `HOME`. |
| **F3** AAD binds `(database, shard, version, time)` | **Defer**, but fix the text now (R6). The keyring unit name `log-records/<db>/<position>` (`keys/src/record_payload.rs:229-231`) must become `(db, stream, version, ordinal)`. Otherwise a re-logged `Adopted` frame or a participant's share at the same version collides with a create-once name (L3). | Transient with the log. |
| **F4** `WireBasis{database_id, version}` | **Keep** as a rename. Today's `WireBasis{database_id, position}` (`types/src/kernel.rs:97`) already names the database, and position equals version. | Clients store tokens. |
| **F5** iid `place ‖ entity`, immutable class, `K_place`, `PLACE BY` | **Keep. This is the one true fix-now item.** | iids live in every file forever. |
| **F6** `places`, `shards`, `FoldImage` version, per-shard catalog ids | **Defer.** All are absent or identical at N = 1 and additive under L8. Home keeps the database id as its catalog id. | Optional fields are a format bump, not a rewrite. |
| **F7** L0 `part` = place prefix | **Defer.** A split filters by iid trie subtree whatever the part. Files written with an empty part stay correct. The part is an optimisation. | – |
| **F8** receipts at the anchor place | **Defer** the id change. Home-anchored receipts keep today's id. Receipts live only for the idempotency window, so after the first split a retry checks the anchor place, then home, for one window. | Bounded lifetime. |
| **F9** scope tags and reserved kinds | **Keep the reservation** (free). Defer the scope tags; they are derivable from the record kind. | – |
| **F10** `collect_at` | **Keep, but do not change behaviour at N = 1:** use `version % 64`, which equals today's `tx_id % 64` (`resolve/src/resolver/retention.rs:39-43`). "A policy not based on positions" would change which effects are written at N = 1 and break the differential replay (m). | – |
| **F11** testkit | **Keep** (process). | – |
| **Missing: the `PLACE BY` grammar and the definition field** | **Add** to F5: without the DDL clause no table can be declared placed at N = 1, and the class is immutable. | Tables created now can never be placed. |
| **Missing: a stream-local system table class** | **Add** (R10). `rtdb$batches` rows are keyed by version (`fold/src/temporal/time_map.rs:42-46`), but V3 needs an owner for every row. | Affects the iid of persisted rows. |

**Minimal fix-now set:** F1 (types), F4 (rename), F5 with the DDL clause, the reserved kinds of F9, F10 as `version % 64`, F11, and the stream-local class. Everything else is additive and deferrable.

## 3. Is N = 1 really today?

| What draft 2 adds at N = 1 | Severity | Fix |
|---|---|---|
| A plaintext place tag on every frame: bytes, and a pseudonymous linkable identifier in the header (R2) | M | Stream tag, elided for the home stream. Never a place tag. |
| A changed AAD and keyring unit name: new bytes. The differential replay can't compare ciphertext. | m | Compare plaintext frames and keyring names modulo the scheme. |
| `v = Lsn` holds only until the first split. In stage 1, holes and grants ahead of the log push versions past Lsns. In stage 2, shard logs do the same. After the merge back to N = 1 (park), versions stay ahead of Lsns forever. The F1 assertion then fires, and "every version is its log position" (§0) is false. | **M** (R5) | Define the N = 1 grant as `v = max(last_v + 1, lsn + d)` with a constant `d` per wake. Assert `v − lsn = d` (constant), not `v = lsn`. State that byte-identity holds for databases that never split, and semantic identity for all. |
| Control records take versions through `grant`. | none | In-process at N = 1. |
| `collect_at` policy change (if taken literally) | m | `version % 64`. |
| Fresh reads "served by the shard writer" | none | Optional. |

No extra network hop, keeper round or object at N = 1. **Requirement 3 holds, with the caveats R2 and R5.**

## 4. Findings

### R1 (M): forks and in-place restore are not specified for N > 1

**Scenario.** A database runs at N = 3. A user forks it at time c for a test branch (forks are common, per the IDEAL requirements). Nothing says whether the child is born at N = 1 or N = 3, which roots form its basis (each shard's root through ≥ c), or how `Restored{cap}` reaches all three shards atomically.

**Replacement text (new §8.1):**
> **Fork at c:** the child is born at N = 1. Its Logkeeper basis is home's checkpoint (today's `RootBasis::Fork`); its catalog root lists each parent shard's newest root with frontier `≥ version(c)` under the fork cap. Nothing is copied. **Restore to c:** a resolve-visible global write `Restored{cap}` at version `vr` (V6); every shard applies it before any version `> vr`.

### R2 (M): the place tag is ill-defined, and it leaks a pseudonym

**Scenario.**
- One frame from shard k batches transactions on places p1 and p2, so there is no single place tag to write.
- The tag is `HMAC(K_place, tenant_id)[..4]` in plaintext. Keepers, and anyone holding segment bytes, can link every write of one tenant over time. That contradicts the frame-header rule "carries no subject or user identifier" (`types/src/frame_header.rs:46-47`). I proposed this tag in round 1, and it was wrong.

**Replacement (§3 step 4, F2):**
> the frame carries `v` as a delta from the Lsn and a plaintext **stream tag** (the writing shard's ordinal, elided for home). A reader of shard s applies frames tagged s plus home-tagged global records.

### R3 (M): V6 global writes stall every shard, and a dead shard stalls them all

**Scenario.** V6 makes a resolve-visible global write "one version applied by every shard", which is the all-participant cross-shard transaction of the engine design (§4.4).
1. Home grants vg (DDL) with participants equal to all shards.
2. Shard 7 is dead.
3. Every other shard holds every version above vg until shard 7's failover writes its share, about one detection interval.
4. **All writes in the database stall.** That violates requirement 7's isolation.

The same happens for every `Place` (§9 claims "only R pauses", which contradicts V6), and for every custody revocation. Revocations may be per data subject, and so frequent.

**Replacement V6:**
> **V6 Global replica.** A global write is a record of home's own stream at version `vg`. The sequencer grants no version above a resolve-visible `vg` until `vg` is committed, and ships each committed resolve-visible global with the next grant to every shard. A shard applies it before executing any version `> vg`. No shard is a participant, so no shard can block another. `Place` is applied only by the giving and receiving shards before their next version; for every other shard it is a routing hint.

**Cost:** one keeper round of grant pause after each resolve-visible global. No N-way participation.

### R4 (M): stage-1 failover does not fence the old shard's frames

**Scenario.**
1. Shard k pauses (GC).
2. Home reassigns k's places with `Place` at vp and closes k's granted versions below vp as holes.
3. k resumes and sends its frame for v < vp to home.
4. Home appends it.
5. Version v now exists after it was declared void, and B executed on state that excluded it. **The single-writer-per-place law (V3) is broken.**

**Replacement (§9, stage 1):**
> every grant and every shard frame carries the shard's epoch. Home appends a shard frame only if its epoch is current; a `Place` reassignment bumps the epoch. That record is the fence, and the holes it closes are exactly the versions granted to the old epoch and not yet appended.

### R5 (M): `v = Lsn` is not an invariant of N = 1

See §3. **Replacement for the F1 sentence:**
> At N = 1, `version − lsn` is constant between splits (0 for a database that never split).

### R6 (M): the log-record keyring name is position-based and collides under versions

**Scenario.** Each frame is a keyring unit `log-records/<database>/<position>` (`keys/src/record_payload.rs:229-236`), and puncture addresses it by that name (`writer/src/record_protection.rs:49-51`). F3 removes the Lsn.
- If the name becomes `<db>/<version>`, then an `Adopted` re-log of version v into B's stream, or a cross-shard participant's share at the coordinator's version, seals a second unit under the same create-once name.
- The result is either a refusal, or two ciphertexts under one leaf, which a single puncture erases together.

**Replacement (F3):**
> the frame's associated data and its keyring unit name bind `(database, stream, version, ordinal)`, never the Lsn.

### R7 (M): the stage-1 forced flush bounds nothing when the flush is slow

**Scenario.**
1. Shard q is quiet, with one small unflushed write.
2. The log grows at 1 GB/s. When q lags by `U`, it is forced to flush.
3. Its L0 upload takes 2 s (object-store slowdown), so trim stays pinned at q's frontier.
4. The home log grows by 2 GB. Any open or wake must fetch all of it.
5. Requirement 9 and the bounded-writer wake promise ("replay ≤ `U`") are broken.

Also, every quiet shard flushes once per `U` of *other* shards' bytes, which is a storm of tiny L0 files.

**Replacement (§8 Trim, stage 1):**
> home admits a shard frame only while the log bytes above the minimum shard frontier are below `2U`; past it, appends from shards above the minimum get `Overloaded` until the laggard's flush lands. A shard is asked to flush when it lags by `U` log bytes. Its own unflushed bytes stay bounded by its own `U`.

### R8 (m): `Adopted` re-logging is unnecessary in stage 1

In stage 1, B reads H's R-frames from the same log. Re-logging copies bytes, which runs against requirement 6's "no data copy", and creates the name collision of R6.

**Replacement (§9 step 2):**
> In stage 1, `Adopted` names H's stream position; in stage 2 it re-logs R's unflushed tail (at most `U`).

### R9 (m): the grant request must carry today's `assign` inputs and slot count

Today `decide` computes `assign(.., Observed(now.max(receiver_time)))`, where `receiver_time` comes from the funding appointment (`tx/src/transact/decide.rs:163-168`). It also takes a second position when `before` or `funded_terminal` holds (`decide.rs:156-162`, `:28`). The sequencer must know both at grant time.

**Replacement (§5):**
> `grant(batch)` takes, per transaction, its slot count (1, or 2 with a terminal) and its `TimeReq` floor (`now.max(receiver_time)`, explicit or hint); both are known on arrival.

### R10 (m): `rtdb$batches` "per shard" contradicts V3

`batch_iid(pos)` has no place prefix (`time_map.rs:42-46`), so it is an undeclared table and lives at `HOME`. Yet §4 makes each shard write it.

**Replacement (§7):**
> A **stream-local** system table (`rtdb$batches`) is owned by the stream that writes it, keyed by version, and excluded from placement; merge unions them.

### R11 (m): V7 lease is needed only in stage 2

In stage 1, home is the only appender. A new home starts above the largest version in the log and refuses frames carrying a stale epoch (R4). The lease is needed only when shards append to their own logs. Move V7 to stage 2. This removes one law from stage 1.

### R12 (m): requirement 4 wording

**Replacement (§0):**
> stage 1 is bounded by one home NIC and keeper trio; stage 2 removes that; strict µs time caps any stage at 10^6 tx/s until Q2 is reopened.

### Were my round-1 concerns handled?

| compare-minimal | Draft 2 |
|---|---|
| D1 grant livelock | Gone: early binding. |
| D2, D3, D9 locks | Deferred with the protocol. The stage-1 epoch fence (R4) is still needed. |
| D4 meta storms | Fixed: retention never blocks. But see R3. |
| D5, D6 per-part flush | Fixed by per-shard catalogs. New gap R7. |
| D7 sealing | Fixed in principle. New gap R6. |
| D8 head-of-line | Deferred (Slot holds the footprint only). |
| D10 reader bandwidth | Addressed with the tag. Replaced by R2's stream tag. |
| Undeclared tables at home; stage 2 as per-shard logs | Adopted. |
| M1 authoritative shard set | Fixed: placement is a global, versioned value. |

## 5. Simplifications

| Remove or merge | Saves | Replacement |
|---|---|---|
| V6 as an all-shard transaction | The N-way participation, the dead-shard stall, and the Slot/Settle dependency of DDL | R3's text: a global write is a home record shipped with grants. |
| V7 in stage 1 | One law and one record kind until stage 2 | R11 |
| "Place tag" | A concept, plus a privacy leak | A stream tag (R2) |
| `Adopted` in stage 1 | A copy and a naming collision | A reference (R8) |
| F2, F3, F6, F7, F8 as fix-now | About half the fix-now list | §2: they are additive or transient. Only F5 (iid) cannot wait. |
| Two "complete" notions (holes closed by failover, stream progress) | One rule | **Complete through v** ⇔ the stream holds a frame with version ≥ v, or home has closed the stream's epoch at vp ≥ v. Holes need no record, and a shard may skip a granted version (for example R work after a `Place`) by moving past it. |
| Scope tags (F9) | Framing | Derive the scope from the record kind. Keep the test "a keyed row or a definition". |
