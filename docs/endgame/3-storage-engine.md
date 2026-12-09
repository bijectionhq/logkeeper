> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

# Boundary 3: the storage engine (a holder with bounded memory, an Arrow LSM on object storage, compaction on workers, GC by reachability), converged

2026-12-02. This file converges three independent drafts:
- **[M]** `drafts/3-storage-engine-minimal.md`;
- **[O]** `drafts/3-storage-engine-operator.md`;
- **[P]** `drafts/3-storage-engine-proof.md`.

Every disputed claim was re-checked through git at `origin/main` after `fetch`. Nothing was built, run or modified, and this is the only file written.

| Repo | Pin read | Drift check |
| --- | --- | --- |
| RTDB | `7a50cb8f1d` | `git diff --stat 94562d64e2 origin/main -- verification/kernel rust/crates/{index,db/src/multi,types}` touches only `index/src/{entity_directory,search_manifest}.rs`, which no claim below cites |
| Logkeeper | `a87b945f4f` | The NOTE's last commit is still `3491db3b` |
| Bijection | `e842aeb8b0` | `verification/kernel/` is unchanged since `768556f49c` |

**Abbreviations.** Those of `00-guarantees.md` (**EGL**) apply: NOTE, RES, LKR, LKD, RTR, RTD, RTF, RTE, UL, BJR. Additional ones:
- RTDB `verification/kernel/`: **LF** = `1-logfold.md`, **RK** = `2-reclamation.md`, **B4** = `4-compaction.md`;
- Bijection: **BJ-SR** = `verification/kernel/3-storage-rule.md`;
- RTDB code paths drop `rust/crates/`.

Citations are `DOC:line` or `path:line`. Lane ownership comes from `/Users/sachaichbiah/code/rtdb-kernel-wave/briefs/*.md`. Lane status comes from `…/reports/*.md`, read 2026-12-02.

---

## 0. Result in brief

### 0.1 The design in seven points

1. **The endgame storage engine already exists in RTDB, and Multi does not use it.**
   - Default (XTDB-style) mode has the endgame's parts:
     - an Arrow live index charged to a `MemoryBudget` (`index/src/live.rs:10,43`);
     - blocks cut on row count or on memory (`replication/src/driver.rs:1340-1357`);
     - trie files with Current and Historical routing (B4 CL-10, B4:366);
     - an `_iid` Bloom filter per page (`format/src/statistics.rs:165`).
   - Multi bypasses all of it:
     - it folds into `BranchIndex` `Value` trees, whose `times` map grows with history (`index/src/branches.rs:275-277`);
     - it rewrites a whole `RunPack` every `JOURNAL_CHECKPOINT_RECORDS` (`db/src/multi.rs:225-227`).
   - The settled kernel already chose one engine: OD-LF-6(b) (LF:657-661, under RTD:21 U10).

   **D5 is therefore a switch plus deletions, with no interim second engine (OD-ST1).**
2. **D6 is settled kernel content. This boundary only places it.**
   - One `Publish` record names its inputs and outputs (B4:49 DEC-C2).
   - The holder appends it after RK's writer-side `create` check (B4:268).
   - Its verdict is `Applied`, `AlreadyApplied` or a typed refusal (B4:245-262).
   - GC is reachability (RTD:16 U5).
   - Names are fresh (RK:105 DEC-R4), and byte identity is deleted (B4:643 OD-CK3).

   No compaction coordinator, worker lease or compactor epoch exists, because the only commit point is the holder's epoch-fenced append (EG1).
3. **Five things the settled kernel lacks, each forced by EG5, EG8, EG9.4 or EG14.**
   - **(a) The catalog fold grows with history length.** The landed `TableCat` keeps three lists that nothing shrinks: `life` (every name ever applied), `applied` (every publication, scanned by `decide`) and `erased` (`verification/rtdb/RTDB/Repr/Catalog.lean`, `TableCat` and `decide`). B4's own spec decides `AlreadyApplied` from `life` (B4:245-262) and has no `applied` list. **Fix (OD-ST3), with no window and no new refusal:**
     - a non-batch `Entry::Removed{names}`, which is RK's grant mirror (RK:292 step 4). It is unrepresentable today: `Entry` has seven kinds, none of them a removal (`types/src/kernel.rs` `enum Entry`);
     - delete `applied`;
     - collapse `erased` to `last_erase`.
   - **(b) The flush law is assumed, and no boundary discharges it.** C-A6 is "discharged by the live-index boundary" (B4:115), which no boundary designs. Laws FL-1 and FL-2 discharge it.
   - **(c) An `Announce` can certify an image that loses rows.** Recovery replays only from `through + 1` (RK:157). A table whose `flushed < through` would lose its rows in `(flushed, through]` once trim passes them. The new admit clause `image_complete` (FL-3) closes this.
   - **(d) Write-time lookups prune with filters, and no law makes that sound.** A false negative is a wrong commit decision. Laws PL-1 to PL-3 close it.
   - **(e) Fork release is unspecified, and the obvious push breaks X37.** RK leaves "until the child releases" to the Multi lane (RK:512 N13, RK:614 S13). A child may not write its parent's ledger (RTR:80 X37). **Fix: a pull** (FP-1 to FP-4, OD-ST4). It includes one hazard that the drafts did not all see: a child's closure-walk `retain` can capture a parent name that the parent has already granted.
4. **The root is a paged Merkle catalog, and `σ_cat` is its top digest (OD-ST7).**
   - Every `Announce` writes only the changed pages.
   - Install reads the top page, never a data file.
   - Wake, failover and fork cost do not depend on data size.
   - **No full image exists, so D5.4's size-ratio rule has no object.**
5. **Two history-indexed maps leave memory as ordinary system tables:**
   - batch times (`rtdb$batches`, replacing `BranchIndex.times`);
   - retry receipts (`rtdb$receipts`).

   `t_through` enters `σ` (EG9.4).
6. **Workers are a role of the node binary.** They run on a per-cell elastic pool, and node slots are the fallback (OD-ST6). The ledger stays one CAS object (RK:104 DEC-R3). Grants are signed by the database's writer principal, so a compromised reader or worker cannot make the delete shell remove a live name (§2.12).
7. **The change feed below the trim floor is served from files (OD-ST5).** Otherwise, in the endgame's tail-only log (EG13), every lagging feed cursor becomes keeper state through an RT `Hold` (BJ-SR:188; RTR:72 X29).

### 0.2 Convergence record

**Agreements adopted unchanged** (all three drafts, re-verified):
- one engine, with `BranchIndex`, `RunPack`, `hydrate_cold_sql` and `branch_snapshot` deleted;
- `Publish` plus the RK `create` check as the only acceptance path;
- fresh names and a content-derived root digest;
- create-only object writes;
- recovery is the root plus the tail, so no full image is needed;
- the `_iid` filter is a field of the one `summarize` (RTR:53 X10);
- `t_through` in `σ`;
- WK1 (`install` reads no data file);
- in-database branches become RT forks;
- erasure placement is RT's generation rotation (RTE:112 DEC-E1), with key tables in catalog pages (DEC-E2);
- no new TLA+ module;
- the admission function is pure and has no Lean kernel (EGL C11).

**Disagreements decided:**

| # | Question | [M] | [O] | [P] | Decision and reason |
| --- | --- | --- | --- | --- | --- |
| S1 | How to bound `applied` | Drop receipts whose outputs are `Removed` | (not addressed) | Keep a window `W_pub` of positions; `PlanExpired`; `Op.Params{w_pub}` | **Delete `applied`. Decide `AlreadyApplied` from `life`, as B4's spec does** (B4:245-262: outputs non-empty, every output in `dom life`, every input retired). [M]'s rule never drops a receipt with zero outputs. [P]'s window refuses every job that runs longer than `W_pub` positions on a busy database, which is a liveness hazard, and it adds a parameter to `H`. After `life` forgets a name, a retry gets `InputNotLive` or `TailMismatch`. CL-15 already allows both (B4:384), and both change nothing. |
| S2 | How to bound `erased` | `last_erase : Option Pos` | `plan_floor` raised by a `NotePlanFloor` record; `BaseTooOld` | Window, with `planFloor = at − W_pub` | **`last_erase` ([M]).** `firstStaleErase` asks only whether some ERASE lies in `(base, at)` above `absorbsErase` (`Catalog.lean`, `firstStaleErase`). Every recorded ERASE is below every later `at`, so the question equals `base < last ∧ absorbs < last`. The witness check `erased.contains a` becomes `a ≤ last`. With the stale check, any admitted `a` then equals `last`, or no ERASE follows `base` (§2.8). No record kind and no refusal is added. |
| S3 | Removal record | New `Entry` kind `Removed` | `Removed` record | `Reclaimed` as a catalog record | **A new non-batch `Entry::Removed{names}`** (r-w1-core). RK step 4 needs a removal record in `H` (RK:292), and `Entry` has none. X2 requires every kind to name its fold (RTR:45): this one belongs to the catalog. If it names a live file, the record is refused, typed and changing nothing, so a shell bug is visible ([M]), not silently ignored ([P]). |
| S4 | Flush law | ST-level, implicit | LT1–LT2 (from the live drain) | FL-1–FL-2 over `H` | **[P]'s form.** Stated over `H`, one theorem covers a flush from the holder's frozen live index and a flush by a worker that reads `H(lo, hi]` from keepers. |
| S5 | Image completeness | Implicit in the block order | Implicit | `admit` clause `image_complete` with `lastWrite` | **Adopted ([P]).** The gap is real: recovery replays from `through + 1` (RK:157), and X12's order (RTR:55) does not force every table to be flushed. The catalog already sees `Batch` entries for ERASE (`NoteErase`), so `lastWrite` adds no log kind. |
| S6 | Live-index eviction | (shell) | Kernel `evict_ok` (LT3) | Absorb at `Applied` | **No kernel function.** Live segments are immutable, reference-counted snapshots, and a reader's view is a `(catalog, live)` pair, so eviction can never change an answer. The memory budget counts retained segments. When the budget needs one back, the reader re-admits at the same logical cut (X13, RTR:56), and CL-17 (B4:394) makes the answer equal or refuses. That is settled. `evict_ok` decided nothing that CL-17 does not. |
| S7 | Admission dimensions | Unflushed bytes, L0 depth | Unflushed bytes, L0 count; Verus area | Unannounced log bytes `U`; no Verus | **Unannounced bytes `U` ([P]) plus Level-0 depth ([M], [O]).** `U` bounds both the live index and the replay tail, and T_catchup needs exactly that (EG3.3, EG14.3). No Verus area (EGL C11). Pure function plus gate. |
| S8 | Time and receipts | Time from the log or an XTDB-style transactions table; receipts in memory | `_rt_batches` table (r-w5); receipts table | `rtdb$times` (r-w4-temporal); `rtdb$receipts` | **Both as system tables, owned by r-w4-temporal** (it owns `temporal/**`, `tx/**`, `Repr/Temporal/**`). Receipts in memory grow with the write rate times G10's window (RTR:130), which no configuration bounds. That fails EG5.1. |
| S9 | Fork shape | Child genesis = parent's root at an `Announce` with `through = s` | `ForkRoot` ancestor layer with a cap `t_cap` (FK1–FK4) | `ofFork` + `Fork` root | **[M], which is settled L20** (LF:386 `ann.through = s`; K14 LF:249). With the paged root, the genesis image is one digest, so fork cost is constant. [O]'s layer reopens L20 and adds four laws, but no guarantee forces forks at arbitrary old cuts. Bijection branches fork at the head, and its pins are registry rows, not forks (BJ-SR:188-189). |
| S10 | Fork release | (not addressed) | Parent computes the child's `ext` from the child's ledger and `Announce` | Child writes `foreign_refs` into its own ledger; parent pulls; FP-2 | **[P].** Only the child can compute its own `reach`. [O]'s antitone claim (FR1) misses the closure-walk path of `retain` (RK:187), which checks `granted` only in the child's own ledger. FP-2 closes it. |
| S11 | Fork of a parked parent | — | The parent appends the `Fork` root at its next wake | Parent appends at fork | **Wake the parent and append first.** Wake cost does not depend on data size (EG14). [O]'s deferral needs the waking parent to discover its children before its first grant, which is a second discovery protocol. |
| S12 | Ledger write authority | Split: one object per session; the collector is the sole writer of grants | Shared object (settled) | Shared object (settled) | **Keep DEC-R3's single CAS object; sign grants.** [M]'s split loses the linearization that makes registration safe. Counterexample: process `p` reads a stale head `h₁ < h₀` and registers `lo = h₁` in its own object. The collector, having read sessions before that write, grants `x`, retired in `(h₁, h₀]`. Then `p` validates against grants that do not yet include `x`, and reads `Cut h₁`, which reaches the now-deleted `x`. In the single object, the CAS conflict or the `retain` check catches this (RK:114, 460). [M]'s threat is real: a forged grant is executed by the delete shell (RK:293-294). It is closed by having the delete shell accept only grants signed by the writer principal (§2.12). |
| S13 | Worker placement | Node slots and warm pool | Per-cell elastic pool, node slots as fallback | Regional worker service | **[O].** Component 1 keeps only serial work on the serial path (NOTE:365-368). A Multi node runs many holders, so compaction in node slots competes with all of them. A per-cell pool keeps the cell as the failure boundary. Node-slot fallback means compaction never depends on the autoscaler. |
| S14 | Worker trust | (implicit) | (implicit) | ES-A1 A-worker | **Adopted as EA7.** CL-9 needs honest merge output, and no checker verifies a merge more cheaply than redoing it. |
| S15 | Change feed below the trim floor | — | Owner decision; serve from files (CF1) | — | **Adopted as OD-ST5.** Otherwise a lagging cursor's `Hold` pins log positions (RTR:72 X29; BJ-SR:188), and the endgame log is tail-only (EG13). |
| S16 | New guarantee EG23 | — | Adopt | — | **No new id.** The property is stated as EG5.6, an amendment (OD-ST8). EG5 already owns holder bounds. |
| S17 | Bucket versioning | Disabled | — | Allowed | **Disabled.** Reachability is the only retention rule. Noncurrent versions would be a second one. |
| S18 | Reader credentials | (per process) | `GetObject` only | — | **Readers also need conditional `PutObject` on the ledger object**, because sessions live there (DEC-R3; RTR:84 X41). |
| S19 | "No create-only put exists" ([M]) | Claimed | — | `PutMode::Create` exists (P) | **[P] is right, with one correction.** `storage/src/remote.rs:948` uses `PutMode::Create`, but `ConflictingObject` falls back to `compare_existing` (`remote.rs:942`). The port obligation keeps that fallback only for the same producer's own retry, judged by an equal digest. |

---

## 1. Guarantees delivered, assumptions, interfaces

### 1.1 Delivered

| EG | Clause delivered here | Mechanism → law |
| --- | --- | --- |
| **EG5.1** | Holder memory per database is bounded by configuration: live index and replay tail (`U`), Level-0 depth, page cache share, catalog top page, in-flight pipeline | §2.3; TB-1, TB-2; §2.6 system tables; CB-4 |
| **EG5.2** (amended, OD-ST8) | A flush writes only what was absorbed since the previous one. An `Announce` writes only the catalog pages that changed. No full image exists | FL-2, PR-1 |
| **EG5.3** | Typed `Overloaded` before any effect | TB-2 |
| **EG5.4** | Every mix of live index, filters, pages and files answers as `Fold(H[..c])` | CL-16 (settled) with FL-1, PL-3, CB-5 |
| **EG5.5** | Write-time lookups: live index, then filters, then targeted pages | PL-1 to PL-3 |
| **EG5.6** (new clause, OD-ST8) | The catalog root and the reclamation ledger are bounded by live names, live roots and retired-but-ungranted names. Neither grows with history length | CB-1 to CB-4; DEC-R18 pruning |
| **EG6.1–6.4** | Storage state is the fold of `Announce` plus `Publish`. Workers propose and the holder accepts. Stale workers waste work only | CL-12, CL-15, CL-18 (settled); CB-2 keeps them under forgetting |
| **EG6.5** | Create-only writes | CO-1; `ObjectStore` port obligation; OS-ST1 |
| **EG7** | Forks copy nothing, holds have no lifetime, a failed fork leaves no orphan | L20 (settled) plus a paged root; FP-1 to FP-4 |
| **EG8.1** (storage half) | Any node answers at `(d, c)` from catalog pages, files and the log slice above `through` | FL-4, CL-16, CL-17; TM-1 |
| **EG9.4** | `t_through` is certified in `σ` | TM-2 |
| **EG14.3, EG14.4** | Wake reads the root's top page and at most `U` tail bytes, never a data file. Parked metadata does not grow with history | FL-4 (WK1); TB-1; CB-4 |
| **EG18** (storage inventory) | Bytes leave files, pages, forks, caches, the live index and multipart fragments | §2.13; ER-1 (settled); FL-5 |
| **EG19** (two dimensions) | Unannounced bytes per holder; object-store requests per node | TB-2; I/O lane (§2.9) |

### 1.2 Assumptions

The settled assumptions are unchanged: RT A-node, A-obj, A-det, A-keys, A-crypto (RTR A.1); EGL EA6 A-create-only. One is new:

| Id | Statement | Why | Used by |
| --- | --- | --- | --- |
| **EA7 A-worker** | A compaction, flush or rotation worker is compute in A-node's sense: crash-stop, running `merge_step` honestly. It may be lost, duplicated, slow or stale. Its credential is scoped to one database incarnation and one producer prefix (OS-ST2). | CL-9 (B4) needs honest merge output. RT already assumes this of its compactor threads (`multi/src/process.rs:38,108`). The endgame moves them to another process with the same binary and PKI. | CL-9, FL-2 |

Configuration relations, with no new assumption:
- **P-ST1:** `K·U + announce_overhead ≤ Params.quota_bytes` of the database's segment, with `K = 2` recovery roots (RTD:16 U5). The holder's `Overloaded` then always precedes a keeper `Full` (LK G3). r-w10-system records it as a UL6 relation.

No law here uses a clock:
- flush and age policy use history time;
- an idle database never flushes on a timer (EG14.4);
- the erasure flush obligation (FL-5) inherits the δ timing law (EGL EG22).

### 1.3 Interfaces to the settled kernels

| Kernel (owner) | Used | Added |
| --- | --- | --- |
| History (r-w1-core) | `Entry` sum, X2 one-fold-per-kind (RTR:45) | `Entry::Removed{names}`, catalog-owned |
| Fold (r-w2-fold) | `admit`, `install(VerifiedCut)` (LF:37), `genesis` K14, L20, `σ_cat` (RTR:77 X34) | `admit` clause `image_complete`; `t_through` in `CatalogMetadata` (`fold/src/digest.rs:30-36` has no time field); WK1 signature; `changes` from files (OD-ST5) |
| Catalog (r-w5) | `step`, `publish`, `life`, `Pub` (B4:186-262) | `Removed` arm, `last_erase`, `lastWrite`, `applied` deleted; paged representation |
| Merge and summary (r-w5) | `merge_step`, `summarize`, CL-9, CL-11 | `iid_filter` field; `select_point` |
| Temporal (r-w4-temporal) | `assign`, `t_c` (RTR:86 X43), cap-as-cut | `rtdb$batches` and `time_map::lookup`; `rtdb$receipts` as the receipts representation |
| Reclaim (r-w3-reclaim) | `create`, `retain`, `grant`, `settle`, `RootTable`, `Owner::Fork` (RK:141-189) | `fork_edges`; `retain` refuses foreign names off the fast path |
| Storage (r-w3-storage) | ledger adapters, grant protocol (RK:289-294) | `put_create_only`; signed-grant check before `delete`; the `foreign_refs` ledger field; retries |
| Erasure (r-w7) | DEC-E1, DEC-E2, `tainted` from the one `summarize`, `absorbs_erase` rewrite | inventory rows only (§2.13) |
| Tenure (r-w6) | writer = collector (RTR:57 X14), `LedgerInstall` before `Writable` (RTR:69 X26) | none |
| Logkeeper | G3 `Full`, G5 `read` from any member, G6 Writer-only trim at RK `trim_bound` | P-ST1 only. Keeper forgetting is OD-EG3's |
| Bijection | K9 reads at a cut (B32–B37), B37 `Overloaded`, branches as RT forks (BJR:167 IF-RW), pins as registry rows (BJ-SR:188) | none. K9 is unchanged |

---

## 2. The design

### 2.1 Shape

```text
 client batch ─► holder: admit_bytes (U, L0) ─► assign ─► Resolve(select_point) ─► append Batch ─► live index (+reservation)
                        │ refusal: Overloaded, no effect
 flush cut (policy) ─► per touched table: Publish{inputs ∅, tail (flushed, hi]} ─► Announce{through = hi, root = top digest, t_through}
                        │ L0 written create-only by the holder (from frozen live) or by a worker (from H(lo,hi])
 compaction: holder plans ─► job to worker (pool, else node slot) ─► session in ledger ─► read under root at base
             ─► merge_step ─► create-only outputs ─► submit(Pub) ─► holder: RK create check ─► append Publish ─► verdict
 collector (writer tenure): plan ─► signed grant (ledger CAS) ─► append Removed ─► verify signature ─► delete ─► settle
 any node: top page + catalog pages + files + log slice (through, c] ─► answer at c
```

The holder does serial work only:
- admission;
- `assign`;
- `Resolve`;
- append;
- judging publications with `publish`, which costs `O(|inputs| + |outputs|)` catalog-page reads;
- planning.

Every other step is a job whose result enters `H` only through a record the holder appends.

### 2.2 One engine (OD-ST1)

The Multi holder runs the default-mode path: `Batch`, then `tx` resolve, then `index::live` absorb, then flush cuts as `Publish{tail}` plus `Announce`.

| Today (Multi) | Endgame | Basis |
| --- | --- | --- |
| `TransactState::apply` into `BranchIndex` | `Apply` into the live index | OD-LF-6(b), LF step 16 (LF:605) |
| `RunPack::build`, one segment per table (`db/src/multi/sql_checkpoint.rs:189-230`) | flush cut (§2.4) | B4 DEC-C2, K25 (B4:308) |
| `hydrate_cold_sql` (`db/src/multi.rs:2032`; `cold_sql.rs:570`; `pipeline.rs:1468,1502`) | none: every open is install from root plus tail | FL-4 |
| Pack reservation of three times its size (`writer_checkpoint.rs:355-362`) | none | — |
| Whole-branch snapshot per cut (`node/src/multi_serving.rs:872-903`), plaintext `SnapshotCache` | scan at the cut over pages; caches are `RootTable` clients | CL-17; RTR:78 X35 |
| Ranked catalogs loaded whole (`db/src/multi/ranked.rs:17-18`) | paged search artefacts in `Pub` | B4:304 K21 |
| `BranchIndex.times` (`branches.rs:277`) | `rtdb$batches` (§2.6) | X43 |
| In-database branches (`BranchData`) | sharing forks (OD-ST2) | BJR:167 |

**What must exist in the default engine before the switch:**
- `π_L` projection (`index/src/branches/visibility.rs`, X30, kept by r-w4-query);
- declared schemas;
- row expiry.

The switch gate is LF's cross-mode differential D5: equal `σ` and equal answers at equal cuts.

### 2.3 Holder state and admission

| Component | Bound (configuration) | Mechanism |
| --- | --- | --- |
| Live index (active plus frozen, all above `through`) and replay tail | `U` unannounced bytes | `admit_bytes` and a reservation at admission (TB-1) |
| Live segments retained by local readers | counted in `U` until released | readers re-admit (X13) when the budget needs a segment |
| In-flight pipeline | batch size × pipeline depth | existing staging; the log writer's depth is `LogConfig::pipeline_depth` (API-v1 §5.4, default 16, at most 1024, `send` refuses `Busy` beyond it) |
| Catalog top page and page cache share | node `cache_bytes`, per-database share | §2.7; `RootTable` clients |
| Block cache (RAM, optional NVMe tier) | node `cache_bytes` | `storage` cache (OS-ST5) |
| Level-0 files per table | `max_l0` | gate (TB-2) |
| `Fold` metadata: `armed`, holds, schema, sessions | G20 budgets (RTR:140) | each is a typed budget refusal |
| Batch times, receipts | none in memory | system tables (§2.6) |

No row depends on total data or history length. The number of tables is schema, not data.

**Admission** (`index/src/catalog/pressure.rs`, pure, no Verus, EGL C11):

```rust
pub struct Limits { pub unannounced_bytes: u64, pub l0_files_per_table: u32 }   // configuration
pub enum OverloadCause { UnannouncedBytes, CompactionBacklog }
pub fn admit_bytes(unannounced: u64, batch: u64, max_l0: u32, l: &Limits) -> Result<(), OverloadCause>;
//   Err(UnannouncedBytes)  iff unannounced + batch > l.unannounced_bytes
//   Err(CompactionBacklog) iff max_l0 ≥ l.l0_files_per_table   (over the tables the batch touches)
```

- `admit_bytes` runs before `assign`, `Resolve`, any append, ledger write or charge, in both modes.
- On `Ok`, the batch's live-index memory is reserved, so a committed batch never fails for memory (G3).
- A refusal maps to RT G13 (RTR:133) and to Bijection B37 `Overloaded` (BJR:101).
- The default driver's memory cut (`driver.rs:1346-1357`) remains the flush trigger. `admit_bytes` refuses when flushing falls behind.

### 2.4 Flush cut and image completeness

**A flush cut** (policy decides when: bytes, history age, park, fork):
1. freeze the live index at `hi`;
2. for each table with `lastWrite > flushed`, produce L0 files equal to `flushPieces H (flushed, hi]` (FL-2);
   - on the holder from the frozen live index, or on a worker that reads `H(lo, hi]` from any segment member or the archive;
3. append each `Publish{inputs = ∅, tail = (flushed, hi], outputs}` (X12 order, RTR:55);
4. append one `Announce{through = hi, root = top-page digest, fold = σ_cat, keys, t_through}`;
5. trim at RK `trim_bound` (K = 2 recovery roots).

**`image_complete` (new `admit` clause, FL-3):** `∀ t, lastWrite_t ≤ flushed_t ≤ through`. An `Announce` that violates it is refused at `admit`, so recovery from `through + 1` never misses rows.

**`lastWrite`** is the catalog's view of a `Batch` touching the table, like `NoteErase`. It adds no log kind.

**Absorb.** When `Publish{tail = (lo, hi]}` is `Applied`, the live index drops exactly the rows at or below `hi` (FL-1, FL-2). Segments still referenced by reader snapshots stay until released or re-admitted (S6).

### 2.5 Files, filters, point lookup

- **Layout (settled B4):**
  - IID-prefix partitions;
  - Current and Historical (recency) from level 1;
  - pages with summaries;
  - compression and page size are layout parameters under CL-8 `layout_roundtrip`. Item 64's "uncompressed" is a parameter choice.
- **Filter.** `PageSummary` gains `iid_filter`. It is built and probed through one position function (`format/src/bloom.rs`: `value_positions`, `insert_positions`, `contains_positions`). There is still one `summarize` (X10).
- **Point lookup:**

```rust
// trie/src/metadata.rs (r-w5)
pub fn select_point<'a>(files: &'a [FileMeta], iid: Iid, class: ClassMask) -> Vec<&'a FileMeta>;
//   keep f iff f.part ⊑ iid ∧ f.class ∈ class
pub fn select_point_pages<'a>(pages: &'a [PageSummary], iid: Iid) -> Vec<&'a PageSummary>;
//   keep p iff p.iid_range ∋ iid ∧ (p.iid_filter = None ∨ may_contain(p.iid_filter, iid))
```

- **Write-time lookups.** At the head basis, these use `class = Live ∪ L0 ∪ Current`, which CL-10(c) makes sound (B4:366). A historical file never holds a version with an open system time.
  - Constraints, upserts, bitemporal splits and retry-key checks all take this one path.
  - A key lies in at most one Current file per level (CL-8 partition). So a lookup probes the live index, the L0 files and one file per level.
- **Locality key (OD-EG9, R9).** A declared locality prefix changes only how the IID is built (`prefix ‖ hash`), a layout parameter under CL-8. No law changes, so the interface stays separable.

### 2.6 System tables

| Table | IID | Rows | Replaces | Law |
| --- | --- | --- | --- | --- |
| `rtdb$batches` | order-preserving encoding of `pos` | `{pos, t}` per `Batch`, emitted by the flush from the tail's batches | `BranchIndex.times` (`branches.rs:277`) | TM-1 |
| `rtdb$receipts` | `hash(scoped key)` | G10 receipts, which remain `Fold` state (RTR:64 X21) | in-memory receipt maps; `CatalogMetadata.receipts` (`fold/src/digest.rs:30-36`) becomes the table's catalog entry | `Core.Resolve` laws unchanged |

- **`t_c` at a cut `c`** comes from the live index's batch times if `c` is above `flushed`, otherwise from `time_map::lookup` (a predecessor lookup in `rtdb$batches`).
- **Wake** needs only `t_through`, which is in `σ` (TM-2), so it reads no table page.
- **Receipt redaction on ERASE** (X21) is an ordinary update of `rtdb$receipts` emitted by `Apply`.

### 2.7 The root: a paged Merkle catalog (OD-ST7)

- The `Announce` image (LF K5 `Codec`) is a tree of immutable pages, each with a fresh name.
- **The top page holds:**
  - `Fold` metadata: `intake_hw`, `historyFloor`, `armed` references, schema, `t_through`;
  - the roots of the `rtdb$batches` and `rtdb$receipts` tables;
  - per table: the bounded `TableCat` scalars and the digest of its `live`/`life` subtree.
- **Leaf pages** hold `TableCat.live` and `life` entries, paged by `(table, IID partition prefix)`, and key-table entries `(u, Key g)` (DEC-E2).
- **Edges carry digests** (RK:105 DEC-R4). `σ_cat` (X34) is the top page's digest: one Merkle root. So the root is content-addressed while every name stays fresh.
- **Costs:**
  - a `Publish` or a flush rewrites only the pages on the paths of changed keys;
  - an `Announce` costs what changed since the previous one;
  - install restores the top page and pages in only what it later needs.
- **Laws.** CL-19 `checkpoint_roundtrip` lifted to pages (PR-1), and digest binding (PR-2). `publish` stays specified over the abstract map. Pages are a codec, not a second decision procedure.
- **Reclamation.** Page names are reclaimed like any object. `Root(a) → pages` edges come from `fold::cover_edges` over the page tree (RK l.271).

### 2.8 Bounded catalog fold (OD-ST3)

```text
TableCat := { live      : Name ⇀ FileMeta
              life      : Name ⇀ (a : Pos × r : Option Pos)   -- entries leave on Removed
              flushed   : Pos
              lastWrite : Pos                                  -- newest Batch touching the table
              lastErase : Option Pos                           -- replaces erased : List Pos
              floor     : Pos;  retired : Option Pos }         -- applied : List … is deleted
Entry   += Removed { names : List Name }                       -- non-batch; catalog fold only (L2)
Refusal += removedLive (name)
```

**`step`:**
- **`removed ns`:** if some `n ∈ ns` is in `liveNames`, the record is refused `removedLive n`, with the state unchanged. Otherwise `life := life \ ns`.
- **Batch touching the table:** `lastWrite := at`.
- **ERASE:** `noteErase` sets `lastErase := some at`.

**`decide` changes:**
- **`AlreadyApplied`** iff `outputs ≠ [] ∧ ∀ o, o.name ∈ dom life ∧ ∀ i ∈ inputs, life[i].r ≠ none` (B4:245-262). There is no list scan.
- **`ErasedSincePlan`** iff `lastErase = some e ∧ base < e ∧ absorbsErase.all (· < e)`. The refusal reports `e`.
- **`InvalidErasureWitness a`** iff `at ≤ a ∨ lastErase.all (a > ·)`. Combined with the stale check, an admitted witness equals `lastErase`, or no ERASE lies after `base`.
- **`OutputNotFresh`** still checks `dom life`. Names that `Removed` forgot are protected by RK's writer-side `create` (`Reused`, RK:459) and by fresh names (RL-2). This is CB-2's premise `FreshOutputs`, discharged by RL-2 (RK:319).

**Writer order.** The collector appends `Removed` only after the grant CAS commits (RK:292). The default mode's `TriesDeleted` and `ArtefactsRemoved` merge into it.

**Bound (CB-4).** `|dom life| ≤ |live| + |retired ∧ not yet removed|`. RL-16 drains the second term.

**Collector cycle.** Work per cycle follows churn: the candidates are names with `life.r ≠ none` that are not yet granted.

**Ledger.** It holds sessions, pending grants and unsettled settlements. Settled names are pruned (RK:119 DEC-R18). Catalog edges are derived from `H`, never stored.

### 2.9 Compaction on workers

**Planning** happens in the holder, as policy over its own catalog: `available_jobs`, B4 OD-CK7 (B4:670).
- Levelled for Current;
- recency-partitioned for Historical;
- one job per tiered group (OD-CK2).
- A parked database is never scanned (EG14.4).

**Execution** (`maintenance/src/worker.rs`, a role of the node binary). Job `{table, base, inputs, params}`:
1. The worker registers a `Session` in the database's ledger by CAS and admits a root at `base` (B4 S1; `RootTable`, RK:221).
2. It derives `mask` from `Fold` at `base` (S3): the ERASE markers in the job's IID range, which always route Current (`may_hold_erase`). It drives `merge_step`.
3. It writes outputs create-only under `obj/<worker_inc>/<seq>`.
4. It calls `submit(Pub) -> Outcome` (B4:307 K24) at the database's current holder, found through the route hint (EG4).
5. The holder runs RK's `create` check (B4:268) and appends `Publish`. Every node computes the same verdict (CL-12).
6. The worker releases its session. A silent worker is ended after `L` (RTR:84 X41).

**Faults:**

| Fault | Effect | Why |
| --- | --- | --- |
| Worker crashes before submit | orphan outputs, reclaimed | RL-16, CL-21 |
| Two workers run one job | one `Applied`; the other `AlreadyApplied` or `InputNotLive` | CL-15 |
| Job planned before an ERASE | `ErasedSincePlan`; re-planned | CL-14 |
| Worker's session ended (zombie) | refused before append; create-only blocks overwrite | CL-18 `zombie_publish`; CO-1 |
| Holder fenced during a job | the `Pub` reaches no tenure that can append | RL-13; RTR:69 X26 |
| No worker available | the holder's node slot runs the job (fallback); else `Overloaded{CompactionBacklog}` for that database only | OD-ST6; TB-2 |

**Other jobs on the same path:**
- flush from the log (§2.4);
- the erasure rewrite `Publish{absorbs_erase}` (B4 R9);
- search artefacts (K21).

**I/O lane** (`storage/src/io_lane.rs`, `s3/src/lib.rs`):
- `SlowDown`, 503 and 500 are retried with backoff and jitter inside the lane. Today the cell store sets `max_retries: 0` (`s3/src/lib.rs:263`).
- Per-node request concurrency is configuration (EG19.2).

### 2.10 Reads

- **At the head:** live index plus the current catalog (G4).
- **At an old cut `c`, from any node:**
  - resolve `t_c` (§2.6);
  - scan pages of the catalog under the reader's root, or of the current catalog by re-admission with cap-as-cut (CL-17, X13);
  - add log slices `(through_root, c]` from any segment member (LK G5) or the archive (EGL EG13);
  - no per-cut snapshot is built.
- **Cursors** (Bijection B35) continue at `c₀` with a fresh root under CL-17, or X6 and `historyFloor` decide a refusal.
- **Query memory** reserves from the node budget. Sorts, `GROUP BY` and joins spill to local disk, or refuse `Overloaded` (B37). This is shell behaviour, tested only.

### 2.11 Forks (OD-ST2, OD-ST4)

**Fork at cut `s` of parent `P`:**
1. **Ensure an `Announce` with `through = s`.**
   - If `s` is in `P`'s tail, `P` runs a flush cut at `s`. The cost is bounded by `U`.
   - If `P` is parked, it is woken first (EG14).
   - A fork below `P`'s newest `Announce` needs a recovery root with `through = s`. Otherwise it refuses `rtdb/basis-retired`.
   - Bijection forks branches at the head (BJ-SR:189).
2. **`P`'s writer appends a `Fork{child, Cut s}` durable root in `H_P`** (RK:267; DEC-R3: durable roots live in `H`).
3. **Child genesis** is `genesis(ann, img)` with `img = P`'s top-page digest (K14, L20).
   - The child's catalog is `P`'s page tree, so its image is one digest and no object is copied (EG7.1).
   - The child's later publications rewrite paths with child-owned pages.
   - Activation goes through the region's control stream (EG1.2).

**Release by pull:**
- Each collector cycle of the child computes `foreign_refs = reach(child) ∩ names of ancestors`. It writes the set into **its own** ledger object, in the same CAS as its grants.
- Each cycle, `P`'s collector reads that field and sets its `Fork child` target to it (`fork_edges`).
- `P` ends the root when either:
  - the child's ledger shows `foreign_refs = ∅` after the child's `End` and disposal plan (RTR:76 X33); or
  - the control stream holds a definite refusal of the child's activation.
- The child never writes `P`'s ledger (X37).

**FP-2.** In the child, a `retain` whose expanded target contains an ancestor name not already in `reach(child)` is refused `Retired{ForeignUnreached}`. Foreign names enter child roots only on RK's fast path (RL-4, RK:187).

**Detach** is policy. A child compaction may take its whole ancestor-owned inputs and write child-owned outputs. Until then, `P`'s superseded files that the child reaches stay alive, and their bytes are attributed to the child. **Forks are constant cost at creation, not forever.**

### 2.12 Garbage collection and ledger integrity

- **The collector is RK's**, run by the writer tenure: plan, grant, `Removed`, delete, settle (RK:289-294).
- **Its roots:**
  - `Head`;
  - `Recovery` (K = 2);
  - `Session` (readers, workers, caches);
  - `Hold` (history-time `until` or none, RK DEC-R7);
  - `Fork` (pulled).
- **Gap 1 (item 49) closes with settled pieces:**
  - renewing sessions have no lifetime (X41);
  - re-admission at the same logical cut (X13);
  - `Hold` records in history time;
  - Bijection's floor-guarded pin registry (BJ-SR:188).

  `max_snapshot_lifetime` and the reapers (`multi/src/application/maintenance.rs:23-160`) are deleted.

**Signed grants** (closes [M]'s EG17 finding without splitting the ledger, S12):
- Each grant entry the collector writes carries `sig = Sign_{writer principal of d}(d, incarnation, epoch, names)`. The key is the database principal's certificate key issued at bind (EGL EG16, OS3).
- The delete shell constructs `VerifiedGrant` only by verifying that signature and that `epoch` is an installed epoch of `d`. `ObjectStore::delete` takes only `&VerifiedGrant`.
- An unsigned or mis-signed grant is a `Fault{ledger-tampered}`, and nothing is deleted.
- A successor tenure re-settles older epochs' grants under the same principal.

**Honest limit.** A compromised reader or worker of `d`, which can CAS the ledger, can still:
- erase other sessions of `d`, so their reads fail closed with `missing-object` or `basis-retired`;
- stall GC of `d`.

It cannot cause deletion of a name reachable from `H`'s roots, and it cannot affect another database. This is inside EG17.4's blast radius.

**Multipart fragments** are not objects. A bucket lifecycle rule bounds them (OS-ST1). They hold sealed bytes only (ER-1).

### 2.13 Erasure in the LSM (R4)

- **Meaning:** RT's, unchanged (G11, X3, X6, X27).
- **Mechanism:** DEC-E1 (RTE:112).
  - Each file has a fresh data key, wrapped under the incarnation's current generation. Its key-table entry lives in a catalog page (DEC-E2).
  - Tainted files are `select_point` over the erased scope among files live in some catalog below `e` (the CL-14 corollary, B4:383).
  - A worker rewrites them as `Publish{absorbs_erase}`. Stale rewrites get `ErasedSincePlan`.
  - The holder re-wraps the rest in new key-table pages under `g+1`.
  - The clip makes `g` unreachable, and RK destroys it as a `Key` name.
- **Live index (FL-5).** The live index holds plaintext. A flush cut above `e` completes before `δ_e`, and absorb frees the rows. CL-6 masks them in the L0.
- **Inventory rows added for EG18.3:**
  - L0 and compacted files;
  - catalog pages and key tables;
  - files shared in a fork domain (pulled erasure, X37);
  - node and worker page caches (`RootTable` clients, X35);
  - the live index;
  - `rtdb$batches` and `rtdb$receipts` (redacted by X21);
  - multipart fragments.
- **Not here.** LK U18 concerns history-signing keys only (LKD:31). Bijection CL7 seals protected records under unit keys above RT (EGL:679). Log and archive edges are EGL EG18's `archive_edges`.

### 2.14 Park, wake, failover, move

| Operation | Steps | Cost |
| --- | --- | --- |
| Park | flush cut at head, `Announce`, trim, `Release` (EGL EG14.1) | bounded by `U` |
| Wake or failover | claim, `LedgerInstall`, install from the newest `Announce` (top page only), catch up through at most `U` tail bytes, `Writable` | does not depend on data size (FL-4, TB-1). The cache starts cold |
| Cross-cell move | park plus wake (EGL EG15). The prepared-move caps (NOTE:250-251) go | bounded |

### 2.15 What decides safety

| Decision | Kernel | Why |
| --- | --- | --- |
| What a flush emits; what absorb drops | FL-1, FL-2 | C-A6 is a premise of CL-13 |
| Whether an `Announce` is a complete image | `admit` clause `image_complete` (FL-3) | otherwise trim loses rows |
| Which files and pages a point lookup reads | `select_point`, Bloom insert and probe (PL) | a false negative is a wrong commit |
| Catalog forgetting | `step` `Removed`, `lastErase`, `AlreadyApplied` from `life` (CB) | must not reopen CL-14, CL-15 or CL-18 |
| `t_c` | `time_map::lookup` (TM-1) | a wrong `t_c` is a wrong cap-as-cut answer |
| Fork retention | `fork_edges`, the foreign `retain` refusal (FP) | RL-1 across databases |
| Overwrite | port obligation `put_create_only` (CO-1) | EG6.5 |
| Admission | pure `admit_bytes` behind a gate (TB-2 structural) | "refuse has no effect" is structural |
| Job choice, flush timing, filter sizing, cache, worker placement, detach, spill | none: tests and simulation | `publish` checks everything that matters (B4:270) |

### 2.16 Delete, merge, move

| # | Mechanism (path at RTDB `7a50cb8f1d`) | Verdict | Forced by | Owner (R10) |
| --- | --- | --- | --- | --- |
| X1 | `BranchIndex`, `BranchData`, `times` (`index/src/branches.rs:124-139,212-228,275-288`); `TransactState.index` | **Delete**; `TransactState` holds `LiveIndex`, `Snapshot` and system tables | EG5.1, OD-LF-6(b) | `branches.rs`: r-w5; `branches/**` except `visibility.rs` and `custody*`: r-w9; `tx`: r-w4-temporal |
| X2 | `RunPack::build`; `JOURNAL_CHECKPOINT_RECORDS`, `JOURNAL_MAX_RECORDS` (`sql_checkpoint.rs:189-230`; `multi.rs:225-227`) | **Delete**; flush cuts. This supersedes B4 S9's "pack as `Publish`" (B4:603) | EG5.2 | Multi lane (OD-EG8) |
| X3 | `ColdWriter`, `hydrate_cold_sql`, `hydrate_cold_checkpoint_if_due` | **Delete** | EG14.3 | Multi lane |
| X4 | Pack reservation of three times its size (`writer_checkpoint.rs:355-362`) | **Delete** | EG5.1 | Multi lane |
| X5 | Whole-branch snapshot and `SnapshotCache` (`node/src/multi_serving.rs:872-903`, `view_cache.rs`); `query/src/branch_snapshot.rs` | **Delete**; scan at the cut; caches as `RootTable` clients | EG8, X35 | Multi lane (`node`); r-w4-query (`query`) |
| X6 | Ranked whole-load caps (`db/src/multi/ranked.rs:17-18`) | **Replace** with paged artefacts | EG5.1 | Multi lane; r-w4-query (`search`) |
| X7 | `TableCat.applied`, `erased : List Pos`, unbounded `life` (`Repr/Catalog.lean` `TableCat`) | **Replace** (§2.8) | EG5.6 | r-w5 |
| X8 | Resident `TrieCatalog` map (`index/src/trie_catalog.rs:213-216`) | **Merge** into the paged root | EG5.1 | r-w5 |
| X9 | `local_compaction` flag (`multi/src/process.rs:38,108`) | **Merge** into the worker role with node-slot fallback | Component 1 | Multi lane; r-w5 (`maintenance`) |
| X10 | `transfer_fork` object copy (`db/src/multi/pin.rs:583`) | **Delete** | EG7.1 | Multi lane |
| X11 | `max_snapshot_lifetime` reapers (`multi/src/application/maintenance.rs:23-160`) | **Delete** (RK row) | EG7.2 | Multi lane |
| X12 | Prepared-move payloads (NOTE:250-251) | **Delete** | EG15 | Multi lane |
| X13 | Overwrite-capable puts on data paths; the cell store's `max_retries: 0` (`s3/src/lib.rs:263`) | **Replace** with `put_create_only` and lane retries | EG6.5, EG19.2 | r-w3-storage |
| X14 | Default-mode `TriesDeleted`, `ArtefactsRemoved` | **Merge** into `Removed` | one kind | r-w2-replication (format, replay); r-w3-storage (collector) |
| X15 | Admission by declared size; budget as a fraction of memory (`multi/src/agent.rs:57`) | **Replace** with `admit_bytes` and measured-state cell limits | EG5, EG19 | Multi lane |

**Not adopted:**
- D5.4's full image by size ratio;
- D6.2's content-addressed names and byte identity (B4 OD-CK3);
- "pins with leases" (X41);
- a compaction coordinator or compactor epoch (SlateDB, NOTE:671);
- [O]'s `ForkRoot` layer and `evict_ok`;
- [P]'s `W_pub` window;
- [M]'s ledger split.

---

## 3. Laws (Lean 4.35, no Mathlib; each line is one theorem)

These live in the one package `verification/rtdb/` (RTR X1). Every module ends with `#print axioms`, which may show only `propext`, `Classical.choice` and `Quot.sound`. The settled laws carry the weight and are cited, not restated:
- CL-1 to CL-21 (B4:355-400);
- RL-1 to RL-17 (RK:318-334);
- LF L1 to L20;
- ER-1 to ER-22;
- B3 TR, TB and TD.

### 3.1 Catalog (`RTDB/Repr/Catalog.lean`, `RTDB/Repr/Catalog/Bounded.lean`; r-w5-compaction)

Let `foldU` be the landed fold and `foldB` the bounded one. `FreshOutputs H` means that no `Publication` in `H` names an output that an earlier `Removed` named. RL-2 discharges it.

- **CB-1 `removed_frame`:**
  - if `∀ n ∈ ns, n ∉ k.liveNames`, then `step k at (.removed ns) = (k', .applied)`, with `k'.life = k.life \ ns` and every other field equal;
  - **`removed_live_refused`:** otherwise the result is `(k, .refused (.removedLive n))`.
- **CB-2 `bounded_verdicts`:** under `FreshOutputs`, `(foldB H)` and `(foldU H)` agree on `live`, `flushed`, `floor` and `retired`. For every publication, `decideB = decideU`, except that `decideU = alreadyApplied` may become `decideB ∈ {inputNotLive, tailMismatch}` once the receipt's names are removed. Both leave the state unchanged. CL-15 is restated as "a re-applied record returns `AlreadyApplied` or a typed refusal, with no change".
- **CB-3 `last_erase_equiv`:** for reachable `k` (every recorded ERASE is `< at`), `(firstStaleErase p k at).isSome ↔ (k.lastErase).any (fun e => p.base < e ∧ p.absorbsErase.all (· < e))`, and the witness check is equivalent on admitted publications. CL-14 `erasure_fresh` is re-proved over `lastErase`.
- **CB-4 `catalog_size_bound`:** in every reachable state, `|dom life| ≤ |live| + |{n | life n = (_, some _) ∧ n ∉ removedIn H}|`.
- **CB-5 `refinement_bounded`:** CL-16 holds for `foldB` over traces that include `Removed`, because `answers` reads only `live` and the tail.
- **CB-6 `removed_reach_eq`** (`RTDB/Reclaim/Compaction.lean`, r-w5): if `∀ n ∈ ns, n ∈ S.granted`, then reach is unchanged by dropping their `life` edges. With RL-1, this gives `no_granted_live`.
- **Controls** (`Repr/Controls.lean`):
  - `removed_live_accepted` breaks CL-18;
  - `last_erase_witness_unchecked` resurrects erased pieces (CL-14);
  - `fresh_outputs_premise_dropped` refutes CB-2.

### 3.2 Flush and tail (`RTDB/Repr/Flush.lean`; r-w5-compaction)

- **FL-1 `live_is_suffix`:** for every trace of batch appends, `Applied` tail publications, `NoteFloor` and `NoteErase`, `live_t(p) = pieces (H(flushed_t p, p]) t`, as disjoint multisets.
- **FL-2 `flush_exact`** (discharges C-A6, B4:115):
  - if the outputs of `Publish{inputs = ∅, tail = (lo, hi]}` decode (`α_file`) to `flushPieces H lo hi t`, which is the events of `H(lo, hi]` for `t` minus the pieces CL-6 masks, then CL-13's `Inv` is preserved and `live_t' = absorb live_t hi`;
  - one theorem covers the holder route and the worker route.
- **FL-3 `announce_image_exact`:**
  - (a) the clause `image_complete ann := ∀ t, lastWrite_t ≤ flushed_t ≤ ann.through`;
  - (b) under (a), `∀ b, floor ≤ b.cut ≤ through → answers (repr catalog_through) b = answers (events H[..through]) b`;
  - (c) control `announce_with_unflushed_tail`: with (a) dropped and trim at `through`, a wake loses rows.
- **FL-4 `install_from_root`** (WK1): `fold_from_image (restore root) H(through, head] = Fold H[..head]` under FL-3(a). The Lean `install` takes only the image and the suffix.
- **FL-5 `erase_leaves_live_on_absorb`:** after a flush cut at `hi > e` is applied, no live row in `e`'s scope with `prec < e` remains.
- **TB-1 `tail_bounded`:** if every append was admitted, then `bytes H(through_newest p, p] ≤ U`. Corollaries:
  - T_catchup reads at most `U` bytes (EG3.3, EG14.3);
  - log retention is at most `K·U` plus non-batch entries (P-ST1).
- **TB-2 `overloaded_no_effect`** (`RTDB/System/Compose.lean`, r-w10-system): `admit_bytes … = err _ → H' = H ∧ ledger' = ledger ∧ receipts' = receipts`.
- **Controls:**
  - `absorb_off_by_one` (FL-1);
  - `admit_after_append` (TB-2).

### 3.3 Point lookup (`RTDB/Repr/Lookup.lean`; r-w5-compaction)

- **PL-1 `filter_no_false_negative`:** `k ∈ iids (pieces pg) → mayContain (summarize pg).iidFilter k = true`.
- **PL-2 `select_point_complete`:** every live file and page holding a piece of `k` in class `cls` is selected. This follows from CL-8's `part` claim, CL-10's class claim and PL-1.
- **PL-3 `lookup_exact`:** for every basis whose class mask CL-10(c) makes sound, `answersAt k (repr (selectPoint K k cls) ⊎ live) b = answersAt k (repr K ⊎ live) b`. Corollary: `Resolve` over lookups equals `Resolve` over `Fold` (G2 unchanged).
- **Controls:**
  - `probe_positions_differ_from_build`;
  - `class_mask_drops_l0`;
  - `part_claim_violated`.

### 3.4 Pages (`RTDB/Repr/Catalog/Pages.lean`; r-w5-compaction)

- **PR-1 `pages_roundtrip`:** `α (pagesOf K) = K` and `restore (checkpointPages K) = K`. This is CL-19 lifted.
- **PR-2 `root_digest_binds`:** under `DigestInjective` (A-crypto), `digest (pagesOf K) = digest (pagesOf K') → K = K'`. So `σ_cat = digest top` keeps X34's protection.
- **Structural (FG-1):** a fork's genesis image is one digest, the same size for every parent. It is checked by type.

### 3.5 Time (`RTDB/Repr/Temporal/TimeMap.lean`, r-w4-temporal; `RTDB/Recovery/Image.lean`, r-w2-fold)

- **TM-1 `time_lookup_exact`:** `lookup (timesOf H) c = t_c`, the time of the last `Batch` at or below `c` (X43), for `historyFloor ≤ c ≤ head`.
- **TM-2 `sigma_binds_t_through`:** `σ_cat m₁ = σ_cat m₂ → m₁.tThrough = m₂.tThrough`, and `install … = .ok f → f.tLast = t_through`. With RT `assign`, this discharges EG9.4 for a wake with an empty tail.
- **Control:** `successor_instead_of_predecessor`.

### 3.6 Fork pull (`RTDB/Reclaim/ForkPull.lean`; r-w3-reclaim)

The model has a parent `P` and a child `C`. `foreign C := reach C ∩ {Obj q _ | q ancestor}`.

- **FP-1 `foreign_antitone`:** for every child step other than a `retain` refused by FP-2, `foreign C' ⊆ foreign C`. Reasons:
  - outputs are fresh child names;
  - `release`, `end` and `clip` shrink `reach`;
  - fast-path `retain` stays within `reach`.
- **FP-2 `retain_foreign_fast_path`:** `retain C o id t = ok C' → closure (expand t) ∩ foreign_universe ⊆ reach C`. Otherwise it returns `Retired{ForeignUnreached}`.
- **FP-3 `pull_safe`:** if `P`'s `Fork C` target `T ⊇ foreign C_τ` for some earlier child state `C_τ`, then `reach P ⊇ foreign C_now` at every later joint state. So RL-1 holds for ancestor names in both databases.
- **FP-4 `fork_end_releases`:** after the child's `End` and disposal plan, `foreign C = ∅`, and ending `Fork C` makes those names grantable (RL-16).
- **Control:** `fork_retain_closure_walk`, a two-database counterexample to RL-1 without FP-2.
- **Why Lean, not TLA+:** FP-3 is an induction over interleavings of `Step C` and a stale-snapshot `grant P`. TLC would add no interleaving that Lean does not quantify over. `RTDBReclaim.tla` gains the fork configuration as a replayed trace check only.

### 3.7 Create-only (`RTDB/Reclaim/Safety.lean`; r-w3-reclaim)

- **CO-1 `no_overwrite_reachable`:** with the store obligation `put x _ ∈ present → put x _ ∈ {exists, sameBytes}`, `x ∈ reach S → bytesAt τ' x = bytesAt (createdAt x) x` for every later `τ'`. A put by an ended producer either is refused or creates a name that is never in `reach`.
- **Control:** `put_overwrite`.

### 3.8 Feed from files (`RTDB/Read/ChangesFiles.lean`; r-w2-fold; only if OD-ST5)

- **CF-1 `changes_from_files_exact`:** for `historyFloor ≤ after < through ≤ K.flushed`, `changes(after, through)` computed from catalog files and `rtdb$batches` equals `changes` from `H`, in whole batches, under X29's basis rule. Proof: each batch's projection is the difference of `answers` at consecutive batch cuts, and CL-16 makes `answers` from files equal `answers` from `H` at every cut at or above the floor.

### 3.9 Structural laws (gates, not theorems)

- **WK1:** `fold::install` has no data-file reader in its signature. A trace check confirms no data-class `get` between `Claimed` and `Writable`.
- **No whole-load:** an absent-name gate over `db/src/multi/**`, `node/src/multi_serving*` and `replication/src/driver*` for:
  - `RunPack`;
  - `hydrate_`;
  - `branch_snapshot`;
  - `BranchIndex`;
  - `JOURNAL_CHECKPOINT_RECORDS`.

  A whole-catalog collection is also forbidden.
- **No new TLA+ module.** `RTDBReclaim.tla` (RK DEC-R15) gains two configurations: the `Removed` step with the invariant `NoRemovedLive`, and the fork pull.

---

## 4. Rust shape

### 4.1 Verified functions (Verus) and links

| Function | File | Verus area | New `ensures` | Lean twin | Owner |
| --- | --- | --- | --- | --- | --- |
| `catalog::step`, `publish` (bounded) | `index/src/catalog/publish.rs` (B4 S6) | `catalog_publish` | `CATALOG-REMOVED` (CB-1), `CATALOG-LAST-ERASE` (CB-3), `-SPEC` restated over `life` | `Repr.Catalog.step`, `Bounded.decideB` | r-w5 |
| `catalog::pages::{encode, decode, digest}` | `index/src/catalog/pages.rs` | `codec` | `PAGE-ROUNDTRIP`, `PAGE-DIGEST-COVERS` | `Catalog.Pages` | file r-w5; area r-w2-fold |
| `summarize` (with `iid_filter`), `select_point`, `select_point_pages` | `trie/src/metadata.rs` | `page_summary` | `SUMMARY-FILTER` (PL-1), `SELECT-POINT-COMPLETE` (PL-2) | `Repr.Summary`, `Repr.Lookup` | r-w5 |
| `BloomFilter::{value_positions, insert_positions, contains_positions}` | `format/src/bloom.rs` | `bloom_filter` (new) | `BLOOM-NO-FALSE-NEGATIVE` | `Lookup.buildFilter`, `mayContain` | r-w2-replication |
| `live::absorb`, `copy_since` | `index/src/live.rs` | `live_iid_contents` | `LIVE-SUFFIX` (FL-1), `LIVE-ABSORB-EXACT` (FL-2) | `Repr.Flush` | file r-w4-query; area r-w5 |
| `fold::admit` clause `image_complete`; `sigma_cat` with `t_through` | `fold/src/install.rs`, `fold/src/digest.rs` | `fold` | `ADMIT-IMAGE-COMPLETE`, `SIGMA-T-THROUGH` | `Recovery.Install`, `Recovery.Image` | r-w2-fold |
| `time_map::lookup` | `temporal/src/time_map.rs` | `system_time` | `TIME-LOOKUP-EXACT` | `TimeMap.lookup` | r-w4-temporal |
| `fork_edges`; `retain` foreign check | `reclaim/src/{edges,step}.rs` | `reclaim_kernel` | `FORK-EDGES-PULLED`, `RETAIN-FOREIGN-FAST-PATH` | `Reclaim.ForkPull` | r-w3-reclaim |

Pure, but not under Verus (EGL C11): `admit_bytes` (`index/src/catalog/pressure.rs`, r-w5), with crate tests.

### 4.2 Shells (each behind a grep gate that forbids decisions; `verification/rtdb/shell_gate.py`)

| Shell | Path | Calls only | Gate |
| --- | --- | --- | --- |
| Holder pipeline | `db/src/multi/**`, `replication/src/driver.rs` | `admit_bytes`, `assign`, `Resolve` over `select_point`, append, `live::apply`, `catalog::step` | absent-name gate (§3.9); no `catalog.live` mutation outside `step` |
| Flush cut | `db/src/multi/flush.rs` (new), `driver.rs` `block_needs_cut` | freeze, flush job, `Publish`, capture, `Announce` | no `flushed`/`through` arithmetic outside `fold`/`catalog` |
| Worker | `maintenance/src/worker.rs` (new), `job.rs` | `RootTable::admit`, `merge_step`, `put_create_only`, `submit` | no `publish` call; no LK append import (EG16 also refuses one at the keeper); no `delete` |
| Collector | `maintenance/src/gc.rs`, `store/src/gc.rs` | `plan`, `grant` (signed), append `Removed`, `VerifiedGrant::verify`, `delete(&VerifiedGrant)`, `settle`, `fork_edges` | no time comparison in a deletion predicate (RL-15); `delete` only through `VerifiedGrant` |
| Read path | `query/src/scan.rs`, `node/src/multi_serving.rs` | scan over pages at `c`, `time_map::lookup`, `π_L`, CL-11 pruning | no per-cut snapshot |
| Object I/O | `storage/**`, `s3/**` | `put_create_only`, `get`, `cas` (ledger only), `delete(&VerifiedGrant)` | no overwrite mode except the ledger CAS. `Exists` is success only for an equal digest from the same producer; otherwise `Fault` |

```rust
// storage/src/object_store.rs (r-w3-storage)
pub enum Put { Created, SameBytes }                                       // Exists with other bytes → Err(Fault)
fn put_create_only(&self, name: &ObjectName, bytes: Bytes) -> Result<Put>; // S3: If-None-Match: *
fn cas(&self, key: &LedgerKey, expect: Option<Version>, bytes: Bytes) -> Result<Cas>; // If-Match / If-None-Match
fn delete(&self, g: &VerifiedGrant) -> Result<Settled>;
```

### 4.3 Link

The one link tool `verification/rtdb/link/` (RTR X1) gains entries for every row of §4.1. Each new area ships one negative control that fails at its function:
- `catalog_publish`: `removed_live_accepted`;
- `page_summary`: `filter_false_negative`;
- `bloom_filter`: `probe_seed_differs`;
- `live_iid_contents`: `absorb_off_by_one`;
- `fold`: `announce_with_unflushed_tail`;
- `system_time`: `successor_instead_of_predecessor`;
- `reclaim_kernel`: `fork_retain_closure_walk`.

r-w1-log-link records them.

---

## 5. Other evidence

### 5.1 D12 storage scenarios (EG-W2 phase 2)

The gate is structural (R2): every scenario runs, no seed fails, and each negative control fails on its seed. The oracle is Lean `#eval` of `answers (events H[..c])` plus structural assertions.

| # | Scenario | Checked | Negative control (must fail) |
| --- | --- | --- | --- |
| SS1 | A database grows across many flush cuts and compactions | Resident holder bytes stay within §2.3's bounds at every step. Every read at every cut equals the oracle. `Announce` bytes and install reads do not grow with size | `hydrate_` path re-enabled |
| SS2 | Crash matrix of a flush cut: after each L0 put, after each `Publish`, after the pages, before and after `Announce`, before trim | Recovery equals the fold of `H`. No catalog names a missing object. Orphans are collected | `admit` accepts an `Announce` with `lastWrite > flushed`: rows are lost after trim |
| SS3 | Duplicated, slow, crashed and zombie workers; a worker partitioned from the holder | CL-15 verdicts; orphans collected; holder never fenced | the writer skips RK `create` (B4 N4) |
| SS4 | Object store `SlowDown`, 5xx, latency and conditional conflicts during flush and compaction | Retries in the lane. Only `Overloaded` refusals. No ack lost. Memory within budget | `admit_bytes` after append (refusal with an effect) |
| SS5 | Zombie holder still putting objects | No reachable name changes bytes | overwrite-capable put |
| SS6 | Park and wake storm | No data-class `get` before `Writable`; catch-up within `U`; first `assign` > `t_through` | `t_through` omitted from `σ` |
| SS7 | Reader at an old cut across compaction, GC, a floor advance and an ERASE; a long renewing Flight reader | Never `missing-object` (Gap 1); answers or `erased-under-view`/`basis-retired` only | a lifetime on sessions |
| SS8 | Fork tree: children compact and detach; a child holds an old cut; a parent ERASE is inherited; the child is disposed | No name reachable in either database is deleted (FP-3); parent files become grantable after release (FP-4); zero bytes copied at fork | a child `retain` by closure walk; push release |
| SS9 | ERASE during a flush cut, during a compaction planned before it, and in a fork domain | `ErasedSincePlan`; by `δ + P` no file, page, cache, live row or fragment yields material | live index not flushed before `δ`; mask taken from inputs only (B4 N8) |
| SS10 | Majority loss after a flush cut, with archive recovery (EGL EG13) | Root plus archive suffix equals the fold; declared loss only above the cut | — |
| SS11 | Adversarial IIDs: partition boundaries and filter collisions | `Resolve` equals full-state resolution (PL-3); uniqueness holds | probe and build positions differ |
| SS12 | Compaction outage: all workers down, then node slots saturated | `CompactionBacklog` for the affected database only; exact reads | Level-0 gate removed: L0 count unbounded |
| SS13 | A constant-size database over long churn | `dom life` and ledger size stay within CB-4 | `Removed` disabled |
| SS14 | Forged ledger: a reader credential writes a grant naming a live file, and erases another session | No delete; `Fault{ledger-tampered}`; the victim reader fails closed | delete shell accepts unsigned grants |
| SS15 | Rolling codec deploy: a worker writes a codec readers lack | Readers refuse `codec-unsupported`; outputs outside the `{current, previous}` window are refused (OD-LF-7) | accept any codec |
| SS16 | (OD-ST5) A feed cursor far below the trim floor | Pages equal `changes` from `H`; keeper bytes unaffected | serve from files with CL-5-dropped pieces counted as changes |

### 5.2 Native differentials (`cargo test --locked -p <crate> <filter>`, local runs)

- `-p rtdb-index catalog_bounded`: random record sequences, landed fold against bounded fold (CB-2, CB-3), with the Lean oracle.
- `-p rtdb-index live_suffix`: FL-1 at every step.
- `-p rtdb-trie select_point`, `-p rtdb-format bloom`: exhaustive over small IID domains, random over large ones. The false-positive rate is reported, never gated.
- `-p rtdb-fold image_complete`; `-p rtdb-temporal time_map`; `-p rtdb-reclaim fork_pull`.
- `-p rtdb-storage create_only`: `MemoryStore` refuses a second create, and the S3 adapter maps `412` to `Exists`.
- `-p rtdb-maintenance refinement`: B4 E1/E2, extended with flush jobs from the log.
- **Migration differential:** `BranchIndex` against the new representation on recorded Multi traces. `answers` must be equal at every cut; bytes may differ.

### 5.3 Measured only, never gated (R2)

- read amplification per lookup;
- cache hit rate per database (D5.5);
- flush and compaction throughput;
- wake time to first commit with a cold cache;
- object-store requests per write;
- the fork detach backlog;
- noisy-neighbour latency under fair-share policy.

---

## 6. Owner steps (infrastructure; exact content; no lane edits infra, Terraform, deploy or `.github`)

These refine EGL OS3, OS5 and OS9.

**Object layout:**
- `<bucket>/<hash(db)>/<incarnation>/obj/<producer>/<seq>` for data files, catalog pages and system-table files;
- `<bucket>/<hash(db)>/<incarnation>/ledger`, the one CAS object (DEC-R3).

| Id | Step | Exact content |
| --- | --- | --- |
| **OS-ST1** | Data bucket policy and lifecycle (amends OS5) | **Bucket policy statements:**<br>(1) `{"Sid":"CreateOnlyData","Effect":"Deny","Principal":"*","Action":"s3:PutObject","Resource":"arn:aws:s3:::<bucket>/*/*/obj/*","Condition":{"Null":{"s3:if-none-match":"true"}}}`<br>(2) `{"Sid":"ConditionalLedger","Effect":"Deny","Principal":"*","Action":"s3:PutObject","Resource":"arn:aws:s3:::<bucket>/*/*/ledger","Condition":{"Null":{"s3:if-match":"true","s3:if-none-match":"true"}}}`<br>(3) `{"Sid":"DeleteHolderOnly","Effect":"Deny","Principal":"*","Action":"s3:DeleteObject","Resource":"arn:aws:s3:::<bucket>/*","Condition":{"ArnNotLike":{"aws:PrincipalArn":"arn:aws:iam::<account>:role/rtdb-holder"}}}`<br>**Lifecycle:** one rule, `{"ID":"rtdb-abort-mpu","Status":"Enabled","Filter":{"Prefix":""},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}`. The age is configuration and only needs to exceed the longest upload. There is no `Expiration` rule on any prefix: deletion happens only by grant.<br>**Versioning:** disabled.<br>**Sandbox check:** on a sandbox bucket, confirm that statement (1) denies a `CompleteMultipartUpload` without `If-None-Match`. If it does not, add a deny on `s3:PutObject` for multipart completion without the header, or the engine refuses multipart for data files. |
| **OS-ST2** | Three roles with session policies at bind or dispatch (amends OS5) | `<p>` = `arn:aws:s3:::<bucket>/<hash(db)>/<incarnation>/*`. `<F>` = the same ARN for each ancestor in `fork_domain(d)` (X37). `<C>` = the `…/ledger` ARN of each live fork child. Session tags `db`, `incarnation`, `producer`.<br>- **`rtdb-holder`:** `s3:GetObject` on `<p>`, `<F>`, `<C>`; `s3:PutObject` and `s3:DeleteObject` on `<p>`;<br>- **`rtdb-worker`:** `s3:GetObject` on `<p>` and `<F>`; `s3:PutObject` on `…/<incarnation>/obj/${aws:PrincipalTag/producer}/*` and on `…/<incarnation>/ledger`; `s3:AbortMultipartUpload` on `<p>`; no `s3:DeleteObject`;<br>- **`rtdb-reader`:** `s3:GetObject` on `<p>` and `<F>`; `s3:PutObject` on `…/<incarnation>/ledger` only.<br>No role has KMS permissions: unwrapping goes through RTDB's `KeyService` over mTLS (OS4). Trust policy: the node role and the worker instance profile, with `sts:TagSession`. |
| **OS-ST3** | Worker pool per cell (OD-ST6) | One ASG `rtdb-workers-<cell>` from the node launch template with `--role worker`.<br>- Its instance profile may assume only `rtdb-worker`.<br>- No scale-in protection: workers are stateless. Minimum size is configuration and may be zero.<br>- Scaled on the cell's compaction-backlog metric by the cell controller (Bijection `external/control`, read only, as OS9).<br>- OS3 gains the certificate template role `worker`. Network: inbound only from the cell's nodes, over mTLS. |
| **OS-ST4** | S3 request metrics | `aws s3api put-bucket-metrics-configuration --bucket <bucket> --id rtdb-all --metrics-configuration '{"Id":"rtdb-all"}'`, so `5xxErrors`, including `SlowDown`, and latency are visible for the SS4 class in production. |
| **OS-ST5** | Local NVMe cache on nodes and workers | In both launch templates, mount the instance store at `/var/lib/rtdb/cache` (`mkfs.xfs` at first boot; contents discardable). Set `storage.disk_cache.path` to it. It is a cache, never durable state. |

---

## 7. Implementation steps

**Rules:**
- **R1 order.** No step lands before gate G0: EGL RD1 and RD2 (Multi compiles and passes its tests), RD3 and RD8 phase 1. Within D5/D6, EG-W3 (bounded holder) comes before EG-W4 (workers, forks, create-only).
- **Decision timing.** OD-ST3 changes the `Publication` record, the catalog state and the `Entry` sum. Decide it before B4 S6's Rust and proto land (B4:600; `index/src/catalog/` has only `catalog.rs`, the old `TableCatalog`), so they change once. The work order is unchanged.
- **Ownership.** File ownership decides who implements. A path outside a lane's brief is a **request** to its owner. Multi-lane paths wait on OD-EG8.
- **Evidence.** Every gate is a local run, recorded with the landed `origin/main` SHA and the lane report naming the commands and outcomes.

| Step | Work | Files (owner) | Depends on | Gate |
| --- | --- | --- | --- | --- |
| **ST-0** | Readiness for the touched crates | per owner | RD1, RD2, RD3, RD8, OD-EG8 | `cargo check --locked` and `cargo test --locked` for `-p rtdb-{index,trie,maintenance,fold,reclaim,storage,s3,temporal,tx,db,node}`, logged per commit. Today `implementation-status.json:7-9` is `not_run` |
| **ST-1** | `Entry::Removed` in the history and its Rust mirror | `verification/rtdb/RTDB/Core/History.lean`, `types/src/kernel.rs` (**request → r-w1-core**) | OD-ST3 | `lake build RTDB.Core`; L2 still proved; `cargo check -p rtdb-types` |
| **ST-2** | Lean CB-1–CB-6, FL-1–FL-5, PL-1–PL-3, PR-1–PR-2 and controls | `RTDB/Repr/{Catalog,Catalog/Bounded,Catalog/Pages,Flush,Lookup,Controls}.lean`, `RTDB/Reclaim/Compaction.lean` (r-w5) | ST-0, ST-1 | `lake build RTDB.Repr RTDB.Reclaim.Compaction`; CL-12–CL-21 still prove; each control proves its counterexample; axiom audit. r-w5 is `BLOCKED` today on six lanes and W8 |
| **ST-3** | Lean TM-1 | `RTDB/Repr/Temporal/TimeMap.lean` (r-w4-temporal) | ST-0 | `lake build RTDB.Repr.Temporal.TimeMap` |
| **ST-4** | Lean TM-2, FL-4 signature, `image_complete` clause | `RTDB/Recovery/{Image,Install}.lean` (r-w2-fold) | ST-0 | `lake build RTDB.Recovery`; `announce_with_unflushed_tail` refutes |
| **ST-5** | Lean FP-1–FP-4, CO-1 and controls; `RTDBReclaim.tla` configurations | `RTDB/Reclaim/{ForkPull,Safety}.lean`, `verification/tla/RTDBReclaim.tla` config (r-w3-reclaim) | ST-0, OD-ST4 | `lake build RTDB.Reclaim`; TLC `NoRemovedLive` and the fork configuration. r-w3-reclaim is `BLOCKED` today |
| **ST-6** | Rust and Verus: bounded `publish` with `Removed`, `lastErase`, `lastWrite`; `applied` deleted; paged catalog and Merkle digest; `pressure.rs` | `index/src/catalog/{publish,pages,pressure}.rs`, `index/tests/catalogs.rs`, `verification/verus/catalog_publish/**` (r-w5); proto `Publication`/`Removed` registration in `format/proto/**` (**request → r-w2-replication**) | ST-2; B4 S6 | `-p rtdb-index catalog_bounded publish pages pressure`; `run_area.py catalog_publish` with its control failing |
| **ST-7** | `iid_filter` in `summarize`; `select_point`; Bloom area | `trie/src/metadata.rs`, `verification/verus/page_summary/**` (r-w5); `format/src/bloom.rs`, `verification/verus/bloom_filter/**` (**request → r-w2-replication**) | ST-2; B4 S12 | `-p rtdb-trie select_point metadata`; `-p rtdb-format bloom`; both controls fail |
| **ST-8** | Live-index laws and the reservation at admission | `index/src/live.rs` (**request → r-w4-query**); `verification/verus/live_iid_contents/**` (r-w5) | ST-2 | `-p rtdb-index live_suffix`; `run_area.py live_iid_contents` |
| **ST-9** | `admit` clause, `t_through` in `CatalogMetadata`, `σ_cat` = top digest, WK1 signature | `fold/src/{install,digest}.rs` (r-w2-fold); `codec` area entry for `pages.rs` | ST-4, ST-6 | `-p rtdb-fold image_complete install digest`; `run_area.py fold codec` |
| **ST-10** | `rtdb$batches`, `time_map::lookup`, `rtdb$receipts`; `TransactState` over `LiveIndex` and `Snapshot` (one `Apply`) | `temporal/src/time_map.rs`, `tx/src/transact.rs`, `tx/src/transact/receipts.rs` (r-w4-temporal) | ST-3, ST-6–ST-9 | `-p rtdb-temporal time_map`; `-p rtdb-tx system_time receipts` |
| **ST-11** | `fork_edges`, the foreign `retain` refusal; the ledger's `foreign_refs` field | `reclaim/src/{edges,step}.rs`, `verification/verus/reclaim_kernel/**` (r-w3-reclaim); `storage/src/reclaim/ledger/**` (**request → r-w3-storage**) | ST-5 | `-p rtdb-reclaim fork_pull`; `run_area.py reclaim_kernel` |
| **ST-12** | `put_create_only` with same-producer retry, `cas`, `VerifiedGrant`; signed grants; lane retries; I/O lane as configuration; block cache; collector emits `Removed` after grants | `storage/src/{object_store,remote,remote_catalog,cache,io_lane}.rs`, `s3/**`, `maintenance/src/gc.rs`, `store/src/gc.rs` (r-w3-storage); replay of `Removed` in `replication/**` (**request → r-w2-replication**) | ST-1, ST-6, ST-11 | `-p rtdb-storage create_only ledger`; `-p rtdb-s3 retry`; `-p rtdb-maintenance gc`; `-p rtdb-replication removed`; SS14 control fails. r-w3-storage is `BLOCKED` today |
| **ST-13** | Default-mode wiring: `block_needs_cut` drives the flush cut; `admit_bytes` gate | `replication/src/driver.rs` (**request → r-w2-replication**) | ST-6, ST-8 | `-p rtdb-replication flush admission` |
| **ST-14** | Worker loop and job hand-off | `maintenance/src/{worker,job}.rs` (r-w5) | ST-12 | `-p rtdb-maintenance worker jobs` with duplicate, zombie and crash fixtures |
| **ST-15** | **Multi switch** (OD-ST1): holder on `LiveIndex` and the catalog; flush cuts; `admit_bytes`; delete X2–X4, X15 | `db/src/multi/**` (new `flush.rs`), `server/src/multi/**`, `multi/**` (**request → Multi lane or transferee, OD-EG8**) | ST-6–ST-14; LF step 16 | LF D5 cross-mode differential equal; `git grep -n 'BranchIndex\|hydrate_cold_sql\|RunPack::build\|JOURNAL_CHECKPOINT_RECORDS\|branch_snapshot' -- rust/crates/db rust/crates/node` is empty; SS1, SS2, SS6 pass and their controls fail |
| **ST-16** | Multi serving and forks: page scan, `RootTable` caches, paged ranked files, worker role and node-slot fallback, `submit(Pub)` endpoint, forks per §2.11, pull wiring, delete X5, X6, X9–X12 | `node/**`, `db/src/multi/{ranked,pin}.rs`, `multi/src/{process,application}/**`, `lineage/**` (**request → Multi lane**); `query/src/branch_snapshot.rs` deletion (**request → r-w4-query**) | ST-15, ST-11, ST-14 | `-p rtdb-node --features multi serving fork`; SS3, SS7, SS8, SS12 |
| **ST-17** | Delete `BranchIndex` and in-database branches (OD-ST2) | `index/src/branches.rs` (r-w5); `index/src/branches/**` except `visibility.rs` and `custody*` (**request → r-w9-retire-docs**); `π_L` re-pointed (**request → r-w4-query**); `rtdb.v1` branch selector (**request → Multi lane**) | ST-16 | `cargo check --locked` on every crate that `git grep BranchIndex` finds; absence gate |
| **ST-18** | D12 scenarios SS1–SS16 and their controls; P-ST1 relation in UL6 | `simulation/**` (**request → r-w2-replication**); `RTDB/System/Trace/**`, `verification/rtdb/system/**` (r-w10-trace); `RTDB/System/{Params,Compose}.lean` (r-w10-system, TB-2); Multi fakes (**request → Multi lane**) | throughout | every scenario runs; no seed fails; each control fails |
| **ST-19** | (OD-ST5) `changes` from files below the trim floor; CF-1 | `fold/src/changes/**`, `RTDB/Read/ChangesFiles.lean` (r-w2-fold) | ST-10 | `-p rtdb-fold changes`; SS16 |
| **ST-20** | Doc rows: B4 C-A6 discharged by FL-2; RK N13/S13 by FP; G5.8 floor (if OD-ST5); Gap 1 row closed (`dev/doc/rtdb-multi-bijection.md:236`) | `verification/kernel/{2-reclamation,4-compaction}.md`, `README.md` G5 text, `dev/doc/**` (**request → r-w9-retire-docs**); NOTE (owner, OD-EG10) | ST-2–ST-19 | `git grep -n 'live-index boundary' -- verification/kernel/4-compaction.md` names FL-2 |

**Order:**
- ST-1–ST-5 in parallel after ST-0.
- ST-6–ST-9 after ST-2.
- ST-10 and ST-11 next.
- ST-12–ST-14.
- ST-15, ST-16, ST-17 in sequence.
- ST-18 grows throughout.
- ST-19 after its decision.
- ST-20 trails.

**What changes for in-flight work:**
- **r-w5-compaction** (B4 S6, `catalog_publish`, landed `Repr/Catalog.lean`):
  - add no invariant, test or Verus `ensures` that relies on `applied`, on an `erased` list, or on `life` holding every name forever;
  - treat `Removed` as a pending `Entry` kind until OD-ST3 is decided;
  - B4 S9 is withdrawn under OD-ST1.
- **r-w1-core:** reserve `Entry::Removed`. X2 requires it to name its fold.
- **r-w3-reclaim:** model `Fork` release as the parent's pull, never a child-side write. RK S13 is re-scoped to §2.11.
- **r-w3-storage:** keep `compare_existing` only behind the same-producer digest rule. `delete` takes `&VerifiedGrant`.
- **r-w2-fold:** keep `install` free of data-file handles while landing the LF steps.
- **r-w4-query:** `live.rs` gains kernel calls only.
- **r-w4-temporal:** `tx` work targets `TransactState` over `LiveIndex` (`tx/src/transact.rs`).
- **Multi lane** (inactive; U23 moratorium, RTD:34): no new uses of `RunPack::build`, `hydrate_cold_sql`, `JOURNAL_CHECKPOINT_RECORDS`, `transfer_fork`, `max_snapshot_lifetime` or in-database branches.

---

## 8. Owner decisions

| Id | Decision | Options | Recommendation and reason | What changes for in-flight work |
| --- | --- | --- | --- | --- |
| **OD-ST1** | **Multi adopts the engine's representation now, with no interim.** Ends OD-LF-6's interim (a) (LF:657-661) and B4 S9 (B4:603) | (a) Interim: B4 S9 makes the `RunPack` a `Publish` and keeps `BranchIndex` until LF 16, or pages `BranchIndex`.<br>(b) Move Multi directly to `index::live`, the catalog and `publish` | **(b).** (a) builds and proves a second representation, then deletes it. Two engines double G4's and G8's refinement obligations (LF:661). Default mode already flushes incrementally under a memory budget | B4 S9 is withdrawn. LF step 16's Multi part absorbs it. The Multi lane's `cold_sql`/`sql_checkpoint` work stops |
| **OD-ST2** | **In-database branches become sharing forks.** Changes the `rtdb.v1` surface (`branch` on `Put`/`Delete`/`Erase`) | (a) A branch is a fork (X37) with its own incarnation and root.<br>(b) Keep branches as a catalog dimension inside one incarnation | **(a).** Bijection already treats branches as RT forks (BJR:167; BJ-SR:189). (b) puts a second visibility dimension into every page, summary and merge law, and a second sharing mechanism beside `Fork` | `rtdb.v1` `branch` becomes an incarnation selector. ST-17 deletes `BranchData` |
| **OD-ST3** | **Bounded catalog fold.** Adds a non-batch `Entry::Removed{names}` (RK's grant mirror). Deletes the landed `applied` list in favour of B4's own `life`-based `AlreadyApplied`. Replaces `erased` with `lastErase`. Adds `lastWrite`. Restates CL-15's retry clause as "`AlreadyApplied` or a typed refusal, no change" | (a) As designed.<br>(b) Prune from ledger state with no record.<br>(c) A window `W_pub` with `PlanExpired` ([P]).<br>(d) Leave the lists unbounded | **(a).** (b) breaks A-det: the catalog must be a function of `H` (B4:50 DEC-C3). (c) refuses long jobs on busy databases and puts a parameter into `H`. (d) breaks EG5.6, and with it EG14.4. **Decide before B4 S6's Rust and proto land** | r-w1-core adds the kind (ST-1); r-w5 amends `Catalog.lean` (ST-2) and builds S6 once (ST-6); r-w2-replication merges `TriesDeleted` (ST-12) |
| **OD-ST4** | **Fork release by pull.** Fills RK N13/S13 (RK:512, 614) | (a) The child publishes `foreign_refs` in its own ledger; the parent pulls it into its `Fork` target; foreign names enter child roots only on the fast path (FP-2).<br>(b) The `Fork` target stays fixed until the child is disposed.<br>(c) The child writes the parent's ledger | **(a).** (c) breaks X37 and RL-13's single writer. (b) is safe, but a long-lived fork pins every parent file it ever saw until disposal | r-w3-reclaim: ST-5, ST-11; r-w3-storage: the ledger field; Multi lane: wiring (ST-16) |
| **OD-ST5** | **Serve the change feed below the trim floor from files.** Changes G5.8's floor from `max(trimFloor, historyFloor)` to `historyFloor` (RTR:125; X29) | (a) Keep G5.8: a cursor that outlives `L` holds an RT `Hold` on log positions (BJ-SR:188).<br>(b) Serve from catalog files and `rtdb$batches` (CF-1) | **(b).** Under (a), every lagging feed reader becomes keeper bytes. In a tail-only log (EG13), with a stream quota (P-ST1), a slow consumer could then fill the stream and stop its own database's writes. (b) reuses the read path and X29's basis rule unchanged | r-w2-fold (ST-19); r-w9 (G5.8 text). Bijection's feed cursors may then drop their position `Hold`s (a Bijection lane follow-up, not required) |
| **OD-ST6** | **Where compaction runs, and its trust.** Workers are a role of the node binary, trusted as compute under EA7, with per-incarnation, per-producer credentials | (a) Node slots only ([M]).<br>(b) A per-cell elastic pool with node slots as fallback ([O]).<br>(c) A regional service ([P]) | **(b).** A Multi node serves many holders, so compaction in node slots competes with their serial paths (NOTE:365-368). Per cell keeps the cell as the failure boundary. The fallback means compaction never depends on the autoscaler. A worker credential cannot delete (OS-ST2). **Consequence to accept:** a compromised worker can write a wrong merge for its one database (EA7). Re-checking a merge costs as much as running it | OS-ST2, OS-ST3. Multi lane: worker role and fallback (ST-16). r-w5: `worker.rs` (ST-14) |
| **OD-ST7** | **The root is a paged Merkle catalog, and `σ_cat` is its top digest.** Refines X34's encoding ("table → object digests", RTR:77) under U20(b) (RTD:31). The covered content is unchanged | (a) A flat digest over table → object digests, `O(live files)` per `Announce`, install and fork.<br>(b) Pages with a Merkle root | **(b).** Under (a), wake, failover and fork cost grow with the number of live files, and so with data size, which fails EG3.3, EG7.1 and EG14.3. The `Announce` field stays one digest | r-w5 `pages.rs`; r-w2-fold `codec` and `σ` (ST-6, ST-9) |
| **OD-ST8** | **Guarantee text.** EG5.2 becomes: "one flush writes only what was absorbed since the previous one, and an `Announce` writes only the catalog pages that changed; no full image exists". EG5.1 adds "catalog page cache". New EG5.6: "a database's catalog root and reclamation ledger are bounded by its live names, live roots and retired-but-ungranted names; neither grows with history length" | (a) Amend EG5.<br>(b) A new EG23 ([O]).<br>(c) Leave it implicit | **(a).** The property is real and invisible until years into production, so it needs a stated clause and the SS13 control. EG5 already owns holder bounds, so it needs no new id. D5.4's size-ratio rule has no object | `00-guarantees.md` EG5 text (owner) |

**Decisions this boundary depends on and does not re-decide:**
- OD-EG8 (who owns ST-15 to ST-17);
- OD-EG3 (keeper forgetting; P-ST1 bounds the tail side);
- OD-EG9 (locality key as a layout parameter, §2.5);
- OD-EG10 (NOTE wording: "versioned, content-addressed root", "pins with leases", "one key per erasure unit");
- settled B4 OD-CK3 and OD-CK7;
- RK DEC-R3, DEC-R12/U5 (`K = 2`) and DEC-R18;
- RTD U8 (sharing forks within one tenant);
- RTD U20.
