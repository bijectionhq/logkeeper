# Logkeeper kernel: the unified design

> **Historical.** A rev-3 design record. The Lean `Kernel`, `Contract`, `Takeover`,
> `Liveness` and `Time` models, the import rules and the wave gates it names were deleted on
> 2026-12-04. The current Lean model is [`Logkeeper.Ideal`](../lean/README.md) and the
> current evidence is [`formal-inventory.md`](../formal-inventory.md).

2026-12-02, revision 2. Snapshot: Logkeeper `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`,
read-only). Nothing was built.

**Revision 2** answers the three critiques in `verification/kernel/drafts/`
(`critique-soundness.md` = **CS-S*n***, `critique-minimality.md` = **CM-*n***,
`critique-executability.md` = **CE-***). Section H lists every finding and its resolution. The
largest changes are:
- **Baseline.** `origin/main` is now `60294046`, 18 commits past the snapshot, and adds managed
  writer grants that RTDB `origin/main` already pins and calls (`rust/Cargo.toml:59-60`). The
  wave is re-based on the `main` SHA current at launch, and grants get an owner decision (U0).
- **Kernel.** Records are payloads, not digests (X20). `step` binds the ballot to the transport
  identity (X24). `Join` checks membership by key equality and admits repairers (X23). `Discard`
  becomes a kernel request (X22). `Observe` runs the named-ensembles loop (X21). `Accept` carries
  the floor (X27). Contract refusals are decided by the holder (X25). `attachment` leaves the
  kernel (X26).
- **Wave.** A strangler on `main` replaces the `kernel/cutover` integration branch: new modules
  land beside the old ones, one switch step (S) flips the dispatch, and one retirement step (R)
  deletes the old path (G.1, U23). The legacy Lean model moves to `Logkeeper/Legacy/` in Phase 0.

This document unifies six converged inputs into one design:

| Tag | File | Scope |
| --- | --- | --- |
| **GL** | `verification/kernel/00-guarantees.md` | Guarantees G1–G14, assumptions, OD-1…OD-10 |
| **B1** | `verification/kernel/1-authority.md` | Seal, recovery, reconfiguration (OD-A1…A8) |
| **B2** | `verification/kernel/2-takeover.md` | Takeover, custody, repair, liveness (OD-T1…T12) |
| **B3** | `verification/kernel/3-history.md` | Authenticated history (OD-H1…H11) |
| **B4** | `verification/kernel/4-durability.md` | WAL-to-reply durability (OD-D1…D6) |
| **B5** | `verification/kernel/5-contract.md` | The contract as top specification (OD-C1…C8) |

Other citations: **TJ** `verification/target-journal.md`, **FI** `verification/formal-inventory.md`,
**RTDB §n** `git -C ../rtdb show origin/main:dev/doc/rtdb-multi-writer-driven.md`.

Each boundary design names a correct kernel for its own boundary. Read together, they disagree
in 19 places: shared state, the same function written twice, a mechanism one boundary keeps and
another deletes, and the wire format. Section 0 settles each one. Sections A–G then state the
single result: one guarantee list, one kernel, one Lean hierarchy, one Verus/link plan, one
list of deletions, one list of owner decisions, and one implementation wave. Section H records
how revision 2 answered each critique finding.

---

## 0. Cross-boundary resolutions

Each row records a conflict between boundary designs, the decision, and the reason for it. A
decision that changes a product guarantee is also listed in section F.

| # | Conflict | Decision | Reason |
| --- | --- | --- | --- |
| X1 | **Authentication: in acceptance or out.** B1 has `Join` verify an authority. B3 removes every signature from acceptance (HK4) but keeps `may_admit`. B4 replaces the admission signature with a durable acknowledgement (D18). | **Out of every acceptance path, mandatory as output.** Three consequences. (1) The keeper `step` reads no signature, key or certificate. `Join` carries only the genesis (checked by `H(genesis) = stream`), and the holder fills the learner by `Accept` from 0, links included. (2) The keeper's only cryptographic act is `attest`: an output computed after the round's sync and released through the same gate as replies (B3 §2.1, B4 G10-K). (3) The joiner's "I hold everything" is its durable `Accepted` reply, released only once its leaves are durable (B4 D18). That reply is the barrier's trigger (B1 D3). `may_admit` is deleted as a separate predicate. | Today `Create` carries `roster: Vec<CertifiedLink>` and `Join` carries an `Authority` (`src/stream/wire.rs:102-110`) that the keeper verifies. B1 needs the learner's log, not a proof of it. Under A-writers the joiner's content comes from the honest holder's `issued` prefix, and the writer verifies the authority before it proposes (G9). With signatures out, every G1–G9 theorem is crypto-free, and HK4 (no `Attest.Crypto` import under `Kernel/`) becomes a build check. B1 §4.2's open obligation, that keepers hold a verified roster, also goes away (X3). |
| X2 | **Ballot and `Seal` link body.** B1 has `Ballot{epoch, identity, proposal}` and a link body `{epoch, proposal}`. B2 has a promise with `tenure` and a link body `{epoch, tenure}`. B3 has the link body `proposal ‖ identity`, with the epoch in the link header. | `Ballot = {epoch, identity, proposal, tenure}`. Ballots are ordered by epoch only; equality is on all four fields. The `Seal` link body is `proposal:u128 ‖ tenure:u8`; the epoch is in the link header (B3 §2.3). Identity is not stored. | The proposal is RTDB A7's seal identity (B1 OD-A5). With the tenure in the link, any verifier can check B2's K4 (custody changes no record) from the chain. Identity is audit data for transport logs. |
| X3 | **Where zones come from for the domain rule.** B1 checks the domain rule at the keeper (K6), but keepers hold no zones (B1 fact 13) and no anchor (B2 row 7). B3 fixes each slot's zone at entry, from `roster(roster_at)`. | **The zone travels in the committed chain.** Each genesis member and `Reconfigure { slot, member, zone, roster_at }` carries its zone. The keeper checks the rule syntactically over the zones in its log, with one shared `domain_ok`. Verifiers also check that `zone` and `member` equal `roster(roster_at)[keeper]` (B3 HV1, HV13). | The keeper's rule then needs no roster and no anchor. The roster binding stays verified (OD-H4). Under A-writers a writer does not lie about zones. If a writer does, the stream stops verifying, so it fails closed. |
| X4 | **Four copies of chain interpretation.** B1's `authority.rs` has `gov`, `voters`, `epoch_at` and `valid_next`. B3's verifier has `epoch_of`, `step_rule`, `domain_ok` and `head_fits`. B2 uses `spare` with the domain rule. B4 has the keeper's `publication_cut`. | **One module, `history/src/kernel/authority.rs`**, containing `majority`, `gov`, `voters`, `epoch_at`, `valid_next` (one slot, distinct members, `domain_ok`, the seal epoch rises, `Reconfigure`/`End` keep the epoch, `End` rules), `domain_ok`, `cut_ok` and `rank`. The verifier's `step_rule` is `valid_next` plus the cryptographic conjuncts. `placement::spare` calls `domain_ok`. The keeper's attest calls `cut_ok`. | One Lean definition and one Verus area (`kernel_authority`). Keeper, proposer, verifier and placement then cannot drift apart. |
| X5 | **The cut: one index, or a pair.** B1 uses one entry-index `cut` on the wire. B3 signs `Committed{size, link}`. | The kernel and the wire use one entry index. The history layer encodes the pair with `cutOf(log, i) = (|records(log[..i])|, |links(log[..i])|)`, and `cut_ok` is its inverse. Both live in `Kernel/Entry.lean`. | B1 D7 and B3 "CutOK home: Kernel" agree once the encoding is a function. |
| X6 | **Keeper request set.** B1: `Join`/`Promise`/`Accept`/`Fetch`, with `Trim` beside them. B2: `Seal{tenure, chain_head}` and `Check{epoch}` as a holder confirmation. B3: `observe`/`Check` replies carry a share. B4: `Lose` exists only inside the WAL. | **Seven kernel requests** (revision 2: X22–X27): `Join{genesis, role}`, `Promise{b}`, `Accept{b, start, entries, cut, floor}`, `Fetch{b, from, max}`, `Trim{b, through}`, `Observe{b?, after_link}` and `Discard{b}`. `Observe` with `b` equal to the keeper's promise is the holder confirmation (OD-T5). Its reply carries the keeper's share over its committed head. `Lose` is internal. | B2's `chain_head` exists only for `Stale`, which B1 deletes (X7). B2's `Check{epoch}` and B3's `observe` are the same request. |
| X7 | **`Stale`.** B1 deletes it (OD-A2). B2's `decide_seal` still evaluates `Stale` second in its order. | **Deleted.** The refusal order is `Gone`, `Unauthorized`, `Fenced`, `Active`. | B1 fact 7 holds that safety never rested on `Stale`. B2's guard does not depend on it. |
| X8 | **The seal machine's files.** B2 extends `proposer/recovery.rs` and `writer/decision.rs`, which B1 deletes. | B2's `tenure`, `Active` handling and measure go into B1's `Seal` (`proposer/seal.rs`). `reports_active` goes into the shared classifier (X9). B2's keeper laws go into `kernel_keeper`. | One machine. B1's file plan wins. |
| X9 | **Outcome classification is written three times.** B1 has `Holder::outcome` and `fenced_current`. B2 has `reports_active`. B5 has `contract_outcome` in `proposer/outcome.rs`. | **One pure module, `src/stream/proposer/outcome.rs`**, used by `Seal`, `Holder` and `Observe`. It maps per-ensemble replies to `Ok`, `Fenced{current, tenure}`, `Unauthorized`, `Ended`, `Active` or `Unavailable`. It enforces one quorum rule for definite results (CR2), with one exception: `Ended` from a keeper whose committed prefix holds `End`. Verus area `kernel_outcome`. | Each of the three was a partial copy of the same decision. |
| X10 | **What follows `End`, and what `seal` returns after it.** B1 (OD-A4): only `Seal` and `Reconfigure` links, and the contract `seal` returns `Ended`. B3 (OD-H5): `Seal` and `Reconfigure`. B5 (OD-C6, S14): `seal` and `trim` remain allowed, and deletion is `end` then `trim`. GL OD-4: `end(s, e) -> Lsn`. | **`end(stream, epoch, size) -> ()`, conditional on `size = head`. After `End`, only `Seal` and `Reconfigure` links commit. Contract `seal` returns `Ok(size)`, and `View.ended = true`. `trim` is allowed.** | Deletion is `end` followed by `trim(size)`. If the writer that ended the stream crashes before trimming, only a new seal can trim (B3 OD-H5). If `seal` returned `Ended`, that ended stream could never be trimmed, so B1's choice is overruled. RTDB's need ("rejects every later append") holds through KL17. |
| X11 | **Who answers B5's question about adoption.** | **Adoption occurs.** B1 L14 (`adopted_is_committed`) and the `Holder` rule "an entry a later seal adopted reports `Ok`" make it reachable. B5 H5 is therefore required. W1 proves witness KL20. | B5 OD-C3 asked boundary 1 to settle this. |
| X12 | **`Fenced.current`.** B1 G2.7 defines it as the maximum promise in the fencing majority's replies. B5 H6 makes it a hint. B2 adds the tenure. | `Fenced{current, tenure}`: `current` is a witnessed promise epoch at least the requested epoch, and `tenure` is that promise's tenure. B1's law (KL10) implies B5's H6. | They are compatible. B1 states the implementation and B5 the contract. |
| X13 | **`View` fields.** GL G5: `{head, floor, epoch, proposal, retained_bytes}`. B2: adds `tenure` and an advisory `idle_ms`. B5: `{head, floor, epoch, tenure, mine, ended, retained_bytes, quota}`. | **The contract `View` is B5's, without `quota` (U6(d), CM-13).** The wire `Observed` reply also carries `idle_ms` (advisory, used by B2's pre-filter) and `promised`. Both stay on the wire only. | `mine` keeps sessions opaque. `idle_ms` is not a contract concern. |
| X14 | **Per-stream parameters.** B2 puts `quiet_ms` in the genesis (OD-T2). GL OD-9(b) puts the quota in the genesis. B5 `Limits` has `maxRecord` and `maxBatchBytes`. B3's genesis format has `n`. | **One `Params` block in the genesis:** `{n, quiet_ms, quota_bytes, max_record_bytes, max_batch_bytes}`, with protocol floors `QUIET_MIN_MS` and `n ≥ 3` odd. Every member enforces the same values, and verifiers read them from `VerifiedChain`. | One placement rule for every per-stream parameter. A per-keeper limit could disagree across members (GL OD-9). |
| X15 | **Loss and departure.** B1 has a `live: bool` flag. B4 has `Life = Live | Gone` with `Lose(s)`. B4 also notes that `forget` keeps the chain for chain reads (B4 §0.3). B1 needs departed keepers to serve `Chain` for locate (B1 D4). | **`Life = Absent | Live σ | Departed{chain} | Gone`.** Only `Live` votes. `Departed` serves chain reads only, and is locate's verifiable source once `Stale` is gone. `Gone` answers `NotFound` to everything and is absorbing. | B1's `live` is `Life = Live`. B4's `Gone` and `Departed` stay distinct, as B4 requires. |
| X16 | **Activity, `touched` and the durable image.** B2 has `touched` reset by granted promises, admitted entries and holder confirmations. B4 (D9) moves `touched` out of the durable `σ`. | `step` is pure and returns `(σ', reply, activity: bool)`. The shell keeps `touched` in the volatile `Activity` table, and a restart sets it to now. The guard reads `idle_ms` as a step **input**. | Clocks stay outside `σ` and outside every G1–G9 statement. KK13 (B2 K0) shows the guard only refuses. |
| X17 | **Lean namespaces.** B1 uses `Kernel/*` (with `Live.lean`). B2 uses `Takeover/*` (with `Tenure.lean`) and `Liveness/*`. B4 uses `Kernel/Durable/*`. B3 uses `Attest/*`. B5 uses `Contract/*`. | One hierarchy (section C). B2's `Tenure.lean` folds into `Kernel/Keeper.lean`. B1's `Live.lean` folds into `Liveness/Machine.lean`. | `Tenure` is part of the ballot, and termination is one theorem family. |
| X18 | **Who owns the abstract `lose` action and `vanish`.** B4 specifies them, but places them in B1's and the acceptor's files. | W1 (the Lean kernel) adds `lose` to `Kernel.System` and `vanish` to `DurableAcceptor`, following B4's specification. W3 proves theorem DUR against them. | Disjoint ownership (section G). |
| X19 | **Verus area names and retirements.** | 18 areas after the cutover (section D.3). `stream_keeper`, `stream_writer`, `stream_append_batch` and `stream_append_wire` are retired into `kernel_keeper`, `kernel_outcome`/`stream_proposer`, `kernel_holder` and `stream_accept_wire`. | Each kernel module has one area. |

Rows X20–X29 were added in revision 2. Each settles a disagreement that a critique found
between the boundaries, or between a boundary and this file.

| # | Conflict | Decision | Reason |
| --- | --- | --- | --- |
| X20 | **Record representation and the retry equality** (CS-S3, CE-I-7). B1 D12 makes a kernel record entry its leaf (digest). B4 row 12 compares pack bytes on retry, because "comparing digests would put A-crypto into G3" (`4-durability.md:116`). The contract holds bytes (`5-contract.md:492`). | **The kernel is generic over an abstract `Payload` with decidable equality: `Entry = Record(Payload) \| Link(Link)`.** `leaf : Payload → Digest` appears only at I2 (`Kernel/Interface.lean`), and HInj is used only under `Attest/*`. Lean `Keeper.step` is over the full `Seq Entry`. Rust `kernel::step(σ_meta, &impl LogView, req, ctx)` reads the log through `LogView { len, entry_at, same_payload(i, bytes) }`, which the Verus spec models as a ghost `Seq`. A retry compares bytes (B4's rule). Below the floor a keeper keeps only the leaf: the refinement relation is `concrete.leaf i = leaf (abstract.payload i)` for `i < floor` and byte equality at and above it. A retry below the floor is `Trimmed` (G3), so nothing ever compares payloads below the floor. | Keeps A-crypto out of G1–G6 and G8–G9, lets CAP1 be about bytes (G3, G4, G5 `read`), and makes W2's `step` and W3's planner implement one equality. DU20 covers bytes above the floor. |
| X21 | **`Observe` has no named-ensembles loop** (CS-S1). B1 leaves `Observe` to "observation" (`1-authority.md:120`), and no boundary owns it. A reader holding a `VerifiedChain` lower bound asks an old ensemble and misses a later `Reconfigure`. | **`Observe{b?, after_link}` replies carry the links in `log[after_link..]`, accepted ones included. The `Observe` machine runs the same named-ensembles loop as `Seal`, read-only, through one pure function `authority::named_ensembles(known, replies)` that `Seal` also calls.** KL21 is restated with the hypothesis `known ⊑ C(s)`. | `Seal` is safe in the same schedule only because its loop inspects accepted logs (`1-authority.md:322-325`). One function means `Seal` and `Observe` cannot drift. |
| X22 | **Vote removal outside the kernel** (CM-3). `Discard` today is admitted by verifying a signed authority (`keeper/state.rs:692-737`, `rules.rs:19-26`). X1 removes keeper-side verification, and section E left `Discard` and `forget` outside the kernel. | **`Discard{b}` is a kernel request.** It is admitted iff `Life = Live`, `b` passes `Promise`'s checks (so it fences older ballots), and `(self, key) ∉ gov(genesis, log, \|log\|)` over the keeper's whole accepted log. It sets `promised := b` and `Life := Departed{chain}`. A removed member that missed its removal is first caught up with `Promise b` and `Accept` of the committed prefix. `offline::forget` is modelled as `lose`, so A-loss counts it. `spare` excludes keepers that answer `Departed` or `Gone` for the stream (CS-S12); `Join` on `Departed` stays refused. | A protocol-initiated vote removal must be a kernel transition, or KL1 is proved for a system that does not include it. The condition is syntactic, so P3 ("no keeper step reads a signature") stays true. If `x` accepted any entry after the `Reconfigure` that names it, its log names it and `Discard` is refused. Otherwise no acknowledgement relies on `x`. |
| X23 | **`Join` roles and membership** (CS-S2, CS-S5, CS-S10, CM-2, CM-4, CM-16). B.2 made `Join` writers-only, checked no membership, and had overlapping cases. Today `may_create = named && key_held && !deleted && !departed` (`rules.rs:10-17`). | **`Join{genesis, role: Create \| Learn}`**, admitted for `class ∈ {Writer, Repairer}`. The shell checks `H(genesis) = stream` before `step` (CE-I-6). Cases in order: `Gone` → `Gone`; `Departed{chain}` → `Ended{size}` if the chain holds `End`, else `Departed`; `Live` with `End` in `log[..cut]` and `role = Create` → `Ended{size}`; `Live` → `Joined`; `Absent` with `role = Create` → `Live` iff `(ctx.keeper, ctx.key) ∈ genesis.members`, else `NotMember`; `Absent` with `role = Learn` → `Live` learner. A learner gains a vote only by accepting the `Reconfigure` that names `(self, key)`. | Restores today's membership check as a byte equality (not a signature, so HK4 holds), lets the custodian start a move (G14.2), and gives `create` of an ended stream a definite answer from `Departed` copies (G7). Amnesia under a surviving key is excluded by A-identity, which the keeper enforces mechanically (B.4). |
| X24 | **Ballot identity is unbound** (CS-S4, CM-12). B1 binds `identity` from the transport (`1-authority.md:201`). Today mutations require `owner == identity` (`rules.rs:364-369`). The README's `Ctx` had no identity, and only `Promise` checked the role. | **`Ctx = { identity: IdentityId, class, keeper, key, idle_ms }`.** `Promise`, `Accept`, `Fetch`, `Trim` and `Discard` require `b.identity = ctx.identity ∧ role_allows(ctx.class, b.tenure)`. `Trim` also requires `b.tenure = Writer`. `Observe{b}` counts as activity only if `b.identity = ctx.identity`. `IdentityId` is a fixed-width id that the transport shell derives from the authenticated certificate. Laws are stated over its equality, so no hash property enters G1–G9. | Restores B1's binding and U13(b)'s "checked locally", gives A-fresh a meaning at the keeper, and makes TQ3 the law B2 states. |
| X25 | **Definite contract refusals** (CM-5, CS-S14). G3 lists `Full`, `TooLarge`, `Conflict` and `Trimmed` as definite, but the classifier had no class for them, and keepers with lagging floors could answer `Full` while another accepts. | **The `Holder` decides `TooLarge`, `Conflict`, `Trimmed` and `Full` from `Params`, `issued` and its own floor before it sends anything.** Keepers keep the checks only as backstops. A backstop reply, and the disk-reserve refusal, are `Busy`, which `outcome` classifies as `Unavailable`. `Full` leaves `KReply`. The quota counts records only, so record-free `Accept`s never hit it. | A refusal decided before any `Accept` is sent is definite with no quorum argument ("nothing sent"). The holder owns `issued` and set the floor under its ballot, so it knows each condition exactly. |
| X26 | **`attachment` in the kernel** (CM-15). B1 put certificates "beside `Accept`" (`1-authority.md:428`). | **The wire `Accept` message is `{ kernel: KRequest::Accept, certified: Option<Certified> }`.** The shell splits it, `keeper/chain.rs` stores `certified` in the store image, and `σ` loses the `certified` slot. | `σ` keeps only kernel fields, HK3 is no longer a kernel-step obligation, and `kernel_keeper`'s links shrink. |
| X27 | **The learner's floor** (CS-S8). Today `Sync` carries `floor` (`src/stream/wire.rs:122-133`); `Accept` did not. | **`Accept{b, start, entries, cut, floor}`.** The keeper sets `floor := max(floor, f)`. Entries below `f` travel as leaves, at and above it as payloads. | One rule. The floor still moves only under the sealed ballot (G6), and every `Accept` makes keeper floors converge, which also makes the keeper's quota backstop agree with the holder (X25). |
| X28 | **The disk reserve** (CS-S7, CS-S14). B4 admits only `Trim`, `End` and `Lose` below `reserve_bytes` (`4-durability.md:532-533`), but `Trim` needs a completed seal. | **Every record-free mutation is admitted from the reserve:** `Promise`, `Discard`, `Accept` whose new entries are only links (or none, which is publication), `Trim` and `Lose`. The refusal below the reserve is `Busy`. | Without this, a full disk after writer loss deadlocks: no seal, so no `Trim`. LV8 bounds links per contention period, and a promise overwrites in place, so the reserve stays bounded. |
| X29 | **Activity inside a round** (CS-S9). `plan_round` plans a whole round in one call (`4-durability.md:247-248`), and `Activity` was outside it. | **`plan_round` threads `Activity` as a volatile image.** The `idle_ms` given to step *i* is computed after the `activity` outputs of steps before *i* on the same stream. DUR's relation becomes `(σ, touched)`, with `touched` monotone. | Otherwise a `Promise(Custody)` planned right after an admitted `Accept` sees a stale `idle_ms`, and TQ1 fails for the concrete keeper. |

---

## A. Guarantees

The numbering is GL's. Amendments from the boundaries are shown inline, with the decision that
introduces each.

### A.1 Assumptions

| ID | Assumption | Used by |
| --- | --- | --- |
| A-crash | Keepers follow the protocol and may crash, restart or be partitioned. Messages are lost, duplicated or reordered. A crash may happen at any instruction, and any I/O call may fail. | everything |
| A-store | TJ §15.1 as Lean `StoragePremise` S1–S5. S5 (new, B4): after a *failed* sync, durable content is unspecified. Damage beyond S4 counts as a lost member. | G1–G4, G6, G8, G11 (via DUR) |
| A-identity | A keeper that loses durable state answers only under a new `KeeperId` (GL `00-guarantees.md:68`, "a lost disk is a new identity"; `deploy/README.md:106`). Restored in revision 2 (CS-S5). The keeper enforces it mechanically: enrollment writes a `store_id` into both the identity directory and the data directory, and the keeper refuses to start when they differ or the data directory is empty (B.4, control ND20). The Lean `System` has a `wipe k` action that retires `k`'s identity. | G1, G2, G7 |
| A-qualified | S1–S3 hold for the configured sync primitive on the deployed device. The power-cut qualification establishes this, and the binary refuses to run otherwise (U19). | deployment |
| A-loss(f) | At most `f` of any governing ensemble of `n = 2f+1` are lost before restoration completes. A `Gone` copy counts as lost. | G4, G13, G14 |
| A-domain | Failure domains fail independently. | G4 |
| A-writers | Writers, custodians and the operator are authenticated (mTLS), authorized and honest. They may crash, run concurrently or be stale. This includes **A-fresh**: no two sessions share `(identity, proposal)`. It also includes **A-issue**: one `Holder` per ballot (B1 §1.3, made structural by the retired-ballot set). | everything |
| A-mono | Each keeper has a monotonic local clock, and a restart resets `touched` to now (B2). | TQ1–TQ3 only |
| A-keys(f) | For every ensemble that `C(s)` or `C(journal)` ever assigns, at most `f` history keys are ever stolen, **forever, including after the member leaves** (B3). | G10, G11, G12 |
| A-crypto | `HInj` (SHA-256 on tagged encodings), `TruncInj` (128-bit `StreamId`), `EUF` (Ed25519) (B3 §1.2). | G7's "never reused" clause (`TruncInj` only), G10–G12 |
| A-anchor | The anchor is configured, never taken from a proof (RTDB S1). | G10 |
| A-clock(ε) | An attesting keeper's clock is within its stated error. | G12 only |
| A-sync(Δ, ρ) | After an unknown GST, delays are bounded by `Δ`, and local clock rates are within `[1−ρ, 1+ρ]` (B2). | G13, G14, LC* |

**Rule.** G1–G9 use only A-crash, A-store, A-identity, A-loss, A-domain and A-writers, plus A-mono
for the G14.3 safety part (TQ*). The one exception is G7's "an ID is never reused" clause, which
also uses `TruncInj` (CS-S13). They use no key, no clock comparison across processes, and no timing.
Kernel records are abstract payloads (X20), so no G1–G9 theorem needs `HInj`.
G10–G11 add A-keys, A-crypto and A-anchor. G12 adds A-clock. G13–G14 add A-sync. The Lean
import graph enforces this rule (section C.2).

### A.2 The guarantees

| G | Statement (amendments in bold) | RTDB need |
| --- | --- | --- |
| **G1** One history | One committed entry sequence `C(s)` per stream. Every keeper's committed prefix is a prefix of it. It only grows, with one record per LSN and one link per chain index. Links take no LSN, and records are contiguous from 1. Nothing is rewritten, rewound or reused across seals, moves, writer changes, crashes, partitions **and per-stream loss (`Gone`)**. No operation recovers from a minority. | R-G3, R-G6, I2, I3, A1 |
| **G2** Fencing | (1) A returned seal covers every prior acknowledgement. (2) After it returns, nothing commits under a lower epoch or another ballot at the same epoch. (3) A mutation commits only under the caller's full sealed ballot, **which each keeper checks locally, including that the ballot's identity is the caller's transport identity (U13/OD-A8; X24)**. (4) A same-epoch restart is fenced. (5) `Fenced` is definite. **(6) A writer that re-seals its own open ballot gets `h ≥` every `Ok` it received, and the re-seal does not fence it. (7) `Fenced{current, tenure}` names a witnessed promise with `current ≥ e`, which is the maximum over the fencing majority. It is not a promise that `current + 1` is free. (8) No invention: every entry a seal adopts was issued by a lower ballot, so a quiet hand-off returns exactly the committed head** (U11/OD-A1). | W1, R-G2, A7, takeover, activation |
| **G3** Exact append | `append(s, e, at, rs)` returns `Ok(last)` (all of `rs` committed at `at..=last`), a definite refusal (`Fenced`, `Conflict`, `Trimmed`, `TooLarge`, `Full`, **`Unauthorized`**, **`Ended`**: nothing committed), or `Unavailable` (some prefix of `rs`, possibly empty, committed now or later). An identical retry returns the original `last`. Divergence returns `Conflict`, and so does an empty batch. A lone record is bounded only by `max_record_bytes` (TJ §6.1). **Refusals form a set: any refusal whose condition holds at the linearization point is correct** (U11/OD-C4). **`TooLarge`, `Conflict`, `Trimmed` and `Full` are decided by the session's `Holder` before it sends anything (X25).** | A3, R-G4, R-G7 |
| **G4** Durability | `Ok(last)` implies every record **(its bytes, X20)** through `last` is durable on a majority of its governing ensemble, and the reply is sent only afterwards. **No domain holds more than `f` members of any verified ensemble. Keepers refuse a violating link, and verifiers reject one** (U4). A joiner takes effect only after it durably holds every entry through the link, **leaves included** (U20/OD-D5). | R-G1, §4.10 |
| **G5** Observation | `head(s, Linearizable \| Acknowledged) -> View{head, floor, epoch, tenure, mine, ended, retained_bytes}` (U6(d)). Linearizable mode is linearizable, monotone, and confirms the caller's seal (`mine`). Acknowledged mode is a committed past view that covers every prior acknowledgement, and it never needs the writer. `read` returns committed slices, `Trimmed{floor}` only below an observed floor, and `Page.ended`. | R-G3, A2 |
| **G6** Retention | The floor is monotone, moves only under the sealed **Writer** ballot, and never passes `head + 1`. Trim discards records only; links and leaves are kept. **Every record-free mutation (`Promise`, `Discard`, link-only or empty `Accept`, `Trim`, `Lose`) is admitted from a space reserve. `seal`, `trim` and `end` never return `Full`; disk exhaustion is `Busy`, classified `Unavailable`** (U19; X28). | T0, T1, I4 |
| **G7** Identity | `StreamId = H(genesis)[..16]`, computed before any I/O. `create` is idempotent. An ID is never reused, and `create` of an ended genesis returns `Ended`. **A keeper joins a genesis as a voter only if it is a named member under its current key; a learner gains a vote only through the `Reconfigure` that names it. `create` whose genesis members answer `Departed` maps to `Ok`, or to `Ended` when the chain holds `End`; with no such answer it is `Unavailable`, never a second history (X23, KL24).** | A5, A9, I1 |
| **G8** Termination | **`end(s, e, size)` commits one `End` link at `size = head` under the caller's sealed ballot. Afterwards no record and no second `End` commit, and only `Seal` and `Reconfigure` links may follow. `seal` returns `Ok(size)` with `View.ended`, `trim` is allowed, and deletion is `end` then `trim(size)`** (U5). | lossless cut, W5, Abandon |
| **G9** Access | Only `writers` open Writer tenures and mutate. Only `repairers` open **Custody tenures, which commit only `Seal` and `Reconfigure` links and never trim**. `clients` only observe. Identity comes from the transport **and is bound to the ballot at every keeper (X24)**. Writers and repairers may `Join` (X23). **`Unauthorized` is definite.** Nobody follows an unverified redirect (U14, U21). The keeper-side Custody confinement (KK8) is defence in depth under A-writers; the guarantee that forces it is LC2, which lets RTDB skip the competing-seal wait on `Fenced{tenure: Custody}` (RTDB §4.2; CM-17). | §4.4 attester, LC2 |
| **G10** No fork | Cuts verified under one anchor are prefix-consistent. An inclusion proves the payload digest at its position, with the epoch derived from `Seal` intervals. **A chain proves epoch, ensemble, params and terminal state as of its last verified link, which is a lower bound (U16/OD-H11). Every `Reconfigure` is bound to `roster(roster_at)` (U4/OD-H4).** Proofs stay valid across trim, moves, rotation, retirement and `End`. Any `f + 1` committers can certify without the writer. | A6, S1–S3, R-G5, R-G6 |
| **G11** Salvage | After majority loss nothing changes. Each survivor serves its newest stored certified cut `S_k`, with its records and leaves. Everything at or below any verified `S_k` is committed. The declared loss is the suffix above `max S_k`. **Logkeeper checks salvage pages against leaves (U9/OD-H7).** Coverage is measured, not proved (OD-8). | A8, R-G1 |
| **G12** Time | `stamp(challenge)` from `f + 1` distinct members of a verified ensemble bounds true time with `[min lower, max upper]`. It is signed with roster attestation keys and touches no stream state. The U2b verifier returns the verified per-member bounds (CM-9). | Bijection Multi's funded acts (Bijection B3, J20) are the only safety consumer. |
| **G13** Progress | The newest Writer holder's `append`, `trim` and `head(Linearizable)` complete. `seal` is obstruction-free, **and no Logkeeper daemon obstructs a writer that is active at gaps `(g+Δ)(1+ρ) < quiet_ms`**. `head(Acknowledged)` works after writer loss. Every machine terminates. There is no writer-replacement timeout. | R-G7, §4.2 |
| **G14** Restoration | A live writer restores `n` with no fence. The custodian restores idle streams, including members that are wiped, quarantined, retired or re-keyed. **A Custody grant fences only a writer quiet for `quiet_ms` on a member of every quorum it used, and grants are `quiet_ms` apart, enforced by keepers (U14/OD-T1).** With no valid spare the stream is `Degraded` and gains no link. | R-G1, A7 |

### A.3 Guarantee → evidence map

| G | Lean (section C) | Verus areas (section D) | Other evidence |
| --- | --- | --- | --- |
| G1 | KL1–KL4, KL22, KL23 (with `lose`, `wipe`), KK18, DUR, CG1 | kernel_keeper, kernel_authority, stream_durable | TLC `NoFork`, trace replay |
| G2 | KL5–KL12, KL20, KK17, CS5–CS7, CG2–CG4 | kernel_keeper, kernel_seal, kernel_holder, kernel_outcome | conformance C1–C5 |
| G3 | KL13–KL14, KL25, CS8–CS12, CG5, CR2 | kernel_holder, kernel_outcome, contract_spec | golden corpus |
| G4 | KL15–KL16, DU1–DU20, DUR | kernel_authority, stream_durable, stream_checkpoint, stream_wal* | crash enumeration, power-cut qualification |
| G5 | KL21 (named ensembles, `known ⊑ C(s)`), KL22, CS16, CG6–CG8 | stream_proposer (`Observe`), kernel_authority (`named_ensembles`) | linearizability checker |
| G6 | KK10, KK15, KK19, KK20, DU17, CS4, CS13 | kernel_keeper, stream_durable | |
| G7 | KK16, KL24, HV14, CS15 | kernel_keeper, history_rules, contract_spec | TLC `wipe-then-recreate` |
| G8 | KL17, HV12, CS14, CG9 | kernel_authority, history_rules | TLC `end-then-repair` |
| G9 | KK1, KK8, KK16, KK17, CS17 | kernel_keeper, kernel_outcome | |
| G10 | HM*, HK*, HC*, HV1–HV14 | history_rules, history_merkle, history_encoding, stream_chain | differential verifier, theft adversary |
| G11 | HS1–HS3, DU6, DU12 | history_rules | majority-loss scenario |
| G12 | TM1–TM3 | time_stamp | |
| G13 | LV1–LV4, LV9 | `decreases` in kernel_seal, kernel_holder, stream_proposer | TLC `WF_` |
| G14 | TQ1–TQ3, TR1–TR8, LV5–LV8, LC1–LC3, KK12 (fresh learner), DU21 | stream_repair, stream_durable | sim scenarios 1–10, "custodian restores an idle stream" |

`Logkeeper/Guarantees.lean` (W8) states G1–G14 as named theorems that compose these, so that
"G*n* is proved" means one `#print axioms` (section C.4).

### A.4 Harness (RTDB H1–H9)

RTDB lists H1–H9 as requirements on the same footing as A1–A9 (RTDB §2.2; endgame
`writer-driven-endgame.md:1236-1252`). Each keeps its purpose. The kernel changes what some of
them mean (CM-10). W6 owns the harness (`src/stream/testing*`), and its gate includes one
self-test per row, named `testing::selftest::h<N>_*`.

| H | Today | After the cut-over |
| --- | --- | --- |
| H1 | `Cluster::start(Options { keepers, spares, zones, limits, principals })` | `limits` becomes the genesis `Params` that `Cluster::genesis(nonce)` mints. `principals` gains a `repairers` class. |
| H2 | `Cluster::in_memory(Options)` | Unchanged API, over the new wire. |
| H3 | `stop`, `restart`, `wipe(k)` (new identity), `partition`, `heal`, `slow`, `repair_now`, `move_stream` | `wipe(k)` re-enrolls `k` under a new `KeeperId` and `store_id` (A-identity). `move_stream(stream)` keeps its meaning, "the active writer sees one `Fenced`", by sealing with a second **`writers`** identity (unguarded); `move_stream_custody(stream)` is added for the guarded path and waits `quiet_ms`. |
| H4 | `Options::timed()`, `shift_timed_clock`, `late_sample` | `Options::timed()` installs roster attestation keys for `stamp` (U2b). `shift_timed_clock(micros)` shifts a keeper's stamp clock. `late_sample` becomes `late_stamp`. The timed-original fixtures follow U2a. |
| H5 | `foreign_anchor()`, `Options::independent()`, `tamper` | Unchanged. `tamper` also accepts `VerifiedChain` inputs. |
| H6 | `FaultJournal` injects `Delay`, `Unavailable`, `DropReply`, `Fenced`, `Conflict`, regressing `head()` | Adds `Ended{size}`, `Unauthorized`, `Fenced{current, tenure}`, `Full` and `TooLarge`. `head()` regression applies per `Mode`. |
| H7 | `logkeeper dev` | Unchanged. |
| H8 | `conformance::run` against both cluster kinds | Unchanged, with the C1–C7 cases (W5 defines them, W6 wires them). |
| H9 | `lose(&[k])`, `uncertified_tail(stream, n)`, `forge_certified_head(k, stream)` | `uncertified_tail` suppresses the store request of X26, not a field of `Accept`. `forge_certified_head` writes into the store image. |


---

## B. The kernel

### B.0 Shape

```
            Contract (B5): sequential spec, Reader/Journal, linearizability      <- consumer surface
                 ^  KernelLaws (I1)
 Takeover (B2) -> Authority kernel (B1): ballots, chain interpretation, keeper step,
   guard, custody     Seal/Holder/Observe machines, outcome classifier
                 ^  atomic keeper (I3)            |  Committed, cutOf, epochAt (I2)
 Durability (B4): Life, Gate, plan, replay        v
                                         History (B3): attest (output only), verifier, Merkle, roster
                                                   |  verified roster, attestation keys (I5)
                                                   v
                                         Time: stamp (beside the kernel; U2b)
```

### B.1 Shared values (`history/src/kernel/authority.rs`, `Kernel/Entry.lean`)

```text
Ballot   = { epoch: u64, identity: IdentityId, proposal: u128, tenure: Writer | Custody }
           // order: epoch; equality: all four (X2); identity bound to the transport (X24)
IdentityId = [u8; 32]                               // fixed width, derived by the transport shell
Params   = { n: u8, quiet_ms: u64, quota_bytes: u64, max_record_bytes: u32, max_batch_bytes: u32 }  (X14)
Member   = { keeper: KeeperId, key: Ed25519 }       // history key; no attestation key (OD-H9)
Genesis  = { journal, creator, nonce, roster_at, params, members: [(Member, Zone); n] }
Link     = Seal { proposal, tenure }                 // epoch in header
         | Reconfigure { slot, member, zone, roster_at }
         | End                                       // header `at` = final size
Entry    = Record(Payload) | Link(Link)              // Payload abstract, decidable equality (X20)
// leaf : Payload -> Digest exists only at I2; keepers hold leaf(payload) below the floor
```

Pure functions, one Rust copy, one Lean copy, one link each:
`majority(n, count)`, `gov(genesis, log, i)`, `voters(genesis, log, i)`,
`epoch_at(ats, epochs, at)`, `valid_next(prefix, link, ballot)`, `domain_ok(zones, f)`,
`cut_of(log, i)`, `cut_ok(ats, size, link)`, `rank(view) = (synced.epoch, |log|)`, and
`named_ensembles(known, replies)`, the ensembles named by `Reconfigure` links after `known` in
any reply, which both `Seal` and `Observe` must reach a majority of (X21).

`valid_next` holds iff all of the following hold:
- a `Seal` raises the epoch;
- `Reconfigure` and `End` keep the epoch;
- a `Reconfigure` changes exactly one slot, has distinct keepers and keys, and satisfies `domain_ok`;
- an `End` has `at = |records(prefix)|`, and the prefix has no `End`;
- after an `End`, the link is a `Seal` or a `Reconfigure` at the same `at`.

Custody confinement is not part of `valid_next`, which sees only links. It is
`tenure_admits(b, entries)` in the keeper's `Accept` rule (CS-S11).

### B.2 Authority kernel (B1, with B2's guard and tenure)

**Keeper state.** Per stream:

```text
Life     = Absent | Live σ | Departed { chain } | Gone          (X15)
σ        = { genesis, params, promised: Option<Ballot>, synced: Option<Ballot>,
             log: Seq<Entry>, cut: u64, floor: Lsn }             // kernel fields only (X26)
Activity = { touched, signed, changed, kept_shares }             // volatile, shell only (B4 D9)
Store    = { certified }                                         // store image, keeper/chain.rs (X26)
```

**Keeper step.** The single kernel transition (`src/stream/keeper/kernel.rs`, Verus
`kernel_keeper`, Lean `Kernel.Keeper.step`). Lean states it over `Life` with the full `Seq Entry`.
Rust reads the log through `LogView` (X20):
`kernel::step(life_meta, &impl LogView, req, ctx) -> (Delta, KReply, activity: bool)`.

```text
step : (Life, KRequest, Ctx) -> (Life, KReply, activity: bool)
Ctx      = { identity: IdentityId, class: Client|Writer|Repairer, keeper: KeeperId, key, idle_ms }
KRequest = Join{genesis, role: Create|Learn} | Promise{b}
         | Accept{b, start, entries, cut, floor} | Fetch{b, from, max} | Trim{b, through}
         | Observe{b: Option<Ballot>, after_link} | Discard{b}
KReply   = Joined | Promised{synced, len, cut, floor} | Accepted{len} | Entries{from, entries}
         | Trimmed{floor} | Observed{cut, floor, promised, ended, retained_bytes, idle_ms, links, share?}
         | Fenced{promised} | Active{quiet_ms} | Unauthorized | NotMember | Departed | Gone
         | Conflict{cut} | InvalidLink | Ended{size} | Busy
```

`Busy` is the backstop and disk-reserve refusal, classified `Unavailable` (X25, X28). `Full` and
`TooLarge` are not keeper replies; the `Holder` decides them.

The rules follow. Each is a Verus postcondition and a Lean definition. "Authorized for `b`"
means `b.identity = ctx.identity ∧ role_allows(ctx.class, b.tenure)` (X24).
- **Join** (X23). Requires `class ∈ {Writer, Repairer}`, else `Unauthorized`. The shell has
  already checked `H(genesis) = stream`. Cases, in order:
  1. `Gone` → `Gone`.
  2. `Departed{chain}` → `Ended{size}` if the chain holds `End`, else `Departed`.
  3. `Live` with `End` in `log[..cut]` and `role = Create` → `Ended{size}`.
  4. `Live` → `Joined` (idempotent; a learner re-`Join` on an ended stream is `Joined`).
  5. `Absent`, `role = Create`: `Live{genesis, params, log [], cut 0, floor 1}` iff
     `(ctx.keeper, ctx.key) ∈ genesis.members`, else `NotMember`.
  6. `Absent`, `role = Learn`: `Live` learner, same initial state. It is not a voter of any
     ensemble until its log holds the `Reconfigure` naming `(ctx.keeper, ctx.key)`.

  A fresh `Join` is not activity (`activity` is false), and `touched` is not set (KK11, CS-S6).
- **Promise b.** The checks run in a fixed order, and a refusal leaves `σ` unchanged:
  - `Life ≠ Live` gives `Gone` (or `Departed`);
  - not authorized for `b` gives `Unauthorized`;
  - `¬(promised = none ∨ promised.epoch < b.epoch ∨ promised = b)` gives `Fenced{promised}`;
  - `¬(promised = none ∨ promised = b ∨ b.tenure = Writer ∨ idle_ms ≥ params.quiet_ms)` gives
    `Active{quiet_ms}`. The `promised = none` exemption admits a fresh learner (CS-S6, CM-2):
    a keeper that promised nothing accepted nothing, so it is never in TQ1's set `A`.

  Otherwise `promised := b`, the reply is `Promised`, and `activity` is true.
- **Accept.** B1 §2.2's rule, plus three conjuncts. It requires authorization for `b`,
  `promised = b` (all four fields), and either an extension within the ballot or a replacement
  at `start ≤ cut` that preserves `log[..cut]`. Every new link must satisfy `valid_next`, no
  record may follow `End`, and `tenure_admits(b, new entries)` must hold: under Custody, every
  entry after the ballot's own `Seal` is a `Reconfigure` (KK8, CS-S11). A retry compares payload
  bytes through `LogView::same_payload` (X20). Then `floor := max(floor, f)`,
  `cut := max(cut, min(c, |log'|))`. Entries below `f` are leaves. Quota and record-size checks
  against `params` are backstops that answer `Busy`. The quota counts records only (X25).
- **Fetch.** Requires authorization for `b` and `promised = b`. Returns `log[from..from+max]`.
- **Trim.** Requires authorization for `b`, `b.tenure = Writer`, `promised = b = synced` and
  `through ≤ head`. Sets `floor := max(floor, through+1)`. Never answers `Busy` (X28).
- **Observe.** Returns the committed view and the links in `log[after_link..]`, accepted ones
  included (X21). If `b = promised` and `b.identity = ctx.identity`, it is a holder
  confirmation (`activity` is true). A client's `Observe` is never activity. The share in the
  reply is computed by the attest layer over `log[..cut]` (B.5).
- **Discard b** (X22). Requires `Life = Live`, authorization for `b`, `Promise`'s fence check
  for `b`, and `(ctx.keeper, ctx.key) ∉ gov(genesis, log, |log|)`. Sets `promised := b` and
  `Life := Departed{chain of log}`. Otherwise `Unauthorized`, `Fenced` or `InvalidLink`, with `σ` unchanged.

Record-free requests (`Promise`, `Discard`, an `Accept` whose new entries are only links or
none, `Trim`) are admitted below the disk reserve. Only an `Accept` that adds records answers
`Busy` there (X28, KK19).

**Proposer machines** (sans-IO, `advance(event) -> Effects`, B1 §2.3):
- **`Seal`** (`proposer/seal.rs`). Its input is a `Ballot`, including the tenure. Its phases are promise, elect by `rank`, fetch, the named-ensembles loop (`authority::named_ensembles`), and handing the seed to a `Holder`. It reports `Fenced` only before any `Accept` is sent. It returns `Sealed{seed, head, floor, ensemble, ended: Option<size>}`, `Fenced{current, tenure}`, `Active`, `Unauthorized` or `Unavailable`.
- **`Holder`** (`proposer/holder.rs`). Its state is `issued` (append-only), lanes, `chosen`, `published` and a move sub-state with the barrier, which waits on the joiner's `Accepted` (X1). A Writer tenure accepts `Submit`, `ProposeLink(End)` and `StartMove`. A Custody tenure accepts only `StartMove`. `StartMove(slot, d)` sends `Join{genesis, Learn}` and then `Promise b` to `d`. No move event sends `Promise` to an existing member. An own re-seal does a publication round only (G2.6). **Before it sends anything for a `Submit`, the `Holder` decides `TooLarge` (from `Params`), `Conflict` (from `issued`), `Trimmed` (from its floor) and `Full` (`Σ bytes(issued records ≥ floor) + added > quota_bytes`). A refusal decided here sends nothing, so it is definite (KL25; X25).** Every `Accept` carries the holder's floor (X27). Its termination measure is per operation, not per machine: a Writer `Holder` accepts `Submit` indefinitely (CE-M-5).
- **`Observe`** (new `proposer/observe.rs`; legacy `proposer/head.rs` goes at R). `head(Linearizable)` is an `Observe{b?, after_link}` majority round, publication-waiting as in TJ §6.2. `head(Acknowledged)` takes the maximum committed `cut` over the replies with no confirmation. **Both run the read-only named-ensembles loop: when any reply's `links` hold a `Reconfigure` after `known`, the machine adds a majority of every named ensemble, and the result is taken over those majorities (X21).** A majority of `Gone`/`Departed` answers sends the shell to locate. `read` comes from one member with fallback.
- **`outcome`** (`proposer/outcome.rs`, X9). The one classifier. `Busy` and `NotMember` are classified `Unavailable`.

**Shell.** These files make no decisions:
- `proposer/driver.rs`;
- `writer/session.rs` (new; the legacy `writer/{mod,append,reconfigure,head,read}.rs` go at R): the contract verbs map to the machines, together with the stream cache, locate over `Departed` chains, the retired-ballot set and waiters;
- `keeper/sigma.rs` (new; legacy `keeper/state.rs` goes at R): it applies the `step` delta.

A CI grep enforces thinness (B1 §2.4, N23).

### B.3 Takeover (B2)

The kernel part is already inside `step`: the ballot's tenure, `role_allows`, the guard, and
`tenure_admits` (KK8). The rest is policy over the kernel:
- **`due(status, lane_timeout) -> Option<Due>`** (`placement.rs`). One trigger function, shared by `Writer::watch` and the custodian. Its causes are `Silent ≥ lane_timeout`, `NotFound` (`Gone`, wiped or quarantined), `Retired`, and `Rekeyed` (rotate).
- **`spare(..., unavailable)`** (`placement.rs`). It calls `authority::domain_ok`, and it excludes every keeper in `unavailable`, which includes the keepers that answered `Departed` or `Gone` for this stream (CS-S12; today's `unavailable` list, `placement.rs:60-86`).
- **`decide(obs, lane_timeout, retries) -> Decision`** (`repair/decide.rs`). B2 §2.3 steps 1–6 in order: spare before seal, quiet evidence from `f + 1` members, no duel, and `RetrySame` on `Unavailable`.
- **`Custodian`** (`repair/custodian.rs`). It runs `Seal(Custody)`, then `Holder(Custody).StartMove`, whose `Join` the keeper admits for `repairers` (X23). It cannot append, trim or end. It also sends `Discard{b}` to removed members (X22).
- **`Repairer::pass`**. A shell: discover, probe, verify the authority, `decide`, act, report.

### B.4 Durability (B4)

The keeper's concrete engine refines the atomic `step` with the following parts:
- **`Life` images and the `Lose(s)` WAL entry.** `Gone` is absorbing, and `Lose` is the only kernel-level entry.
- **`Gate::advance`**, the only release site. It handles `Planned`/`Written`/`Synced`/`Renamed`/`Published`/`Failed`. Release requires `cover ≤ published`, and halting is absorbing.
- **`plan_round`.** It is pure over `(Images, ActivityImage, PackView, LeafView)`, and applies `decode(encode(logged(req)))`. `PackView` is the `LogView` of X20. It threads `Activity`: the `idle_ms` given to step *i* reflects the `activity` of earlier steps on the same stream in the round (X29, DU21). Below `reserve_bytes`, only record-adding `Accept`s answer `Busy` (X28).
- **Identity check at start** (A-identity). The keeper refuses to start when the `store_id` in its identity directory differs from the data directory's, or the data directory is empty for an enrolled identity (ND20).
- **`replay_segment`, `recover`, `classify`.**
- **`may_discard(through, leaves_durable)`.**
- **The `CheckpointMachine`.**

Attest shares (B.5) and `Observed` replies are released through the gate like any other reply
(G10-K, D19). Record bytes at and above the floor are part of the durable image; below it, the
leaf is (DU20, X20). An `Accepted` reply to a learner whose ledger has a gap below the floor is not
released: the reply becomes `Unavailable` (D18). Disk format: `LKKEEP06`.

### B.5 Authenticated history (B3)

- **Keeper side** (new `keeper/attest.rs`; the legacy `keeper/{chain,round}.rs` go at R):
  - `statements(view) -> [Committed]`, the committed head plus the canonical cut of each newly committed link;
  - `true_of(view, stmt)`, the only law that crosses the boundary (HK1);
  - `sign_round`, which signs once per round, after sync and before release;
  - `store_certified`, which handles the shell's `certified` field beside `Accept` and writes the store image (X26);
  - key destruction (U18).
- **One statement kind:** `Committed{stream, size, root, link, digest}`.
- **Verifier** (`history/src/verify/rules.rs`, `merkle.rs`, `encoding.rs`). `quorum`, `step_rule = authority::valid_next ∧ certified ∧ previous digest ∧ roster binding`, `head_fits` (via `cut_ok`), `genesis_ok`, `roster_step`, `pick_survivor`, `page_positions_ok`, Merkle recursion and encodings.
- **Composition.** `verify_authority`, `verify_cut`, `verify_inclusion`, `verify_archive` and `page_matches`, each returning a `Verified*` type that has a private constructor. `verify_authority(anchor, chain) -> VerifiedChain{ensemble, zones, params, epoch lower bound, end}` is public API: it replaces `Writer::verified_failure_domains` and RTDB's `verified_ensemble`, and RTDB computes "three distinct zones" from it (CM-7).
- **Roster.** A fold over journal-stream roster records, verified as an archive prefix (U17).

### B.6 Contract (B5)

- `trait Reader { head(stream, Mode) -> View; read(stream, from, max, wait) -> Page }`.
- `trait Journal: Reader { create; seal -> Lsn; append; trim; end(stream, epoch, size) }`.
- One handle is one session (one proposal).
- `JournalError` = `Fenced{current, tenure}`, `Conflict`, `Trimmed`, `TooLarge`, `Full`, `Unauthorized`, `NotFound`, `Ended{size}`, `Unavailable` and `Corrupted`.
- `View = {head, floor, epoch, tenure, mine, ended, retained_bytes}`. `quota` is dropped: it is `Params.quota_bytes`, known from the genesis and `VerifiedChain.params` (CM-13). `retained_bytes` is exact for the session that holds the stream and advisory for readers (U6, amended).
- `contract/src/spec.rs` holds `decide`, `apply`, `permits`, `effects` and `view`, plus the scalar factors. It is the only Rust copy of the sequential specification, and `MemoryJournal`, `FileJournal` and the checker all run it.

### B.7 Time (beside the kernel; U2b)

- This is U2b, in the wave whatever U2a decides (CM-9).
- `Stamp{challenge: [u8; 32]}` returns `(challenge, keeper, lower, upper)`, signed with the keeper's roster attestation key.
- The pure part is `src/stream/stamp.rs`, which replaces `src/stream/clock.rs` (that file already signs quorum clock samples with the attestation key; see its header).
- The verifier part is `history/src/stamp.rs`: it accepts `f + 1` distinct members of a verified ensemble and returns `VerifiedStamps{ members: Vec<(KeeperId, lower, upper)>, bound: [min lower, max upper] }`. RTDB's `judge` reads `members`; TM1 is about `bound`.
- The keeper engine answers `Stamp` with no stream access.

### B.8 Interfaces between boundaries

| ID | From → To | Content | Lean | Rust |
| --- | --- | --- | --- | --- |
| I1 | Kernel → Contract | `KernelLaws` instance: `committed`, `floorAt`, `sealAt`, `endAt`, `holderOrAdopted`, `okWithin`, `definite`, `fenceHint`, `shadow` | `Kernel/ContractBridge.lean` (BR1) | `outcome.rs` (CR2) |
| I2 | Kernel → History | `leaf : Payload → Digest` (X20), `Committed`, `cutOf`/`CutOK`, `epochAt` (I-E), I-G1 (keeper cut ⊑ `C`), I-Leaves as a **hypothesis field** of the interface structure, discharged by W3's DU17 at composition time (CE-I-12) | `Kernel/Interface.lean` | `authority.rs` |
| I3 | Durability → Kernel | Theorem DUR: the concrete keeper refines `Keeper.step` plus `lose`. Required of the kernel: `step` is deterministic, per-stream local, and monotone on the durable fields. | `Kernel/Durable/Refinement.lean` | `gate.rs`, `state.rs` calls `kernel::step` |
| I4 | Takeover ↔ Kernel | KK13 guard erasure. Tenure confinement is part of `valid_next` and KK8. Activity is a `step` output. `idle_ms` is a `step` input. | `Kernel/Keeper.lean`, `Takeover/Guard.lean` | `kernel.rs` |
| I5 | History → Takeover/Time/Writer | `VerifiedChain{ensemble, zones, params, epoch lower bound, end}`, verified roster, attestation keys | `Attest/Chain.lean` | `history::verify_authority` |
| I6 | Shared pure | `authority.rs` | `Kernel/Entry.lean`, `Kernel/Quorum.lean` | `kernel_authority` |

---

## C. Lean

### C.1 Module hierarchy (Lean 4.35, `verification/lean/Logkeeper/`)

```text
Logkeeper.lean                 root: imports the aggregators below + Guarantees          (W8)
Logkeeper/Guarantees.lean      G1..G14 as named composed theorems; CAP1..CAP3             (W8)
Logkeeper/StreamTrace.lean     trace rows (kernel, durable, attest, repair), re-based      (W8)

Logkeeper/Kernel.lean          aggregator (old Kernel.lean content deleted)                (W1)
  Kernel/Quorum.lean           Majority (count, generic n), majorities_overlap,
                               durable_fence_excludes_stale_majority, survives_f_or_one_domain,
                               any_recovery_quorum_can_read_exact_entry (from JournalRefinement)
  Kernel/Entry.lean            Ballot, Tenure, Params, Link, Entry, records, links, gov, voters,
                               epochAt, cutOf, CutOK, DomainOK, ValidNext, rank
  Kernel/Keeper.lean           Life, σ, KRequest, KReply, Ctx, RoleAllows, GuardAdmits,
                               TenureAdmits, Keeper.step, votes
  Kernel/System.lean           System {keepers, issued, seed, net}; actions deliver, lose,
                               dup, crash, sealDone, issue, send; Holds, Chosen, Committed
  Kernel/Laws.lean             KK1–KK15, KL1–KL23
  Kernel/Seal.lean, Holder.lean, Observe.lean, Outcome.lean   executable machines       (W6, CE-I-12)
  Kernel/Impl.lean             ImplState, ImplNext, abs, Inv, impl_refines
  Kernel/Interface.lean        exports for Attest (I2)
  Kernel/ContractBridge.lean   BR1–BR2 (imports Contract.Refinement)
  Kernel/TraceCheck.lean       decidable replay of step/advance rows
Logkeeper/Kernel/Durable.lean  aggregator                                                  (W3)
  Kernel/Durable/Gate.lean, Disk.lean, Refinement.lean
Logkeeper/StreamWAL.lean       codecs, scan, quarantine→Life, Rotation (restated)          (W3)
Logkeeper/Attest.lean          aggregator                                                  (W4)
  Attest/{Interface,Crypto,Merkle,Statement,Keeper,Certificate,Chain,Cut,Salvage,Exec}.lean
Logkeeper/Takeover.lean        aggregator                                                  (W7)
  Takeover/{Clock,Guard,Decide}.lean
Logkeeper/Liveness.lean        aggregator                                                  (W7)
  Liveness/{PartialSync,Machine,Progress,Restore,Consumer}.lean
Logkeeper/Time.lean            aggregator: Time/Stamp.lean                                 (W7, U2b)
Logkeeper/Contract.lean        aggregator                                                  (W5)
  Contract/{Types,Spec,Laws,History,Guarantees,Check,Witness,Refinement}.lean
Logkeeper/Legacy/*.lean        the pre-cut-over model, moved verbatim by W8.0 (namespace
                               Logkeeper.Legacy.*), kept green until step R deletes it    (W8)
```

Revision 2 (CE-X-2): W1 builds only new files. `Kernel/Quorum.lean` takes copies of the lemmas
it needs from `Legacy/JournalRefinement`, `Legacy/DurableAcceptor` and `Legacy/PrefixAgreement`;
the generalized `DurableAcceptor` and `PrefixAgreement` become `Kernel/Acceptor.lean` and
`Kernel/Prefix.lean`. No W1 commit edits a `Legacy/` file. `lakefile.toml` gets
`globs = ["Logkeeper.+"]` in Phase 0, so `lake build` checks every module on disk, registered in
the root or not. Times are `Nat` milliseconds and `ρ` is `Nat` parts per million, so `omega` and
`decide` suffice with no Mathlib or Batteries (`lake-manifest.json` has no packages; CE-I-10).

### C.2 Import rules (checked in CI by `verification/lean/audit_axioms.py`, W8)

- `Contract/*` imports only `Std`. The exception is `Contract/Refinement.lean`, which states `KernelLaws` abstractly and so imports nothing from `Kernel`.
- `Kernel/*` (`Durable` included) imports none of `Attest.Crypto`, `Takeover.Clock`, `Liveness.*` or `Time.*`. This is B3's HK4, extended to clocks.
- `Attest/*` imports `Kernel.Interface` only from the kernel.
- `Takeover/*` and `Liveness/*` import `Kernel/*`, never `Attest.Crypto`.
- Every theorem listed below shows only `propext`, `Classical.choice` and `Quot.sound` under `#print axioms`. No `sorry` and no `axiom` declarations are allowed. `StoragePremise`, `CryptoModel` and `AKeys` are hypotheses.

### C.3 Theorems to prove

The IDs below are the unified ones. The source ID for each is in parentheses.

**Kernel keeper laws: one step, Verus `ensures` and Lean lemmas (`Kernel/Laws.lean`)**
- **KK1 `promise_admits`** (B1 K1, B2 decide_seal): the grant condition is exactly `Live ∧ RoleAllows class b.tenure ∧ (promised = none ∨ promised.epoch < b.epoch ∨ promised = b) ∧ (promised = b ∨ b.tenure = Writer ∨ idle ≥ quiet)`. Refusals follow the order Gone > Unauthorized > Fenced > Active and leave `σ` unchanged.
- **KK2 `promise_stable`** (B1 K1/K5, B2 K7): `promised.epoch` is monotone. At an equal epoch, all four fields are unchanged. `synced.epoch ≤ promised.epoch`, and equal epochs imply equal ballots.
- **KK3 `mutation_bound`** (B1 K2): a change to `log`, `synced`, `cut` or `floor` implies `Accept b` or `Trim b` with `promised = b`, on all four fields.
- **KK4 `committed_stable`** (B1 K3): `log'[..cut] = log[..cut]` and `cut ≤ cut' ≤ |log'|`.
- **KK5 `extend_within_ballot`** (B1 K4): `synced = b → log <+: log'`.
- **KK6 `valid_links`** (B1 K6): every new link satisfies `ValidNext`, and no record follows `End`.
- **KK7 `no_vote_without_life`** (B1 K7): for every request except `Join`, `Life ≠ Live` leaves the state unchanged and replies `Gone` or `Departed`; `Departed` answers chain reads (CS-S10).
- **KK8 `custody_confined`** (B2 K4, local): under a Custody ballot, every entry the ballot appends after its own `Seal` link is a `Reconfigure` (`tenure_admits` in `Accept`), and a Custody ballot never moves the floor.
- **KK9 `fetch_exact`** (B1 K8, `recover_reply_exact`).
- **KK10 `trim_rules`** (GL G6): the floor is monotone and at most `head+1`; trim requires `synced = b` and `b.tenure = Writer`; trim never replies `Busy`.
- **KK11 `activity_exact`** (B2 is_activity): `activity` holds iff a promise was granted, an entry was admitted, or `Observe b` arrived with `b = promised` and `b.identity = ctx.identity`. It never holds for a client `Observe` or a `Join`.
- **KK12 `identical_retry_unguarded`** (B2 K6): `promised = b →` the guard admits; and `promised = none →` the guard admits (fresh learner, CS-S6/CM-2).
- **KK13 `guard_erasure`** (B2 K0): every guarded step is the unguarded step, or a refusal that leaves `σ` unchanged. Every `System` law therefore holds for the guarded keeper.
- **KK14 `step_deterministic_local`** (I3): `step` is a function of `(Life s, req, ctx)` only.
- **KK15 `backstop_refusals`**: `Busy` leaves `σ` unchanged and is never the reply to a record-free request.
- **KK16 `join_rules`** (X23): the six `Join` cases in order; `Create` on `Absent` is admitted iff `(keeper, key) ∈ genesis.members`; `Join` from a client is `Unauthorized`.
- **KK17 `mutation_authorized`** (X24): a change to `promised`, `log`, `synced`, `cut`, `floor` or `Life` implies `b.identity = ctx.identity ∧ role_allows(ctx.class, b.tenure)`.
- **KK18 `discard_sound`** (X22): `Live → Departed` only by `Discard b` with `(keeper, key) ∉ gov(genesis, log, |log|)` and `b` passing the fence check.
- **KK19 `reserve_admits_record_free`** (X28): below the reserve, every record-free request is decided exactly as above the reserve.
- **KK20 `floor_on_accept`** (X27): `Accept` sets `floor := max(floor, f)`, and entries below `f` are leaves.

**Kernel system laws** (`Kernel/Laws.lean`). These are over `System.Reachable` with `DomainOK g`.
- **KL1 `one_history`**: `Committed h₁ → Committed h₂ → h₁ <+: h₂ ∨ h₂ <+: h₁`.
- **KL2 `committed_stable`**: `Committed s h → s ⟶* s' → Committed s' h`.
- **KL3 `keeper_cut_committed`**: `Committed s (log_k.take cut_k)` for every keeper `k`.
- **KL4 `positions_unique`** (a, b, c): links take no LSN; one record per LSN; one link per index.
- **KL5 `seal_covers`**: `seed b = some sd → Chosen b' h → b'.epoch < b.epoch → h <+: sd`.
- **KL6 `fenced_after_seal`**: after `seed b` exists, every `Chosen` of a lower or other same-epoch ballot is `<+: sd`.
- **KL7 `votes_follow_issuer`**: votes at `b` are prefixes of `issued b`, which extends `seed b`.
- **KL8 `one_owner_per_epoch`**.
- **KL9 `fenced_is_definite`** (a: never committed later; b: a `Seal` reporting `Fenced` sent no `Accept`).
- **KL10 `fenced_current_witnessed`**: some keeper promised `q`, with `q.epoch = current`, `q.tenure = tenure`, and `current > e ∨ (current = e ∧ q ≠ b)`.
- **KL11 `reseal_covers_own_acks`** (G2.6).
- **KL12 `seed_issued`** (G2.8), and corollary `handoff_exact`.
- **KL13 `ok_is_exact`**: `Ok last` implies committed through `last`, and published on a majority of every governing ensemble of the span.
- **KL14 `adopted_is_committed`**.
- **KL15 `majority_holds`** (a), and **`admission_full_prefix`** (b): the barrier.
- **KL16 `domains_hold`** (a), and **`survives_f_or_one_domain`** (b).
- **KL17 `end_terminal`**: after a committed `End z`, `|records| = z`, and every later entry is a `Seal` or `Reconfigure`. **`ended_reply_definite`**: an `Ended` reply comes only from a keeper whose committed prefix holds `End`.
- **KL18 `seal_needs_majorities`** of every named ensemble.
- **KL19 `own_move_never_fences`** (a), and **`move_transparent`** under A-loss on both ensembles (b).
- **KL20 `adoption_witness`** (X11): a reachable state in which an `Unavailable` entry of `b` is committed by a seal of a higher epoch after an `Acknowledged` observer saw the shorter head.
- **KL21 `observe_linearizable`** (from `StreamHead.head_linearizable`, `cut_in_window`), with the hypothesis `known ⊑ C(s)` (not "the reader knows `gov(C(s))`"; CS-S1): a `Linearizable` result covers prior acknowledgements, is monotone, and `mine` implies the caller held `b` at the linearization point. An `Acknowledged` result is committed and covers prior acknowledgements.
- **KL22 `read_committed`** (from `StreamRead.selected_page_origin`).
- **KL23 `lose_preserves_laws`**: KL1–KL22 hold with the `lose k s` and `wipe k` actions (`wipe` retires `k`'s identity; A-identity) and with `Discard`.
- **KL24 `id_not_reused`** (CM-4): over `System` with `wipe`, no two `Committed` histories share a genesis.
- **KL25 `holder_refusal_nothing_sent`** (X25): a `TooLarge`, `Conflict`, `Trimmed` or `Full` result of `Holder` follows no `Accept` carrying the refused records, so they never commit.
- **Refinement:** `impl_refines : Inv i → ImplNext i i' → Inv i' ∧ System.Next* (abs i) (abs i')`, and `impl_laws`.

**Durability** (`Kernel/Durable/*`, B4 §3.3). These are over `Reachable` under `StoragePremise`.
- **DU1 output commit**: a release implies `cover ≤ pub`.
- **DU2 ordering**: `pub ≤ pending ≤ synced ≤ |log|`.
- **DU3 halt absorbing**.
- **DU4 cover is dependency**.
- **DU5 recovery is a published prefix**.
- **DU6 released replies survive**: either `Gone`, or the state is reached from `image d n s` by a suffix.
- **DU7 entry atomicity**.
- **DU8 live = replay**: `decode ∘ encode = id` on logged requests.
- **DU9 projection**: there is no volatile field in `σ`.
- **DU10 classification**: Intact, Lost, or Refused.
- **DU11 locality**.
- **DU12 Gone absorbing and silent**.
- **DU13 loss before service**.
- **DU14 single pass = filter then scan**.
- **DU15 checkpoint transparency**: `load ∘ snapshot = id` on `Life σ`.
- **DU16 retire after publish**.
- **DU17 leaf before discard**.
- **DU18 admission acknowledgement after leaves**: generalized as "no `Accepted` reply while a ledger gap below the floor exists".
- **DU19 kept shares are a cache**.
- **DU20 `bytes_above_floor_durable`** (X20): every released reply that depends on a record at or above the floor depends on its bytes being durable.
- **DU21 `guard_sees_prior_activity`** (X29): within a round, `idle_ms` for step *i* reflects every earlier step's `activity` on the same stream.
- **DUR `keeper_refines_atomic_durable_keeper`** (B4 theorem R): `Gate × Disk` refines `Kernel.System` with `deliver`, `restart` (a stutter) and `lose`. **Negative theorems:** `early_release_breaks_DU6`, `publish_after_fail_breaks_DU6`, `frame_only_loss_breaks_DU6`. **Witnesses:** three, as in B4 §3.3.

**Takeover safety** (`Takeover/Guard.lean`, A-mono).
- **TQ1 `custody_fences_only_quiet`** (B2 K1): if a Custody grant at `e'` on `Q`, and a commit at `e < e'` on `A`, then some `k ∈ A ∩ Q` accepted at a local time at least `quiet_ms` before its grant.
- **TQ2 `custody_grants_separated`** (B2 K2).
- **TQ3 `holder_confirmation_counts`** (B2 K3).
- `role_binding` (B2 K8) is KK1. `active_is_definite` (B2 K5) is KK1 together with CR2.

**Repair decisions** (`Takeover/Decide.lean`; also Verus `stream_repair`).
- **TR1 `move_has_cause`**.
- **TR2 `spare_valid`**: uses `domain_ok`.
- **TR3 `no_useless_seal`**.
- **TR4 `quiet_evidence`**: `f+1` members answered quiet, and no answering copy is active.
- **TR5 `seal_above_observed`**.
- **TR6 `no_duel`**.
- **TR7 `loss_complete`**.
- **TR8 `shared_trigger`**.

**Liveness** (`Liveness/*`, A-sync(Δ, ρ), bounded response `∀ t ≥ GST, Pre → ∃ t' ≤ t + B, Post`).
- **LV1 `machine_terminates`**: `Seal`, `Observe` and the driver each decrease a lexicographic measure, `μS`/`μ` (B1 L20b–c, B2 L1). `Holder` decreases `μM` **per operation** (one `Submit`, one link, one move), not per machine (CE-M-5).
- **LV2 `seal_obstruction_free`**.
- **LV3 `holder_progress`**.
- **LV4 `logkeeper_never_obstructs`**.
- **LV5 `live_writer_restores`**.
- **LV6 `idle_stream_restored`**: includes `+ (r−1)·quiet_ms` for `r` custodians. Premise: the custodian's `Join` and `Promise` to the spare are never refused (KK12, KK16).
- **LV7 `one_fence_per_move`**.
- **LV8 `bounded_authority_growth`**.
- **LV9 `acknowledged_head_after_writer_loss`** (G13.3).
- **LC1 `leaseholder_never_fenced_by_logkeeper`**, **LC2 `custody_epoch_holds_no_rtdb_state`**, **LC3 `handoff_window`**: B2 §3.5, parameterized by the consumer gap.

**History** (`Attest/*`, B3 §3). Every hypothesis is a parameter.
- **HM1–HM6**: Merkle injectivity, inclusion and consistency soundness, completeness, `split`, path exactness.
- **HK1 `attest_truthful`**, **HK2 `true_of_holds`**, **HK3 `store_stutters`**, **HK4 `acceptance_crypto_free`**: the import check, extended by C.2.
- **HC1 `quorum_has_honest`**, **HC2 `certified_holds`**.
- **HV1 `authority_sound`**: includes zones, params and the roster binding.
- **HV2 `roster_sound`**.
- **HV3 `head_sound`**, **HV4 `cut_sound`**, **HV5 `inclusion_sound`**: the epoch derived via I-E.
- **HV6 `archive_sound`**.
- **HV7 `no_fork`**.
- **HV8 `epoch_stable`**.
- **HV9 `lower_bound`**.
- **HV10 `stable_under_extension`**.
- **HV11 `certifiable`**.
- **HV12 `end_terminal`**.
- **HV13 `domains_verified`**.
- **HV14 `genesis_unique`**: params included.
- **HS1 `survivors_agree`**, **HS2 `page_sound`**, **HS3 `declared_loss`**.
- **HX1**: a stated non-theorem, with a witness `example` (revocation is not protection).

**Contract** (`Contract/*`, B5 §3). These use no assumptions.
- **CS1–CS17** (B5 S1–S17). CS14 reads "after `end`, `seal` and `trim` stay permitted and `seal` returns `size`" (X10).
- **CH7 locality**.
- **CG1–CG9**: guarantees from `Linearizable`.
- **CK1 `check_sound`**, **CK2 `check_complete`** (unbounded), **CK3 `memo_sound`**.
- **CR1 `kernel_refines_contract`**: `KernelLaws x → Linearizable (calls x)`, by backward construction with H5 adoption.
- **CR2 `definite_classification`**: linked to `outcome.rs`.

**Time** (`Time/Stamp.lean`; U2b, in the wave).
- **TM1 `stamp_bound_sound`**: `f + 1` distinct valid stamps from a verified ensemble, under A-keys, EUF and A-clock for honest members, give `∃` an honest instant within `[min lower, max upper]` after the challenge existed.
- **TM2 `durable_before`**: if the challenge is `H(verified cut covering p)`, then `p` was committed before `max upper`. Uses HV4 and HInj.
- **TM3 `stamp_stateless`**: the stamp handler leaves every `Life` unchanged.

**Bridges and capstones.**
- **BR1 `kernel_laws_instance`** (`Kernel/ContractBridge.lean`): every `ImplReachable` execution yields a `KernelLaws` instance. `holderOrAdopted` comes from KL7, KL14 and KL20. `definite` comes from KL9 and KL17b. `fenceHint` comes from KL10. `shadow` comes from KL21 and KL22.
- **BR2 `writer_histories_linearizable`**: BR1 ∘ CR1.
- **CAP1 `concrete_journal_linearizable`** (`Guarantees.lean`): DUR ∘ `impl_refines` ∘ BR2, under `StoragePremise`, A-crash and A-writers. This is the top theorem: the shipped keeper protocol, with WAL and crashes, refines the contract.
- **CAP2 `no_fork_end_to_end`**: HV7 instantiated by `Kernel.Interface` from `Reachable`.
- **CAP3 `custody_safety_end_to_end`**: TQ1 and KK13 over the same run.

### C.4 Retire

Revision 2 (CE-X-2): every file below is first moved to `Logkeeper/Legacy/` by W8.0 with no
change in verdicts. "Port" means the new owner writes the new statement in a new file; "Delete"
happens only in step R (G.2), after the switch S. Until R, the legacy model, its links, trace
rows and controls stay green on `main`.

| File or declaration | Fate |
| --- | --- |
| `Kernel.lean` (old content: `Placement`, `generation`, `Authority.sealed/retired`) | Delete. The file becomes the aggregator. |
| `StreamReplacement.lean`, `Replace` trace rows, TLA `replacement` scenario | Delete. Drop the imports at `Logkeeper.lean` and `StreamTrace.lean:1`. |
| `JournalRefinement.lean` | Dissolve. The quorum lemmas go to `Kernel/Quorum.lean`; the `Kernel.Step` part (lines 104–236) is deleted. |
| `StreamReconfiguration.lean` | Dissolve. Entries and rank go to `Kernel/Entry`. The hand-off becomes KL1/KL15. `CutOK` and its lemmas go to `Kernel/Entry`. Certificates are restated as HC1. Genesis is restated as HV14. `certified_statement_is_committed` and `deleted_id_is_never_recreated` are deleted. |
| `StreamJournal.lean`, `StreamIO.lean`, `StreamIOWitness.lean` | Port `execution_refines_prefix_agreement`, `every_action_refines`, `seal_covers_acknowledged` and the witnesses into `Kernel/{System,Impl,Laws}`, then delete the files. |
| `StreamWriter.lean` | `Origins` becomes KL12. Retire `delete_quorum_blocks_live_quorum`. Delete the file. |
| `StreamRecovery.lean` | `recover_reply_exact` becomes KK9. `definitive_refusal_keeps_durable_state` becomes KK1. Retire `Run`/`Describes`. Delete the file. |
| `StreamRpc.lean` | Retire the delete and tombstone theorems. The rest goes to `Kernel/Observe`. Delete the file. |
| `StreamHead.lean`, `StreamRead.lean` | Port into `Kernel/Observe.lean` (KL21, KL22). Delete the files. |
| `StreamProposer.lean`, `StreamAsync.lean` | Generalize from `Fin 3`. Merge into `Liveness/Machine.lean` and `Kernel/Impl.lean`. Delete the files. |
| `StreamWAL.lean` | Keep (codecs). Delete `RoundEvent`, `RoundPublicationOrder` and `reply_has_a_synced_segment_and_published_end` once `link_gate_advance` lands. |
| `119-stream-journal/WALBridge.lean` | Retire. It is a special case of DU6. |
| `117-shared-wal/SharedWAL.lean` | Mark historical. DUR discharges its open obligation. |
| Lean link `may_seal ↔ SealAllowed` and scalar links `seal_matches`, `covers`, `acknowledged`, `outranks`, `sync_head_valid`, `round_publication`, `publication` | Replace with the links in D.4. |
| `119-stream-journal/{OrderedGrants,RecoveryBallot}.tla` (added on `main` after the snapshot) | Delete at R if U0(b); restate as kernel scenarios if U0(a). |

End state: `Kernel/`, `Attest/`, `Takeover/`, `Liveness/`, `Contract/`, `Time/`,
`StreamWAL.lean`, `StreamTrace.lean`, `DurableAcceptor.lean`, `PrefixAgreement.lean` and
`Guarantees.lean`. No other `Stream*.lean` file remains.

---

## D. Rust + Verus

### D.1 Verified kernel functions (pure, sans-IO: no `async`, locks, clocks, `Arc` or `tokio`)

| File | Functions | Area |
| --- | --- | --- |
| `history/src/kernel/authority.rs` (new) | `majority`, `gov`, `voters`, `epoch_at`, `valid_next`, `domain_ok`, `cut_of`, `cut_ok`, `rank`, `named_ensembles` | `kernel_authority` |
| `src/stream/keeper/kernel.rs` (new; absorbs `rules.rs::decide` and the acceptance predicates now in `chain.rs`, which W2 re-implements in `kernel.rs`; W4 deletes them from `chain.rs` at R) | `step`, `authorized`, `role_allows`, `guard_admits`, `tenure_admits`, `join_case`, `discard_admits` | `kernel_keeper` |
| `src/stream/proposer/seal.rs` (new) | `Seal::advance` | `kernel_seal` |
| `src/stream/proposer/holder.rs` (from `append.rs`) | `Holder::{advance, chosen}`, move sub-state | `kernel_holder` |
| `src/stream/proposer/outcome.rs` (new) | `classify`, `fenced_current`, `reports_active`, `definite` | `kernel_outcome` |
| `src/stream/proposer/{observe,read,driver,ticket}.rs` | `Observe::advance`, tickets, measures | `stream_proposer` |
| `src/stream/placement.rs`, `src/stream/repair/decide.rs` (new) | `due`, `spare`, `decide` | `stream_repair` |
| `src/stream/keeper/gate.rs` (new), `ledger.rs` | `Gate::advance`, `plan_round`, `may_discard` | `stream_durable` |
| `src/stream/keeper/checkpoint.rs`, `checkpoint_bytes.rs` | `CheckpointMachine::advance`, `snapshot`/`load_row` | `stream_checkpoint` |
| `src/stream/keeper/{wal_bytes,wal_layout}.rs` | `classify`, frame codecs, `round_end`, `replayable_prefix` | `stream_wal` |
| `src/stream/keeper/wal_replay.rs` | `replay_segment`, `recover`, `replay_routes` | `stream_wal_replay` |
| `src/stream/kwire/codec.rs` (new, `Accept` layout) | `Accept` canonical bytes and the WAL replay decoder | `stream_accept_wire` (replaces `stream_append_wire`, CM-11) |
| `src/stream/keeper/chain.rs` | `true_of`, `statements`, key-destruction predicate | `stream_chain` (restated) |
| `history/src/verify/rules.rs` (new) | `quorum`, `step_rule`, `head_fits`, `genesis_ok`, `roster_step`, `pick_survivor`, `page_positions_ok` | `history_rules` |
| `history/src/merkle.rs` | `split`, `root_from_path`, `consistency_roots`, `path` | `history_merkle` |
| `history/src/encoding.rs` | `bytes`/`decode` for every signed or hashed type | `history_encoding` |
| `contract/src/spec.rs` (new) | `decide`, `apply`, `permits`, `effects`, `view`, and scalar factors | `contract_spec` |
| `src/stream/stamp.rs`, `history/src/stamp.rs` | `stamp_statement`, `accept_bound` | `time_stamp` (U2b) |

### D.2 Thin shells (trusted residue, each with a CI grep gate)

| Shell | Rule | Gate |
| --- | --- | --- |
| `keeper/engine.rs` `Engine::run`, `wal.rs` `WalIo::execute` | One effect is one syscall, and every `Err` becomes `Failed`. `Released` is the only value the send path accepts. | No `done.send(`/`reply.send(` outside `execute` and the payload plan runner |
| `keeper/sigma.rs` | Applies the `step` delta to `σ`. Updates `Activity` from `activity`. | No `Refusal::` construction outside `kernel.rs` |
| `keeper/attest.rs` (new; legacy `round.rs` goes at R) | `sign_round` after `Synced`, before `Release` | No `verify(` in `keeper/{kernel,sigma,engine,plan,attest}.rs` |
| `writer/*`, `repair.rs`, `repair/custodian.rs` | Contract verbs and custodian actions go through the machines and `decide` | No `JournalError::Fenced` construction, `majority`, `voters`, `gov`, `rank`, `Link` construction or `KReply::` match under `src/stream/{writer,repair}` |
| `writer/{history,certify,authority}.rs` | Fetch bytes, call one `verify_*`, return | No signature or Merkle call outside `history::verify` |
| `contract/src/{reference,file}.rs` | `lock → decide → first refusal → persist Delta → apply → wake` | No decision logic outside `spec.rs` |

### D.3 Verus areas and laws (18 areas; `verification/verus/<area>/{area.json,laws.rs,proof.rs,README.md}`)

| Area | Laws (each with at least one production mutation control in `area.json`) |
| --- | --- |
| `kernel_authority` | two majorities intersect (generic `n`); `voters(Reconfigure)` is both ensembles; exactly one slot changes; `domain_ok` ⇔ no zone has more than `f` members; the seal epoch rises; `Reconfigure`/`End` keep the epoch; only `Seal`/`Reconfigure` after `End`; `cut_ok ∘ cut_of`; `rank` is prefix order within a ballot; `named_ensembles` returns every ensemble a `Reconfigure` after `known` names |
| `kernel_keeper` | KK1–KK20 as `ensures` on `step` (per request arm) |
| `kernel_seal` | completes only when quorate on every named ensemble; the winner has maximum `rank`; the `Seal` link follows the adopted chain; `Fenced`/`Active`/`Unauthorized` only before the first `Accept`; `decreases` |
| `kernel_holder` | `chosen` is per-entry, prefix-closed and monotone; a link needs both majorities; `Ok` implies covered and published; the withhold rule; the barrier waits on the joiner's `Accepted`; no `Promise` to members on a move; `End` only at `size = records`; Custody admits only `StartMove`; `decreases`. It absorbs `stream_append_batch`'s coverage laws. |
| `kernel_outcome` | `definite_requires_quorum`; `ended_requires_a_committed_end`; `unauthorized_is_definite`; `reports_active` (a majority of `Active`/`Fenced`, at least one `Active`, no grant pending); `fenced_current` is the maximum over the fencing replies and carries its tenure; the fence ensemble is taken at the span's **first** position |
| `stream_proposer` | ticket schedule (existing); the `Observe` majority and publication-wait laws (moved from `stream_writer`); `decreases` |
| `stream_repair` | TR1–TR8; `one_quiet_member_cannot_seal` |
| `stream_durable` | DU1–DU4, DU7, DU8, DU12, DU17, DU18, DU20, DU21; reserve admits record-free requests |
| `stream_checkpoint` | DU15, DU16 |
| `stream_wal` | existing laws plus `classify_lost_iff_header_ok_body_bad` (DU10) |
| `stream_wal_replay` | existing laws plus `replay_segment_invariant` (DU14), `recover_is_life_fold` |
| `stream_accept_wire` | canonical `Accept` bytes round-trip; the WAL decoder takes the fields directly from `KRequest::Accept`; controls mutate the tag, `floor` and the leaf/payload split |
| `stream_chain` | `a_keeper_attests_only_prefixes_of_its_committed_cut`; `signs_committed_head_not_accepted_tail`; `a_keeper_destroys_only_unreferenced_certified_keys` |
| `history_rules` | the B3 §4.2 table (quorum, chain step, roster, end, head, epoch, survivor, page) |
| `history_merkle` | `split`, inclusion and consistency equal the spec; exact path consumption; produced paths verify |
| `history_encoding` | round trip, injectivity, prefix-free domain tags |
| `contract_spec` | B5 §4.2 table |
| `time_stamp` (U2b) | `accept_bound` requires `f + 1` distinct verified members; the bound is `[min lower, max upper]`; `members` lists exactly the verified stamps |

**Retired (at step R):** `stream_keeper` (into `kernel_keeper`), `stream_writer` (into
`kernel_outcome` and `stream_proposer`), `stream_append_batch` (into `kernel_holder`) and
`stream_append_wire` (into `stream_accept_wire`). Until R, the retired areas stay green on
`main` against the legacy code.

**Toolchain constraint (CE-I-6).** Today's areas verify scalar factor functions, included by
`#[path]` with `--no-external-by-default` and no crate dependencies
(`verification/verus/stream_keeper/proof.rs:3`). Kernel types are therefore vstd-only:
`IdentityId` is `[u8; 32]`; payload bytes stay outside `step` behind `LogView` (a ghost `Seq`);
hashes are uninterpreted `spec fn`s; `H(genesis) = stream` is checked in the shell. W8.0 runs a
spike (a `verus_spec` `step` over a two-variant enum with a `Vec<[u8; 32]>`, translated and
linked end to end) and records the result in `verification/link/README.md`.

**Runner change (W8):**
- `verification/verus/run.py:51` requires every control to edit a file under `src/`. Extend
  that to `history/src/` and `contract/src/`, or the `history_*` and `contract_spec` controls
  cannot exist.
- `verification/formal-inventory.md` currently counts five areas, and eight exist on disk.
  W8 recounts after step R, not after the switch (CE-M-6). After R it counts 18.
- `run.py` discovers areas with `AREAS.glob("*/area.json")`, so adding an area needs no
  registration there. The area list that does need editing is the Verus step of
  `.github/workflows/test.yml` (CE-M-1), which W8 owns.

### D.4 Verus-to-Lean link equivalences (`verification/link/areas/<area>/`, after W8 splits the registry)

The "Gate" column sets **a floor** for each area's acceptance gate. The registry includes every
listed link. Each registered link has a Verus-side and a Lean-side control that fails in its
named equivalence. The scalar or per-arm form matches the translator's single-result
postcondition support (`verification/link/README.md`). The W8.0 spike qualified the "Stretch"
column for implementation. Each stretch link joins the gate when it lands.

| Area | Gate links (Verus `spec_*` ↔ Lean) | Stretch |
| --- | --- | --- |
| `kernel_authority` | `link_majority`, `link_gov`, `link_voters`, `link_epoch_at`, `link_valid_next`, `link_domain_ok`, `link_cut_ok`, `link_rank`, `link_named_ensembles` | — |
| `kernel_keeper` | per-arm: `link_join_case`, `link_promise_admits`, `link_accept_admits`, `link_fetch_admits`, `link_trim_admits`, `link_observe_activity`, `link_discard_admits`; scalars `link_authorized`, `link_role_allows`, `link_guard_admits`, `link_tenure_admits` ↔ `Kernel.Keeper.*` | `link_keeper_step` (whole step) |
| `kernel_seal` | `link_seal_phase_next`, `link_seal_report` ↔ `Kernel.Seal.*` | `link_seal_advance` |
| `kernel_holder` | `link_holder_chosen`, `link_holder_refusal` (X25), `link_holder_barrier_ready` ↔ `Kernel.Holder.*` | `link_holder_advance` |
| `kernel_outcome` | `link_outcome_classify` (absorbs B5's `link_contract_outcome`), `link_fenced_current`, `link_reports_active` ↔ `Kernel.Outcome.*` | — |
| `stream_proposer` | `link_observe_result` ↔ `Kernel.Observe.result`; `link_ticket_measure` ↔ `Liveness.Machine.μ` | `link_observe_advance` |
| `stream_repair` | `link_due`; per-arm `link_decide_*` (B2 §4.3) ↔ `Takeover.Decide.*` | `link_decide` (whole) |
| `stream_durable` | `link_gate_release`, `link_gate_halt`, `link_may_discard`, `link_reserve_admits` ↔ `Kernel.Durable.Gate.*` | `link_gate_advance` |
| `stream_checkpoint` | `link_checkpoint_step` ↔ `StreamWAL.PublishStep` (replaces `link_publication`) | `link_checkpoint_advance` |
| `stream_wal`, `stream_wal_replay` | existing links; `link_durable_end_wire`, `link_classify` | `link_recover_fold` |
| `stream_accept_wire` | `link_accept_layout` ↔ `StreamWAL.acceptLayout` | — |
| `stream_chain` | `link_true_of` ↔ `Attest.Keeper.TrueOf` | — |
| `history_rules` | `link_quorum`, `link_step_rule`, `link_head_fits`, `link_roster_step`, `link_pick_survivor`, `link_page_positions` | — |
| `history_merkle` | `link_split`, `link_inclusion_root`, `link_consistency_roots` (uninterpreted `leaf`/`parent` as Lean section variables) | — |
| `contract_spec` | seven scalar links: `link_holds`, `link_decide_seal`, `link_arg_ok`, `link_decide_put`, `link_decide_trim`, `link_decide_end`, `link_decide_create` (CE-M-2: B5's eighth, `link_contract_outcome`, lives in `kernel_outcome`) | `link_contract_decide`, `link_contract_permits`, `link_contract_effects` |
| `time_stamp` | `link_accept_bound` ↔ `Time.Stamp.acceptBound` | — |

**One author per link (CE-I-12).** The owner of a Verus area also owns the Lean definitions its
links target: W6 owns `Kernel/{Seal,Holder,Observe,Outcome}.lean`, and W3 owns
`Kernel/Durable/Gate.lean`. W1 owns `Kernel/{Entry,Keeper}.lean`, which land in Phase 1 before
W2 writes any Rust; W2 writes its `spec_*` functions to match them. W1 consumes the machines in
`Kernel/Impl.lean`. Rule for shared
definitions: a link author may change a Lean definition in another owner's file only by
request, and only if every law that file's owner proved still builds.

**Translator work (W8, early).** Four additions to `translate.py`, `mappings.py` and
`Bridge.lean`:
- emit structs and enums;
- map `Seq<(A, B)>` and `Map`;
- map `u128` to `Nat`;
- map uninterpreted `spec fn`s to Lean section `variable`s.

Each link has one Verus-side control (a comparison flip or dropped conjunct) and one Lean-side
control (a changed definition). Each control must fail inside its named equivalence.

**Chain of evidence:** Rust ⊨ Verus `spec_*` (Verus); `spec_*` = Lean definition (link); Lean
definition ⊨ laws (Lean); machines refine `System` (`impl_refines`); the concrete keeper refines
the atomic keeper (DUR); `System` refines the contract (BR2). **Trusted base:** the driver
(tickets), the translator, `WalIo::execute`'s syscall mapping, `sha2`/`ring`, and the Rust
checker's search loop (held to the Lean checker by differential replay).

### D.5 Negative controls (each must fail at the named place)

This table merges the boundary controls with duplicates removed. "V" is a Verus area,
"L" a Lean theorem, "T" a TLC invariant, "S" a simulation or replay check, "C" conformance or
corpus, and "G" a grep gate.

| ID | Mutation | Must fail |
| --- | --- | --- |
| NA1 | `voters(Reconfigure)` = old ensemble only | V kernel_authority; L KL1; T `link-outgoing-only` |
| NA2 | `domain_ok` admits `f + 1` in a zone | V kernel_authority, history_rules; L KL16a, HV13 |
| NA3 | after `End`, a record or a second `End` is valid | V kernel_authority; L KL17; T `end-then-repair` |
| NA4 | rank ignores links, or ignores `synced` | link `link_rank`; L KL5 |
| NK1 | `Promise` admits an equal epoch with another proposal or tenure | V kernel_keeper; L KL8; T nonce control |
| NK2 | `Accept` checks epoch and identity only (today's `rules.rs:364-369`) | V kernel_keeper KK3; L KL7 |
| NK3 | `Gone`/`Departed` promises an empty view | V KK7; T `departed-promises` forks |
| NK4 | sync with `start > cut`, or rewriting `log[..cut]` | V KK4; L KL3 |
| NK5 | the guard is dropped (`guard_admits = true`) | V KK1; L TQ1 replay; S race scenario; T `CustodyFencesOnlyQuiet` |
| NK6 | the guard applies to identical retries | V KK12; S wedge |
| NK7 | Custody admits a record | V KK8; L TQ trace replay; T `CustodyConfined` |
| NK8 | a client `Observe` resets `touched`, or a holder `Observe` does not | V KK11; S staged-restore scenario |
| NK9 | `Promise` from a `writers` identity opens Custody | V KK1 |
| NS1 | the seal completes on the known ensemble only | V kernel_seal; L KL18, KL1; T `seal-chain-head-only` |
| NS2 | `Seal` reports `Fenced` after an `Accept` was sent | V kernel_seal; L KL9b |
| NS3 | own re-seal re-elects | L KL11; C C4 |
| NH1 | `chosen` counts past an unchosen link | V kernel_holder; L KL1 |
| NH2 | link issued before the joiner's `Accepted` covers `p − 1` | V kernel_holder; L KL15b; T `JoinerHoldsHistory` |
| NH3 | a move sends `Promise` on abort | L KL19a |
| NH4 | withhold rule removed | L `Inv`; T `NoCommittedFenced` |
| NO1 | `Fenced` on one fenced reply, or while a lane is in flight | V kernel_outcome; L KL9a; S both checkers reject |
| NO2 | fence ensemble taken at the span's last position (revert of `0dfab407`) | V kernel_outcome; S move-inside-span witness |
| NO3 | `Ok` with coverage short by one (revert of `885c11f4`) | V kernel_holder; L KL13 |
| NO4 | `fenced_current` returns the requested epoch | link `link_fenced_current`; L KL10; C C3 |
| NO5 | `Ended` from an accepted but not committed `End` | V kernel_outcome; L KL17b |
| NO6 | `Unauthorized` mapped to `Unavailable` (today, `proposer/mod.rs:236-241`) | V kernel_outcome; C `UnauthorizedAsUnavailable` |
| NR1–NR10 | `seal-before-spare`, `seal-at-max`, `silent-is-quiet`, `ignore-learners`, `reseal-on-fenced`, `fresh-epoch-on-unavailable`, `quorum-off-by-one` (`\|Q\| ≥ f`), `notfound-not-lost`, `retired-not-lost`, `domain-blind-spare` | V stream_repair TR1–TR8; S scenarios 1–6 |
| ND1–ND19 | B4 §5 N1–N19 (release before sync; publish before sync; fsyncgate retry; apply before taking leaves; serve before `Lose` publish; trust `len`; frame-only loss; mid-fragment rotation; retire before `INDEX`; trim without leaves; `Accepted` with a gap; out-of-order release; `touched` in `σ`; sign before `write_round`; scrub not forwarded; `round_end` off by one; `done.send` outside `execute`; reply-before-sync build; `Fsync` on qualified hosts) | as B4 §5, with D-area names above |
| NV1–NV23 | B3 §5.4 N1–N23 (quorum of `f`; duplicate signers; roster signer; `size ≤ next.at` dropped (link control, not soundness); `previous` dropped; `Seal` epoch `≥`; two-slot `Reconfigure`; `roster_at` binding dropped; `domain_ok` `f+1`; `End` guard; `epoch_of` `≤`; Merkle branch swap; consistency off by one; trailing path; shared leaf/node tag (Lean); domain prefix dropped; `decode` without `finish`; stream-id check skipped; `true_of` admits the tail; link cut signed early; trim before leaf durability; survivor pick or page check; key destroyed while referenced) | as B3 §5.4 |
| NC1–NC30 | B5 §5.3 implementation faults (`ResealByIdentity`, `BothSealersWin`, `ReaderMutates`, `StaleWriterConfirmed`, `AckHeadBelowAck`, `EndIgnoresHead`, `AppendAfterEnd`, `RecreateEnded`, `WrongRetainedBytes`, `PollPastEnd`, `LoneRecordByteLimit`, `FencedAfterCommit`, `NonPrefixUnavailable`), 10 history mutations, 4 checker controls, 8 Lean spec controls, 6 Rust source controls | as B5 §5.3 |
| NT1 | Time: accept a bound from `f` stamps, or from two stamps by one keeper | V time_stamp; L TM1 |
| NX1 | `Kernel/*` imports `Attest.Crypto` or `Takeover.Clock` | G `audit_axioms.py` import check (HK4) |
| NX2 | any `sorry` or `axiom` under `Logkeeper/` | G `audit_axioms.py` |
| NK10 | `Join` from a `repairers` identity is `Unauthorized` | V kernel_keeper KK16; L LV6 witness; S "custodian restores an idle stream" |
| NK11 | `Accept` with `b.identity ≠ ctx.identity` is admitted | V KK17; L KL8 |
| NK12 | a Custody ballot's `Trim` is admitted | V KK8, KK10 |
| NK13 | the guard refuses `promised = none` | V KK12; L LV6 witness; S "custodian restores an idle stream" |
| NK14 | `Discard` of a keeper named by its own log's `gov` | V KK18; L KL1; T `stale-discard` |
| NK15 | `Join{Create}` on `Absent` without the member-key check | V KK16; L KL24; T `wipe-then-recreate` forks |
| NK16 | the reserve refuses `Promise`, or a link-only `Accept` | V KK19; S "full disk after writer loss" |
| NK17 | `Accept` ignores `floor` | V KK20; S learner `read` below floor returns no `Trimmed` |
| NO7 | `Holder` sends records, then reports `Full` from keeper replies | V kernel_holder; L KL25; C `FullAfterSend` |
| NB1 | `Observe` skips the named-ensembles loop | V stream_proposer; L KL21; T `stale-reader-after-move` |
| ND20 | the keeper starts with a `store_id` mismatch | S `keeper::tests::store_id_mismatch_refuses` |
| ND21 | `idle_ms` sampled once per round | V stream_durable DU21; L TQ1 trace replay; S race scenario |
| ND22 | the engine drops record bytes and keeps leaves above the floor | V stream_durable DU20; S crash enumeration |

**Every control is an entry in a runner** (CE-I-8): Verus controls in `area.json`, link controls
in `areas/<area>/controls.json`, Lean controls in a `run_*_controls.py` script owned by the
theorem's owner, TLC controls in `119-stream-journal/run.py` scenario entries, and simulation or
conformance controls as named tests (`#[test] fn control_<id>()` that assert the named check
fails). A gate that says "N*x* fails" means that runner exits 0 with every listed control
reported as failing where declared.

**Positive controls:**
- **P1.** There is no `Stale` reply. KL1–KL19 still prove, and TLC `stale-proposer` holds `NoFork`.
- **P2.** There is no admission signature. KL15b proves.
- **P3.** No keeper step reads a signature. HK4 passes.
- **P4.** A stale reader whose `known` precedes a committed `Reconfigure` returns a head covering every acknowledgement (TLC `stale-reader-after-move`; CS-S1).

---

## E. Deletions and move-outs

| # | Mechanism (where) | Verdict | Destination / replacement | Decision |
| --- | --- | --- | --- | --- |
| E1 | Timed originals: `Timed` entry, `StageOriginal`, stage packs, `LKSTAGED`, `Leaf.timing`, `timed_original_capacity`, the barrier's wait for timed reservations (`src/stream/timed.rs`, `keeper/timed*`, `writer/timed.rs`, `transport/timed_original.rs`) | Move out | **RTDB** records (authorization, effect, `Evidence`/`Refuse`; GL OD-1 flow) + G12 `stamp` | U2a |
| E2 | Receiver-certificate fields `deployment`, `cell`, `rtdb_image`, `service_scope` (`transport/timed_original.rs:31-35`) | Move out | **RTDB** evidence record | U2a |
| E3 | `SampleClock`, `QuorumClock`, `clock_queries`, `src/stream/clock.rs`, `writer/clock.rs` | Fold | `Stamp` (B.7) | U2b |
| E4 | Keyed opening: `open_keyed`, `namespace_genesis`, `StreamKey`, `OpeningClaim`, `writer/opening.rs`, `history/src/opening*`, `contract/src/key.rs`, `Genesis::{keyed, binding_bytes}`, `opening-range/RangeTransfer.tla` | Move out | **RTDB** root-stream bindings (RTDB §3) | U8 |
| E5 | Replay bookmark: `MarkReplay`, `ReplayBookmark`, `trim_with_bookmark`, `mark_replay`, bookmark in `Trim`/`Sync`/view/WAL | Move out | **RTDB**: every RTDB record envelope (at least `Lease` and `Checkpoint`) carries `replay_from: Option<Lsn>`, the newest clean checkpoint announcement. A cold reader reads the head record, follows the pointer and verifies the announcement as `bookmarked` does now (`db/src/replay.rs:783-830`). Forward reading from the floor is the fallback only. This is a G.5 obligation, not optional (CM-6). | U7 |
| E6 | `head`, `observed_head`, `published_prefix`, `published_head`, `confirm_writer_head`, `ObservedHead`, `HeadShare` request | Fold | `Reader::head(mode) -> View`; `Observe` replies carry the share | U6 |
| E7 | `Close`, `Delete` links, tombstones, `delete` without an epoch, `close`, `close_at`, `CloseSelection`, `close_selected`, `delete_stream`, `Deleted` | Fold | `End` + `end(s, e, size)`; `Ended{size}` | U5 |
| E8 | Deletion-erasure replies (`deletions`, `rotating_deletions`, `erased`, erase-mode rotation) | Delete | reply when `End`/floor is durable; reclamation in the background | U20 (OD-D3) |
| E9 | `verified_failure_domains`, `preserves_failure_domains` | Move out | **RTDB** over the public `journal_history::verify_authority(anchor, chain) -> VerifiedChain{ensemble, zones, …}`. RTDB checks "three distinct zones" itself (`db/src/journal.rs:226-234`, `crates/multi/src/main.rs:251`); G4 guarantees only "no zone holds more than `f`" (CM-7). | U4 |
| E10 | `verified_ensemble` (RTDB's, `journal-logkeeper/src/history.rs:426`; called from `server/src/multi/portable_backup/recovery_lag.rs:52`) | Re-point | **RTDB** over `VerifiedChain` (G.5). Logkeeper has no such function (CE-I-5). | U16 |
| E11 | `SealPolicy` (keeper and writer), `with_seal_policy`, `testing/cluster.rs:508` | Delete | identity classes (`role_allows`) | U14 |
| E12 | `History::consistency`, `Consistency` request/reply | Delete | `consistency_roots` stays inside `verify_cut` | U1 |
| E13 | Portable `Checkpoint` digest (D4) | Delete | private `Chain::resume` cache | U1 |
| E14 | `Damaged`, `Restore`, `restore.rs`, `restore_damaged`, `Restorations`, `Stream.damaged`, scrub marks | Delete | `Lose(s)` + G14 | U20 |
| E15 | `DATA/QUARANTINE`, `LKQUAR01`, quarantine I/O | Fold | `Lose(s)` WAL entry, `gone` row flag | U20 |
| E16 | Admission signature: `Statement::Admission`, `Reconfigure.admission`, `probe`, `may_admit`, `round::admission`, `valid_reconfigure`'s verify | Delete | durable `Accepted` (DU18) + barrier | U1 |
| E17 | `Statement::Head/Link`, `"logkeeper/link-commit\0"`, `may_sign_head/link` as safety rules | Fold | one `Committed` statement; `true_of` | U1 |
| E18 | `Leaf.{stream, at, writer_epoch, timing}`, `check_epoch` | Delete | leaf = payload digest; epoch derived | U1 |
| E19 | `LinkKind::{Enroll, Retire}`, `Writer::enroll/retire`, `journal_link`, roster branch in `extend_with` | Fold | journal-stream roster records | U17 |
| E20 | `Member.attestation` in stream ensembles | Move | roster entries | U2b |
| E21 | `Refusal::Stale`, `chain::stale`, `Seal.chain_head`, `Chosen::Stale`, `Stream::learn` | Delete | locate via `Departed` chains | U12 |
| E22 | `Io::current_fence` and the extra `Check` round | Delete | `fenced_current` over the fencing replies | U11 |
| E23 | `writer/recovery.rs`, `proposer/recovery.rs`, `Election`, `Recovery`, `SyncLane` | Fold | `Seal` | — |
| E24 | `writer/decision.rs` scalar predicates | Fold | `authority.rs`, `outcome.rs`, `Holder::chosen` | — |
| E25 | `(head, chain_head)` pair, `publication_cut`, `sync_head_valid`, `State::cut_link` | Fold | one entry-index `cut`; `cut_of`/`cut_ok` | — |
| E26 | Async barrier polling (`writer/reconfigure.rs:577-893`, `sleep(20ms)`) | Fold | `Holder` move sub-state | — |
| E27 | `Slot::{First,Second,Third}`, `[KeeperId; 3]`, `QUORUM = 2`, `CERTIFICATE_SIGNERS = 2`, `MAX_SHARES = 3`, `Ensemble = [Member; 3]`, Lean `Fin 3` | Generalize | `n` from `Params` | U3 |
| E28 | `Writer::rebalance`, `placement::rebalance`, `HealthyMove` | Delete | nowhere (ops can rebuild it later over `StartMove`) | U15 |
| E29 | Repairer `ATTEMPTS` loop, reseal on `Fenced`/`Unavailable`, public `repair_stream`, `gone`, `idleness`, repairer holding a full `Writer` | Delete/fold | `decide` + `Custodian` | U14 |
| E30 | `idle_after_secs` in repairer config | Move | `Params.quiet_ms` in the genesis | U10 |
| E31 | Per-keeper `stream_quota_bytes` (also `deploy/terraform/logkeeper-cluster/variables.tf`, `deploy/tests/bootstrap.sh`, `deploy/README.md`), RTDB binding quota field, writer per-lane capacity discard | Move | `Params.quota_bytes`. `Limits` is `deny_unknown_fields`, so step R updates the deploy files in the same commit (CE-I-5). | U10 |
| E32 | `contract/src/state.rs`, checker `Model::step/matches` | Delete | `contract/src/spec.rs` | U21 |
| E33 | `through == u64::MAX` branch, `Full.floor` | Delete | — | U21 |
| E34 | `SyncMode::Fsync` in production, silent `F_FULLFSYNC` fallback | Restrict | `cfg(feature = "testing")`; refuse to start unless qualified | U19 |
| E35 | `Create{genesis, roster}` with keeper-side roster verification; `Join{authority}` verification at the keeper | Fold | `Join{genesis}` + `Accept` from 0 (X1) | U1 |
| E36 | Enrollment proof of possession reusing `Statement::Admission` | Move | **operator tool** (`"logkeeper/possession\0"`), not read by any verifier | U1 |
| E37 | TJ §11.1 "Writer takeover" bullets; Study 118 holds vs grace | Move | **RTDB** (already RD §4.2, §4.4) | — |
| E38 | `Kernel.lean`, `StreamReplacement.lean`, `JournalRefinement` `Kernel.Step` part, TLA `replacement` | Delete | section C.4 | — |
| E39 | `RoundPublicationOrder`, `round_publication_events`, `publication_events` regex | Delete | `link_gate_advance`, `link_checkpoint_advance` | — |
| E40 | `WALBridge.lean` | Delete | DU6 | — |
| E41 | "Run one repairer" (TJ §5.6) | Delete | TQ2, TR6 | U14 |
| E42 | Managed writer grants, added on `main` after the snapshot: `history/src/grant.rs` (`WriterGrant`, `GrantChange`, `GrantTransition`), `writer/grants.rs`, `Stabilize`/`Grant` links, the logical writer generation, the `Prepare` request, `OrderedGrants.tla`, `RecoveryBallot.tla` | Delete | **RTDB** `Lease`/`WriterRelease` records, ordered with data by a conditional append at `head + 1` under the sealed ballot, as RTDB's own doc states: "Takeover stays RTDB's lease rule" (RTDB doc line 33, §4.2 line 496). Custody tenure plus `Fenced.tenure` covers "a repair seal changes no writer authority" (LC2). | U0 |
| E43 | `FinishPublication`, `recover_published_prefix`, `historical_published_cut`, `read_historical_record` (all on `main` after the snapshot; RTDB calls them from `db/src/multi.rs`, `multi/cold_sql.rs`, `multi/ordered_writer.rs`) | Fold | `head(Acknowledged)` (a committed view over any majority, needing no agreement among current promises) plus `verify_cut` over the `Observed` shares; `read` plus `verify_inclusion`. Split publication needs no repair request, because `Acknowledged` takes the maximum committed cut. | U0 |
| E44 | Per-residence proposer identities (`447e03e9`, `Writer::new_proposer`) | Fold | One handle is one session with a fresh `proposal` (B.6, U21); `IdentityId` is the transport identity (X24) | U0 |
| E45 | `Join` admission by signed authority, `may_create(named, key_held, …)`, `may_discard(member_of_tip, …)` with `verify_authority` at the keeper | Fold | `Join{genesis, role}` with key equality (X23) and `Discard{b}` (X22), both in `step` | U1 |

**Kept outside the kernel laws (layers):**
- `verified_writer_epoch`: a lower bound (U16);
- `release_finished_writer`, `with_lane_timeout`, `with_certify_interval`, `stats`: writer shell;
- `Envelope`, coalescing, pooled connections, `Busy`: implementation;
- `List`, scrub detection, metrics: maintenance. `Discard` is now a kernel request (X22), and `offline::forget` (a `Forget(s)` WAL entry) is modelled as `lose`, which A-loss counts;
- `offline::{inspect, verify}`: ops, opening storage through `recover`;
- `offline::forge_certified`: testing.

---

## F. Owner decisions

These consolidate GL, B1–B5 and the three critiques. The column **Proceeds** lists work that
can start on the recommended option. Under the strangler (G.1), new modules land beside the old
path and are unused until the switch S, so additive work is revertible. **Blocked** lists work
that must wait for the decision.

**Launch checkpoints (CE-X-3).**
- **Before Phase 0:** U23 (how the wave lands) and U24 (scope).
- **Before Phase 2 (any Rust type lands):** U0, U1, U5, U10, U13 and U14. The kernel types fix
  all of them, and W3, W4, W6 and W7 compile against those types.
- **Before the switch S:** U2a, U7 and U8, by one of: (a) decide them, so that R deletes the
  legacy features in one cut-over (**recommended**: the cut-over is hard, and shells cost more
  than deletion); (b) carry the legacy features into the new kernel as specified fields, which
  means proving a bookmark that no guarantee needs; (c) keep the legacy wire variants and
  postpone S until the decision. Every gate that names a U-blocked symbol is conditional on it.

| U | Decision (source IDs) | Options | Recommend | Proceeds regardless | Blocked until decided |
| --- | --- | --- | --- | --- | --- |
| **U0** | Managed writer grants on `main` after the snapshot (`60294046`; RTDB pins it, `rust/Cargo.toml:59-60`, and calls `stabilize_writer_grant`, `change_writer_grant`, `historical_published_cut`, `recover_published_prefix`, `read_historical_record`) (CM-1) | (a) re-base and absorb a logical generation into the kernel: a second ordering field in `Ballot`, a `Grant` link in `valid_next`, an expiry clock premise in G2; (b) re-base, delete grants (E42–E44), keep the lease as RTDB records ordered by conditional append, fold the historical reads into `head(Acknowledged)` + `verify_cut`; (c) stay on `521ad12d` and revert grants (not viable: RTDB pins them) | **(b).** The kernel stays smaller, no clock enters a G1–G9 premise, and the lease stays in the consumer, as RTDB's doc already says (line 33, "Takeover stays RTDB's lease rule"; line 496). RTDB loses "the repaired writer keeps its generation without re-sealing"; it pays one re-seal per custody move, which `Fenced.tenure` makes cheap. If (a) is chosen, KK8 and the tenure become redundant with the grant generation and are deleted (CM-17); the design must not carry both. | W8.0 re-base census; all Lean except `Kernel/Entry` `Ballot` | Phase 2 (launch checkpoint) |
| **U1** | Authentication out of acceptance; one statement; slim leaf; no admission signature; `Join{genesis}`; no portable checkpoint; no `History::consistency` (GL #13, #14, #16; OD-H1, H2, H8; X1) | (a) as built: signatures at acceptance, three statements, five-field leaf; (b) mandatory output-only layer, one `Committed`, leaf = digest | **(b)** | All Lean (Attest, Kernel), the verifier rules and Merkle areas | Phase 2 launch checkpoint; History format cut-over (W4 H1), keeper `Join`/`Accept` wire (W2) |
| **U2a** | Timed originals become RTDB records (GL OD-1; OD-H9; split from U2 by CM-9) | (a) keep the keeper's timed protocol; (d) RTDB records (authorization, effect, `Evidence`/`Refuse`) over `stamp` | **(d).** It needs Bijection's agreement on the `f + 1` clock premise. | Everything, including `stamp` (U2b) | Deleting `timed*` at R (W3, W6), RTDB's timed adapter, H4's timed fixtures |
| U2b | (not an owner decision) The keeper clock attestation primitive `stamp(challenge)` under roster attestation keys, replacing `sample_clock` (GL OD-10) | — | **In this wave.** R-G2 (the lease rule's clock agreement, RTDB §4.2) depends on it today. The verifier returns per-member bounds (B.7). | All | — |
| **U3** | Ensemble size (GL OD-2) | (a) fixed `n = 3`; (b) generic, deploy 3; (c) generic, with `n = 5` for the journal, root and activation control streams | **Generic kernel now; deployment (c)** | All generic-`n` code and proofs (`n = 3` is an instance) | Deployment configuration only |
| **U4** | Domain rule verified, with roster binding (GL OD-3; OD-H4) | (a) best effort; (b) never reduce distinct domains; (c) no zone holds more than `f` members, checked by keepers and verifiers, `Reconfigure` bound to `roster(roster_at)` | **(c)** | All | — (RTDB should be told that after a zone outage, `n = 3` streams stay at 2 members) |
| **U5** | One terminal link (GL OD-4; OD-A4, OD-H5, OD-C6; X10) | (a) keep `Close` and `Delete`; (b) `End` under the sealed epoch, `end(s, e) -> Lsn`; (c) `end(s, e, size)` conditional, `seal` and `trim` allowed afterwards, only `Seal` and `Reconfigure` links after `End` | **(c)** | Lean Kernel and Contract with (c) | Phase 2 launch checkpoint; Removing `delete`/`close_at` from the contract and `Writer` (W5 K4, W6), RTDB adapter |
| **U6** | `head(mode) -> View` (GL OD-5; OD-C5, OD-T4 view part; amended by CM-5, CM-13) | (a) keep four reads; (b) `View` with advisory `retained_bytes`; (c) `View` with exact `retained_bytes` and `quota`; (d) `View` without `quota`; `retained_bytes` exact for the session holding the stream (the `Holder` computes it), advisory for readers | **(d).** Keeper floors are per keeper, so a reader cannot be exact without a quorum floor; RTDB's writer predicts `Full` (`db/src/multi.rs:321-330`) and its reader tolerates `None` (`db/src/replay.rs:787-792`). `quota` is a genesis parameter. | Lean `Kernel/Observe`, `Contract/Spec` | Trait change (W5 K4), RTDB adapter |
| **U7** | Delete the replay bookmark (GL OD-6; CM-6) | (a) keep; (b) delete, with RTDB reading forward from the floor; (c) delete, with an RTDB `replay_from` pointer in its record envelope (E5) | **(c).** (b) turns a one-record jump into a scan of up to 262,144 records on every cold start while a hold is active (RTDB §4.3, §4.4; `db/src/multi.rs:1573-1584`). | All except removing the API | Deleting `mark_replay`/`trim_with_bookmark` while RTDB calls them (3 + 4 sites) |
| **U8** | Keyed opening leaves Logkeeper (GL OD-7; CM-8) | (a) keep; (b) client crate over the contract; (c) fold into RTDB root bindings; (d) deterministic keyed genesis: `genesis(key) = {journal, creator: namespace, nonce: H(key), roster_at: namespace.roster_at, params, members: rendezvous(H(key), roster(roster_at), one per zone)}`, a pure function in RTDB's adapter | **(d), else (b).** Readers keep local derivation (RTDB §4.6 "derive the address locally"), with no namespace stream, claim or freeze, and the keeper loses its namespace code (`state.rs:764`). (c) adds a root fence to every first open and a root stream per activation shard. Cost of (d): if a majority of the pinned placement retires, `create` is `Unavailable` and the namespace is re-commissioned. | All other work | Deleting `writer/opening.rs`, `history/src/opening*`, `contract/src/key.rs` (10 RTDB `open_keyed` sites) |
| **U9** | Salvage wording and page check (GL OD-8; OD-H7) | (a) as today; (b) "bounded by the newest survivor certificate" and `salvage_read -> VerifiedPage` | **(b)** | All | — |
| **U10** | Per-stream `Params` in the genesis: quota, `quiet_ms`, limits, `QUIET_MIN_MS`, `lane_timeout < quiet_ms/4` (GL OD-9; OD-T2, OD-T12) | (a) per-keeper and per-repairer config; (b) genesis `Params`; (c) journal-stream parameter | **(b)** | All | Phase 2 launch checkpoint; nothing else |
| **U11** | Seal contract statement: G2.6–G2.8, `Fenced` as a witnessed hint, refusals as a set, adoption in the contract, no `current_fence` round (OD-A1, A3; OD-C3, C4) | (a) the one-line doc and exact `Fenced`; (b) the stated rules | **(b)** | All | — |
| **U12** | Delete `Stale` (OD-A2) | (a) keep; (b) a hint; (c) delete | **(c)** | All | — |
| **U13** | Ballot and `Seal` link body (OD-A5, A8; OD-T9; X2) | (a) as today: `(epoch, identity)` checked on mutations, body `{identity, proposal}`; (b) full four-field ballot checked locally, body `{proposal, tenure}` | **(b)** | All | Phase 2 launch checkpoint; nothing else |
| **U14** | Custody tenure and the keeper-enforced quiet guard; `repairers` identity class; tenure exposed in `Fenced`/`View`; holder confirmation counts as activity; A-mono and `ρ`; the repairer's cause set; delete "run one repairer" (OD-T1, T3–T8, T10) | (a) status quo; (b) a repairer-only fix; (c) guard without a tenure; (d) guard plus a Custody tenure confined to links and exposed | **(d)** | All | Phase 2 launch checkpoint; nothing else |
| **U15** | Delete `rebalance` (OD-A6) | keep / move to ops / delete | **Delete** | All | — |
| **U16** | RTDB doc and API corrections (OD-A7, OD-T11, OD-H11, `verified_ensemble` to ops) | — | **Accept all.** They are RTDB-owned. | Logkeeper work | RTDB adapter wave (not this wave) |
| **U17** | Roster as journal-stream records (GL #19; OD-H3) | (a) `Enroll`/`Retire` links; (b) a `Roster` link; (c) records | **(c)** | Lean, verifier | Journal tool (W4 H6) |
| **U18** | Keeper destroys history keys (OD-H6) | (a) by hand; (b) the keeper destroys a key once it is unreferenced and fully certified, and the docs state that revocation is not protection; (c) plus forward-secure keys | **(b)** | All | — |
| **U19** | Durability primitive not a knob; I/O error exits; disk-full is backpressure (OD-D1, D4) | (a) as today; (b) `Full` sync only, refuse unqualified mounts, exit on error, free-space reserve | **(b)**, which combines OD-D1(b) and OD-D4(d) | All | — (supervisor contract documented) |
| **U20** | Damage that cannot be recomputed makes the stream `Gone`; `Lose` is a WAL entry; `List` reports `Lost`; `End`/`trim` reply once durable; the joiner acknowledgement certifies leaves (OD-D2, D3, D5, D6; GL #15) | (a) report only / quarantine file / checkpoint-gated reply; (b) as stated | **(b)** | All | — (add an alert on the `Lose` rate) |
| **U21** | The Lean contract model as single truth; handle = session; `Reader`/`Journal` split with a definite `Unauthorized`; small changes (OD-C1, C2, C7, C8) | (a) prose plus a Rust checker; (b) as stated | **(b)** | All | RTDB test audit (83 `NODE_1_IDENTITY` handles) before RTDB pins |
| **U22** | Settlement independence by trust base (OD-H10) | (a) genesis members only; (b) signer sets; (c) `trust_base()` | **(c)** | `trust_base()` in `history` (W4) | RTDB call sites |
| **U23** | How the wave lands (CE-X-4). The standing rule is "no long-lived side branches as integration points; land on `main`, then delete the branch" (session memory `pin-only-main-commits.md`) | (a) keep a `kernel/cutover` integration branch as an exception; (b) strangler on `main`: new modules land additively, each with a green `main` gate, then one switch commit S and one retirement commit R; RTDB re-pins only after R; (c) one agent does the whole Rust cut-over on one short-lived branch | **(b).** It keeps the owner's rule, gives every step a gate that can run (CE-X-1), and RTDB's pin (`6029404645`) is unaffected while `main` moves. | — | Phase 0 (launch checkpoint) |
| **U24** | What "end to end" covers (CE-I-11) | (a) Logkeeper only: the wave ends at a pinned `main` SHA; (b) add W9, the RTDB adapter on RTDB's own branch, gated by RTDB's tests against the pinned SHA; (c) as (b), with W9 starting against the step-1 kernel types so the API shape is tested before S | **(c)**, because the owner asked for the work "end to end". W9 finds adapter-level API mistakes while S can still change. RTDB follows the same land-on-main rule. | W1–W8 | W9 (launch checkpoint) |

**Not owner decisions (design, recorded):** every X-row of section 0 except where it is listed
under a U. This covers:
- one entry-index cut;
- the `(synced, len)` rank;
- the barrier with no signature;
- kernel record entries are abstract payloads, and history leaves are their digests (X20, revised from "entries are leaves");
- X20–X29 (revision 2), none of which changes a product guarantee: each restores a guarantee already stated;
- `Join` kept;
- covers, not rounds, as the release law;
- keep the durable-end marker;
- the retired-ballot rule;
- the lone-record limit is TJ §6.1 (the reference journal is wrong);
- `seal -> Lsn`.

---


## G. Implementation wave (Codex agents, Rex hosts)

Revision 2 replaces the serial Rust spine on a `kernel/cutover` branch with a strangler on
`main` (U23(b); CE-X-1, CE-X-4). New code lands beside the legacy path, every branch merges to
`main` with a green gate, one switch step **S** moves dispatch to the new path, and one
retirement step **R** deletes the legacy path.

### G.0 Host sheet and evidence (CE-I-9)

**Hosts.** The design host (`sachas-mini-2`) has almost no free disk, so nothing builds there.

| Host (Rex) | Role | Workstreams | Known setup |
| --- | --- | --- | --- |
| `macbook-pro-m1-rex.taild000a7.ts.net` (M1) | Rust build and qualification | W2, W3, W6, S, R | Clones under `~/code/cutover-qual/`; never touch `~/Local`. Cargo runs through `~/code/codesign-agents/guarded-cargo.py` under `mise exec cmake@3.31.12`. Rust 1.94.1. `rex run` returns no output, so capture with `rex -S HOST capture -b BLOCK`. Leave the `bijection-integration` session alone. |
| `sachas-macbook-pro-rex.taild000a7.ts.net` (M4) | Lean, history, contract | W1, W4, W5, W7, W8 | To be probed by W8.0. |
| `mac-mini-1-rex` | Overflow, seed shards | seed shards of G.4a | To be probed by W8.0. |

Each host has one wave directory, `~/code/kernel-wave/`, holding one git worktree per branch and
one shared `CARGO_TARGET_DIR=~/code/kernel-wave/target`. Lean `.lake` stays per worktree.

**First command of every agent** (`verification/wave/probe.sh`, written by W8.0): print the host,
`df -h ~`, `git rev-parse HEAD`, `cargo --version`, `lake --version`, `"$LK_TOOLS/verus" --version`,
`z3 --version` and `java -version`, and fail if any is missing or free disk is under 40 GiB.
`LK_TOOLS` names the Verus and z3 directory on that host (the design host's is
`/Users/sachaichbiah/code/codesign-agents/tools`, which holds Verus `0.2026.11.20.9da409b` and
`z3-4.16.0`). No gate hardcodes a path.

**Evidence bundle.** Every gate runs through `python3 verification/wave/gate.py <W> [<step>]`
(W8.0). The script runs the gate's command list (section G.2), fails any `cargo test` whose
summary reports zero tests run, fails if any listed control does not fail where declared, and
writes `verification/wave/evidence/<W>-<step>.md` with the commit SHA, the host, each command,
its exit code and its duration. That file is committed in the merge. Full logs go to
`.results/<W>/<sha>/` on the host. Wave commits never carry `[skip ci]`.

### G.1 Ground rules

- **Baseline.** Every branch starts from the `origin/main` SHA that W8.0 records at launch
  (today `60294046`, not the snapshot `521ad12d`). W8.0's re-base census assigns the 49 files
  that changed after the snapshot (G.2c).
- **Branches.** One short-lived branch per workstream step, `kernel/w<N>-<step>`, from current
  `main`. A workstream with a proof part and a Rust part uses separate branches (CE-M-3). Agents
  run `codex --dangerously-bypass-approvals-and-sandbox`, as the owner requested.
- **Strangler rule.** Before S, a branch may add files, and add items to existing files. It may
  not change or delete an item that the legacy path uses. Every behavior that changes goes into
  a new file. The whole workspace, legacy included, stays green on every merge.
- **Disjoint ownership.** Every path has exactly one owner (G.2, G.2c). A path not listed
  belongs to W8. G.2 supersedes every boundary §6 ownership column (G.2b).
- **Registration lines** are the only cross-owner edits, and the parent's owner adds them on
  request: `mod x;` / `pub mod x;` in a parent module; `import` in an aggregator; a scenario
  entry in `119-stream-journal/run.py`; a `[[lean_exe]]` in `lakefile.toml`; an area in the
  Verus step of `.github/workflows/test.yml` (CE-M-1).
- **Formatting.** `rustfmt --edition 2024 <changed files>` only. Never run workspace `cargo fmt`.
- **Cargo.** Every root-crate test command uses `--locked --features testing`; simulator runs
  add `-- --test-threads=1` (README.md:63; CE-I-1).
- **Global gate** (added to every step's own gate by `gate.py`):
  - `cargo test --locked --workspace --features testing` (legacy and new);
  - `(cd verification/lean && lake build)` with `globs = ["Logkeeper.+"]`;
  - `python3 verification/lean/audit_axioms.py` (no `sorry` or `axiom`; standard axioms only;
    import rules C.2; walks files on disk);
  - `python3 verification/verus/run.py --verus "$LK_TOOLS/verus" <touched areas>` and every
    legacy area, unchanged in verdict;
  - `python3 verification/link/run.py`.
- **Merging.** Each step merges to `main` once its gate is green, then its branch is deleted.
  RTDB re-pins only a pushed `main` SHA after R.

### G.2 Workstreams

Dependencies are listed in G.3. "Gate" lists commands that `gate.py` runs in addition to the
global gate.

**W8.0: Phase 0 infrastructure** (owner W8; about two days; first)
- Owns: `verification/wave/**` (new); `verification/link/{run.py, translate.py, mappings.py,
  Bridge.lean, README.md, inventory.md}`, the registry split (`specs.json`, `controls.json`,
  `Equivalences.lean` → `areas/<area>/`); `verification/verus/{run.py, README.md}`;
  `verification/lean/{Logkeeper.lean, lakefile.toml, lake-manifest.json, run_stream_traces.py,
  check_stream_trace.lean, run_stream_io_controls.py, audit_axioms.py (new), README.md}`;
  `verification/lean/Logkeeper/{Legacy/**, StreamTrace.lean, Guarantees.lean}`;
  `.github/workflows/test.yml`.
- Work:
  1. Re-base census: record the launch SHA, assign the post-snapshot files per G.2c, and
     re-count RTDB call sites on RTDB `origin/main` (GL §0 missed the grant and historical calls).
  2. Move the legacy Lean model to `Logkeeper/Legacy/*.lean` (namespace `Logkeeper.Legacy.*`),
     changing every import and fully qualified name in `specs.json`, `Equivalences.lean`,
     `StreamTrace.lean`, `run_stream_io_controls.py` and `119-stream-journal/run.py` in the same
     commit (CE-X-2). The `run.py` edit is a registration-like path change, done by W8 with W1's
     agreement.
  3. `lakefile.toml` `globs`; `audit_axioms.py`; aggregator stubs for `Kernel`, `Attest`,
     `Takeover`, `Liveness`, `Time`, `Contract`.
  4. Verus runner: accept controls under `history/src/` and `contract/src/` (`run.py:51`).
  5. `gate.py`, `probe.sh`, the evidence format.
  6. Spike (CE-I-6): a `verus_spec` `step` over a two-variant enum with a `Vec<[u8; 32]>`,
     translated and linked end to end. Record whether D.4's stretch links are attempted.
  7. Translator: structs, enums, `u128 → Nat`, `Seq` of pairs, uninterpreted `spec fn`s as
     Lean section variables.
- Gate: `python3 verification/link/run.py` and `python3 verification/verus/run.py --verus
  "$LK_TOOLS/verus"` green with **no change in verdicts**; `lake build` green; `audit_axioms.py`
  green on `main`; `python3 verification/lean/run_stream_traces.py --seeds 500` and
  `python3 verification/lean/run_stream_io_controls.py` unchanged; the spike's result committed
  in `verification/link/README.md`.

**W1: Lean kernel model and TLC** (Phase 1; proof-only)
- Owns (new files only): `verification/lean/Logkeeper/Kernel/{Quorum,Entry,Keeper,System,Laws,
  Impl,Interface,ContractBridge,TraceCheck,Acceptor,Prefix}.lean`;
  `verification/lean/Logkeeper/Kernel/run_kernel_controls.py`;
  `verification/119-stream-journal/{StreamJournal.tla, run.py, EXPECTED.md, README.md}`.
- Work: day 1, publish `Kernel/Entry.lean` and the `Keeper.lean` types (W2, W3, W6, W7 import
  them). Then KK1–KK20, KL1–KL25 over `System` (with `lose`, `wipe`, `Discard`); `impl_refines`
  against W6's machine definitions; `#eval` examples on 3 and 5 keepers. BR1–BR2 after W5's
  `Contract/Refinement`. TLC scenarios: `stale-proposer`, `departed-promises`,
  `end-then-repair`, 5-keeper 2-2-1, proposal and tenure in promises, leaves below the floor,
  `stale-reader-after-move`, `stale-discard`, `wipe-then-recreate`, first `WF_` fairness.
  **Design gate:** if KL1 or KL15 needs `Stale`, a signature or a ledger flag, stop and report.
- Gate: `lake build Logkeeper.Kernel`; `python3 verification/lean/Logkeeper/Kernel/run_kernel_controls.py`
  (NA1–NA4, NK1–NK4, NK11, NK14, NK15, NS1–NS3, NH1–NH4, NB1 each break their named theorem);
  `python3 verification/119-stream-journal/run.py` (every scenario holds, every control fails
  at its invariant, `EXPECTED.md` updated); `grep -rn "Fin 3" verification/lean/Logkeeper/Kernel`
  empty. KL/KK only in this gate; `impl_refines` and BR are in G.4b.
- Decisions: models U0(b), U5, U11–U14 as recommended. Independent of U2a, U7, U8.

**W2: Kernel types, authority, keeper step, new wire** (Phase 2)
- Owns: `history/src/kernel/{mod.rs, types.rs, authority.rs}` (new: `Ballot`, `IdentityId`,
  `Params`, `Link`, `Entry`, `Member`, `Genesis`, the B.1 functions); `src/stream/keeper/kernel.rs`
  (new); `src/stream/kwire/**` (new wire and codec, including the `Accept` layout); the additive
  `IdentityClass`, `repairers` and `IdentityId` derivation in `src/stream/transport.rs`;
  `verification/verus/{kernel_authority, kernel_keeper, stream_accept_wire}/**`;
  `verification/link/areas/{kernel_authority, kernel_keeper, stream_accept_wire}/**`.
- Work: B.1 and B.2 exactly, with the seven requests and the `Busy` backstop; `kwire` messages
  `Join`, `Promise`, `Accept` (with the shell's `certified` beside it, X26), `Fetch`, `Trim`,
  `Observe`, `Discard`, `Stamp`, `List`, `Enrollment`, `Read`, `Chain`, `Leaves`, `Path`.
  **First deliverable within one day: the types alone**, merged to `main`.
- Gate: `cargo test --locked -p journal-history kernel::`; `cargo test --locked --features testing
  --lib -- stream::keeper::kernel stream::kwire`; Verus `kernel_authority kernel_keeper
  stream_accept_wire`; their D.4 gate links; Verus controls NA1–NA3, NK1–NK17 fail;
  `git grep -nE "verify|Signature|ed25519|sha2|Sha256" -- src/stream/keeper/kernel.rs history/src/kernel`
  empty (P3, HK4).
- Decisions: Phase 2 launch checkpoint (U0, U1, U5, U10, U13, U14).

**W3: Durability** (Phase 1 Lean; Phase 2 Rust)
- Owns: Lean `verification/lean/Logkeeper/{Kernel/Durable.lean, Kernel/Durable/**, StreamWAL.lean}`;
  `verification/119-stream-journal/WALBridge.lean`, `verification/117-shared-wal/**`. Rust new
  files `src/stream/keeper/{engine.rs, sigma.rs, gate.rs, plan.rs, life.rs, store_id.rs}`, and
  additive items in `keeper/{wal.rs, wal_bytes.rs, wal_layout.rs, wal_replay.rs, wal_fuzz.rs,
  checkpoint.rs, checkpoint_bytes.rs, ledger.rs, ledger/**}` (new entry kinds, `LKKEEP06`);
  `src/stream/keeper/simulation/{crash.rs (new), semantic.rs, network.rs}`;
  `src/stream/testing/dst.rs`; `tests/keeper_wal_corruption.rs`; every `SyncMode` site
  (`keeper/durability.rs`, `transport.rs` `sync_mode` field, `transport/tests.rs`,
  `testing/cluster.rs` `SyncMode` lines, `simulation/network.rs`); `deploy/**` except what R
  edits; `docs/operator-guide.md`; `verification/verus/{stream_durable, stream_checkpoint,
  stream_wal, stream_wal_replay}/**` and their link areas.
- Work: B4 S1–S3, S5–S7, S9, S10 under this design's names: `σ`/`Activity` split calling
  `kernel::step` over a `PackView`; `Gate`; `plan_round` threading `Activity` (X29); the reserve
  (X28); `WalIo::execute`; `Lose(s)`, `Life`, `gone` flag, `LKKEEP06`; `CheckpointMachine`; DU17,
  DU18, DU20, DU21; `store_id` check (ND20); exit-on-error; `Fsync` behind `testing`; the
  `Stamp` dispatch arm. Lean DU1–DU21 (Phase 1, against W1's `Keeper` types).
- Gate (Lean): `lake build Logkeeper.Kernel.Durable`; the three witnesses and three negative
  theorems build. Gate (Rust): `cargo test --locked --features testing --lib --
  stream::keeper::engine stream::keeper::gate stream::keeper::plan stream::keeper::sigma`;
  `cargo test --locked --features testing --test keeper_wal_corruption`;
  `cargo test --locked --features testing --release --lib -- stream::keeper::simulation::crash
  --test-threads=1`; Verus `stream_durable stream_checkpoint stream_wal stream_wal_replay`;
  named tests `control_nd1` … `control_nd22` each assert their check fails;
  `git grep -n "done.send(\|reply.send(" src/stream/keeper/{engine,gate,plan}.rs` only inside
  `WalIo::execute` and the plan runner. DUR is in G.4b. The power-cut qualification is a
  human-run release qualification (TJ §15.1), not a merge gate (CE-I-8).
- Decisions: Lean independent. Rust at the Phase 2 checkpoint. Timed parts follow U2a, at R.

**W4: Authenticated history** (Phase 1 Lean and verifier; Phase 2 keeper and writer shells)
- Owns: `history/**` except `history/src/kernel/**`, with new code in `history/src/attest/**`
  (statement, encodings, `verify/rules.rs`, roster, `trust_base()`, `page_matches`,
  `stamp.rs` verifier) and the public `verify_authority`; `history/tests/differential.rs`;
  `src/stream/keeper/{attest.rs (new), chain.rs, round.rs, metrics.rs, metrics/**,
  tests/chain.rs}`; `src/stream/writer/{verify.rs (new), history.rs, certify.rs, authority.rs}`
  and their tests; `src/stream/journal.rs`; `src/main.rs`, `src/commands/**`;
  `tests/journal_cli.rs` (new); `verification/lean/Logkeeper/{Attest.lean, Attest/**}`;
  `verification/119-stream-journal/Theft.tla` (new); `verification/verus/{history_rules,
  history_merkle, history_encoding, stream_chain}/**` and their link areas.
- Work: B3 H0–H7 under this design's names: the `Committed` statement, slim leaf, roster
  records, the `Reconfigure` roster binding, zones and `Params` in the genesis, `Verified*`
  types with private constructors, `verify_authority` as public API returning zones (CM-7),
  keeper `true_of`/`statements`/`sign_round`/store image (X26)/key destruction, shares in
  `Observed`, the journal tool with roster records and a possession check, the `stamp` verifier
  returning per-member bounds (U2b).
- Gate: `cargo test --locked -p journal-history`; `cargo test --locked -p journal-history --test
  differential -- --mutants 100000` with 0 disagreements against the Lean reference
  `lake exe attest_exec` (a `[[lean_exe]]` registered by W8 on request); a public-API test
  `verify_authority_returns_zones`; Verus `history_rules history_merkle history_encoding
  stream_chain`; `lake build Logkeeper.Attest`; NV1–NV23 in `area.json` or named tests;
  `cargo test --locked --features testing --test journal_cli` (`journal init → enroll → rotate →
  reconfigure → retire → End → verify old cut and archive`).
- Decisions: Lean and verifier rules independent; format at the Phase 2 checkpoint (U1, U17).
  Deleting `opening*` follows U8, at R.

**W5: Contract** (Phase 1 Lean, checker, corpus; Phase 2 Rust)
- Owns: `contract/**`, with the new traits in `contract/src/next/**` beside the legacy ones
  until R; `contract/src/conformance/**` including the C1–C7 cases that W6 requests;
  `verification/lean/Logkeeper/{Contract.lean, Contract/**}`; `verification/lean/{contract_check.lean,
  run_contract_histories.py}`; `verification/contract/**`; `verification/verus/contract_spec/**`
  and its link area; `src/stream/keeper/simulation/{mod.rs, combined.rs, recovery.rs, guards.rs}`.
- Work: B5 K1–K5 and K8–K9 under this design's names: `spec.rs`; `next::{Reader, Journal}`;
  sessions; `end(s, e, size)`; `View` per U6(d); `Unauthorized`; `Ended`; `Page.ended`; `Delta`
  persistence; the checker with H5/H6; golden corpus; CS1–CS17, CH7, CG1–CG9, CK1–CK3, CR1.
  Simulation: new `seeded_next_*` tests in its files, driving W6's `testing::next` cluster.
- Gate: `cargo test --locked -p journal-contract --all-features`; `lake build Logkeeper.Contract`;
  `python3 verification/lean/run_contract_histories.py --golden`; `python3
  verification/lean/run_contract_histories.py` (Rust and Lean agree on the corpus and 24
  seeded histories × 2 references); Verus `contract_spec`; NC1–NC30 as named tests. The
  "every simulator seed" clause moves to G.4a (CE-I-8).

**W6: Proposer machines, writer session, harness** (Phase 1 Lean machines; Phase 2 Rust)
- Owns: `verification/lean/Logkeeper/Kernel/{Seal,Holder,Observe,Outcome}.lean`; new
  `src/stream/proposer/{seal.rs, holder.rs, observe.rs, outcome.rs}`; new
  `src/stream/writer/session.rs` (the new `Writer: next::Reader + next::Journal`); all other
  `src/stream/proposer/**` and `src/stream/writer/**` except W4's files; `src/stream/{mod.rs,
  timed.rs, testing.rs}`, `src/lib.rs`; `src/stream/testing/**` except `dst.rs` and the
  `SyncMode` lines, with new `testing/next.rs` (a `Cluster` over W3's engine and W2's `kwire`)
  and `testing/selftest.rs`; `verification/verus/{kernel_seal, kernel_holder, kernel_outcome,
  stream_proposer}/**` and their link areas.
- Work: Lean machine definitions first (Phase 1), then `Seal` (tenure, `named_ensembles`),
  `Holder` (move, `End`, Custody restriction, X25 refusals, floor on `Accept`), `Observe` (X21),
  `outcome.rs`, generic `Effects::Send`, the retired-ballot set, own re-seal, `due` from `watch`,
  H1–H9 self-tests (A.4).
- Gate: `cargo test --locked --features testing --lib -- stream::proposer stream::writer::session
  stream::testing::selftest`; conformance on both new clusters: `cargo test --locked --features
  testing --lib -- stream::testing::next::conformance` (CE-I-2); Verus `kernel_seal kernel_holder
  kernel_outcome stream_proposer`; NS1–NS3, NH1–NH4, NO1–NO7, NB1 fail; the D.2 thinness grep
  over `session.rs` and the new machine files.
- Decisions: Phase 2 checkpoint. Deleting `timed.rs`, `clock.rs`, `opening.rs` and the
  bookmark API follows U2a, U8 and U7, at R.

**W7: Takeover, repair, liveness, time** (Phase 1 Lean; Phase 2 Rust)
- Owns: `src/stream/repair.rs`, `src/stream/repair/**` with new `decide.rs`, `custodian.rs`,
  `pass.rs`; `src/stream/placement.rs`; new `src/stream/stamp.rs` (legacy `clock.rs` stays until
  R); `src/stream/keeper/simulation/{repair.rs, reconfigure.rs}`;
  `verification/lean/Logkeeper/{Takeover.lean, Takeover/**, Liveness.lean, Liveness/**,
  Time.lean, Time/**}`; `verification/lean/run_decide_replay.py` (new);
  `verification/119-stream-journal/Custody.tla` (new); `verification/verus/{stream_repair,
  time_stamp}/**` and their link areas.
- Work: `due`, `spare` with `unavailable` (CS-S12), `decide`, `Custodian` (with `Join` and
  `Discard`), `Repairer::pass`; TQ1–TQ3, TR1–TR8, LV1–LV9, LC1–LC3 with `Nat` ms and ppm;
  `stamp` (U2b), TM1–TM3; sim scenarios 1–10 plus "custodian restores an idle stream".
- Gate: `cargo test --locked --features testing --lib -- stream::repair stream::placement
  stream::stamp`; Verus `stream_repair time_stamp`; `lake build Logkeeper.Takeover
  Logkeeper.Liveness Logkeeper.Time`; `python3 verification/lean/run_decide_replay.py` (every
  recorded `(Observation, Decision)` pair equals `lake exe decide_replay`); NR1–NR10, NK10,
  NK13 fail; `test $(grep -cvE '^\s*(//|$)' src/stream/repair/pass.rs) -le 300`.

**W8: Integration, switch, retirement, evidence, docs** (Phases 0 and 3, S, R)
- Owns: as W8.0, plus `src/stream/keeper/simulation/playback.rs`;
  `verification/{formal-inventory.md, target-journal.md, writer-driven-endgame.md,
  check_journal_wire.py}`; root `README.md`; `tests/{cli.rs, testing_harness.rs}`. For S and R
  only, after every Phase 2 step has merged, ownership of these files transfers to W8:
  `src/stream/{mod.rs, transport.rs}` (dispatch), `src/stream/keeper/mod.rs`,
  `src/stream/writer/mod.rs`, `src/lib.rs`, `src/main.rs`, `contract/src/lib.rs`,
  `src/stream/testing/cluster.rs`, and the deletions listed for R.
- **S (switch).** Point transport dispatch at `kwire` and the new engine, re-export
  `session::Writer` and `next::*` at the public paths, construct the new cluster in
  `testing/cluster.rs`, and rewrite TJ's wire tables so `check_journal_wire.py` reads `kwire`
  (CE-I-8). Gate: G.4a.
- **R (retirement)** (CE-I-5). Delete: the legacy wire (`wire.rs`, `codec.rs`, `codec/**`),
  `keeper/{rules.rs, restore.rs, timed*, admission.rs}` and the legacy items in the other keeper
  files; `proposer/recovery.rs`, `writer/{recovery, decision, timed, clock, opening, grants}.rs`
  (each per its U); `history/src/{opening*, grant.rs}` and legacy types; `contract/src/{state.rs,
  key.rs}`; `Logkeeper/Legacy/**`; the legacy link areas `stream_keeper`, `stream_writer`, the
  Verus areas `stream_keeper`, `stream_writer`, `stream_append_batch`, `stream_append_wire`;
  `run_stream_io_controls.py`, `verification/lean/stream-async.md`,
  `verification/opening-range/RangeTransfer.tla`, the TLA `replacement` scenario,
  `OrderedGrants.tla`, `RecoveryBallot.tla`; the CI matrix entries for retired areas; the deploy
  quota configuration (E31); the Prometheus alerts and Grafana board entries whose meaning
  changes under E14/E15. Mechanically rename `next`/`seeded_next_` identifiers to their final
  names. Gate: G.4a again, plus `python3 verification/wave/absent_names.py` (every retired name
  in E1–E45 is absent from the tree) and `bash deploy/tests/bootstrap.sh`.
- **Phase 3.** Trace replay of kernel, durable, attest and repair rows; `Guarantees.lean`
  (G1–G14, CAP1–CAP3); TJ and FI rewrite (FI recounted after R); RTDB doc drafts (U16).
- Gate (Phase 3): G.4b.

**W9: RTDB adapter** (if U24(b) or (c); RTDB repository, own branch, same land-on-main rule)
- Owns: RTDB `rust/crates/journal-logkeeper/**` and the call sites listed in G.5.
- Work: G.5. Under U24(c) it starts against the Phase 2 types merged on Logkeeper `main`, and
  pins the R SHA at the end.
- Gate: RTDB's own `cargo test` for the touched crates and its DST, against the pinned
  Logkeeper SHA, with the RTDB guard wrapper on M1.

### G.2b Boundary step map (CE-I-3)

The boundary §6 tables are work lists, not ownership. An agent implements the steps mapped to
its workstream, and only in the files G.2 gives it. "—" means the step is dropped or already
covered.

| Boundary | Step → workstream |
| --- | --- |
| B1 `1-authority.md` §6 | K0 → W8.0 (Legacy move) and R; K1, K2 → W1; K3 → W1 (`Impl`, `TraceCheck`) and W6 (`Seal`, `Holder`, `Live` → `Liveness/Machine` W7); K4 → W1; R1, R2 → W2; R3, R4 → W6; R5 → W6 (writer) and W7 (`placement`, `repair`); R6 → W5; L1 → W8.0; L2 → each area's owner; E1 → W8 Phase 3; D1 → W8 Phase 3 |
| B2 `2-takeover.md` §6 | T0 → W8 Phase 3; T1, T2, T11 → W7; T3 → W2 (kernel rule, `repairers`) and W3 (WAL promise encoding); T4 → W2 (`Params`) and W4 (genesis encoding); T5, T8, T9 → W7; T6 → W6; T7 → each area's owner; T10 → W5; T12 → W1 (`StreamJournal.tla`) and W7 (`Custody.tla`); T13 → W8; T14 → W8; T15 → W9 |
| B3 `3-history.md` §6 | H0, H1, H2, H3 → W4; H4 → each area's owner (W8 translator); H5 → W4 (attest) and W2 (wire); H6 → W4 (journal tool) and W6 (`writer/reconfigure.rs`); H7 → W4 (`differential.rs`, `Theft.tla`), W8 (trace replay); H8 → W8; H9 → W9 |
| B4 `4-durability.md` §6 | S0 → R (W8), per U2a/U5/U20; S1, S2, S3, S5, S6, S7, S9, S10 → W3 (S9's `testing/cluster.rs` lines are W3's `SyncMode` lines; S10's `playback.rs`, `StreamTrace.lean` and `run_stream_traces.py` → W8); S4 → W3 (its link areas) and W8 (regex retirement); S8 → W3 (`Refinement.lean`) with W1 (`lose` in `System`); S11 → W8 |
| B5 `5-contract.md` §6 | K0 → section F; K1–K5 → W5; K6 → W5 (`contract_spec` area) and W8 (translator, registry); K7 → W6; K8 → W5 (its simulation files) and W7 (`simulation/repair.rs`); K9 → W5; K10 → R (W8); K11 → W9 |

### G.2c Overlaps resolved (CE-I-4) and post-snapshot files

| Path | Owner | Others request | Resolution |
| --- | --- | --- | --- |
| `tests/cli.rs` | W8 | W4 | W4's journal end-to-end test lives in new `tests/journal_cli.rs` (W4). |
| `Liveness/Machine.lean` | W7 | W1 | W7 writes it fresh over W6's machine definitions; nothing extends `Legacy/StreamProposer`. |
| `Attest/{Certificate,Chain}.lean` | W4 | W1 | W4 restates from `Legacy/StreamReconfiguration` (read-only); W1 deletes nothing. |
| `119-stream-journal/run.py` | W1 | W3, W4, W7 | Scenario entries are registration lines; retiring `WALBridge` from `run.py` happens at R. |
| `SyncMode` sites | W3 | W2, W6 | W3 owns every `SyncMode` line, including in `transport.rs` and `testing/cluster.rs`. |
| `keeper/chain.rs` predicates | W4 | W2 | W2 re-implements the acceptance predicates in `kernel.rs`; W4 removes them from `chain.rs` at R. |
| `history/src/stamp.rs` (`verus_spec`) | W4 | W7 | W7 asks W4 for the attributes; W7 owns the area and its controls. |
| `history` types `Link`, `Member`, `Genesis` | W4 (legacy), W2 (`history/src/kernel/`) | — | New types live in `history::kernel`; legacy ones are deleted at R. |
| `tests/testing_harness.rs` | W8 | W4, W6 | Legacy content untouched until R; new harness tests go to W6's `testing/selftest.rs`. |
| `SealPolicy` (`keeper/mod.rs`, `writer/mod.rs`, `testing/cluster.rs:508`) | W8 at R | W3, W6 | Deleted in R in one commit; nobody deletes half before. |
| post-snapshot: `history/src/grant.rs`, `writer/grants.rs`, `OrderedGrants.tla`, `RecoveryBallot.tla` | W8 at R (U0(b)) | — | Untouched until R. Under U0(a) they go to W4, W6 and W1. |
| post-snapshot: `deploy/terraform/**`, `deploy/tests/bootstrap.sh` | W3 (R edits for E31) | — | |
| post-snapshot changes in files G.2 already assigns | the G.2 owner | — | W8.0's census lists each. |

### G.3 Dependencies and order

```
Phase 0  W8.0 (re-base census, Legacy move, globs, audit, registry split, runner, gate.py, spike,
               translator)                                                         ──> all
         Owner: U23, U24 recorded
Phase 1  (proof-only, merge to main independently)
         W1 Entry+Keeper types (day 1) ─┬─> W1 System/Laws (design gate) ──> W1 Impl (needs W6 Lean machines)
                                        ├─> W3 Durable/{Gate,Disk} ──> W3 Refinement (needs W1 System+lose)  [G.4b]
                                        ├─> W6 Lean Seal/Holder/Observe/Outcome
                                        └─> W7 Takeover/Guard/Decide; Liveness (needs W6 Lean machines)
         W1 Interface (I-Leaves as hypothesis) ──> W4 Attest/{Statement..Salvage}
         W4 Attest/{Crypto,Merkle}; W4 verifier rules (Rust, additive)
         W5 Contract/*, checker, corpus  ──> W1 BR1/BR2 (needs Contract/Refinement)  [G.4b]
         Owner: U0, U1, U5, U10, U13, U14 recorded  (Phase 2 checkpoint)
Phase 2  (Rust, additive on main)
         W2 types (day 1) ──> W2 authority + kernel.rs + kwire
           ├─> W3 engine (needs kernel::step, kwire)
           ├─> W4 keeper attest, writer verify shells (needs kernel types)
           ├─> W5 spec.rs, next traits (needs Tenure, Ballot types)
           └─> W6 machines + session + testing::next (needs kwire, W5 next traits, W3 engine for the cluster)
                 └─> W7 custodian + pass (needs W6 machines)
         W9 adapter against the Phase 2 types (U24(c))
         Owner: U2a, U7, U8 recorded  (switch checkpoint)
Switch   S (W8) ──> gate G.4a ──> merge to main
Retire   R (W8) ──> gate G.4a + absent names + deploy ──> merge to main ──> RTDB re-pins (W9)
Phase 3  W8 Guarantees.lean, CAP1–3, trace replay, TJ/FI ──> gate G.4b
```

**Parallelism.** Day 1: W8.0, and once its Legacy move lands, W1, W3 (Lean), W4 (Lean and
verifier), W5, W6 (Lean) and W7 (Lean): seven agents. Phase 2: W2 first (types on day 1), then
W3, W4, W5 in parallel, W6 once W3's engine and W5's traits exist, then W7.

### G.4a Switch and retirement gate (CE-I-10)

```sh
python3 verification/wave/gate.py S     # runs the list below and writes evidence/S.md
cargo test --locked --workspace --all-features
LOGKEEPER_SIM_SEEDS=10000 cargo test --locked --features testing --release --lib seeded_ -- --test-threads=1
                                        # sharded 5000 + 5000 over M1 and mac-mini-1; budget 3 h per shard
cargo test --locked --features testing --release --lib -- stream::keeper::simulation::crash --test-threads=1
python3 verification/verus/run.py --verus "$LK_TOOLS/verus" kernel_authority kernel_keeper kernel_seal \
  kernel_holder kernel_outcome stream_proposer stream_repair stream_durable stream_checkpoint stream_wal \
  stream_wal_replay stream_accept_wire stream_chain history_rules history_merkle history_encoding contract_spec \
  time_stamp                            # 18 areas (time_stamp is U2b, so never conditional)
python3 verification/link/run.py        # exactly the D.4 gate links
(cd verification/lean && lake build Logkeeper.Kernel Logkeeper.Attest Logkeeper.Contract Logkeeper.Takeover)
python3 verification/lean/audit_axioms.py
python3 verification/lean/run_stream_traces.py --seeds 2000
python3 verification/lean/run_contract_histories.py
python3 verification/119-stream-journal/run.py
python3 verification/check_journal_wire.py
```

Also: the D.2 grep gates are empty for the new files; KK1–KK20 and KL1–KL25 build with standard
axioms; `git grep -n "Fin 3\|\[KeeperId; 3\]\|QUORUM = 2\|CERTIFICATE_SIGNERS" -- src history
contract verification/lean/Logkeeper/Kernel` is empty (after R, over the whole tree).

### G.4b Evidence-complete gate (Phase 3)

- `lake build` of the whole package, including DUR, `impl_refines`, BR1–BR2, CR1, LV1–LV9,
  TQ/TR, TM and `Logkeeper.Guarantees`, with `#print axioms` standard for G1–G14 and CAP1–CAP3.
- `python3 verification/lean/run_stream_traces.py --seeds 10000 --shard i/3` on three hosts
  (budget 2 h per shard; CE-M-4). CI keeps `--seeds 500`.
- FI shows every guarantee G1–G14 with a Lean theorem, its Verus areas and its evidence; no
  "Modeled" row remains for J5; "Not covered" no longer lists the repairer or
  `Writer::reconfigure`; a name-existence script finds every FI and TJ name.
- Release qualification, human-run and outside every merge gate: the power-cut procedure of
  TJ §15.1 on M1 and M4 with an `LKKEEP06` build and the reply-before-sync negative build.

### G.5 RTDB adapter (W9 under U24(b)/(c); otherwise RTDB-owned after the R pin)

- `head(mode)` and `View` per U6(d); `end(s, e, size)`; `Ended`; `Unauthorized`; `Reader` for
  the attester; `Fenced.tenure` (skip the competing-seal wait for Custody); `writer_attempt`
  seeded from `View.epoch`; genesis `Params` (`quiet_ms` satisfying O-R2).
- `close_at(stream, through, floor)` (`server/src/multi/activation/recovery.rs:1271-1283`) →
  `seal(e)` + `end(s, e, size)` + `verify_cut(size)`, with RTDB W5 ("no trim after a permanent
  close") restated as an RTDB invariant (CM-14).
- Every RTDB `seal` and `head` site maps `ended` to its old `Deleted` handling, failing closed
  (R-G7); `multi/src/application/disposal.rs:428-440` checks `View.ended` instead of
  `Err(Deleted)` (CM-14).
- `verified_failure_domains` (`db/src/journal.rs:226-234`, `crates/multi/src/main.rs:251`) and
  `verified_ensemble` (`server/src/multi/portable_backup/recovery_lag.rs:52`) → RTDB code over
  `journal_history::verify_authority` (CM-7).
- The replay bookmark → `replay_from` in RTDB's record envelope (U7(c), E5).
- Managed grants (U0(b)) → `Lease`/`WriterRelease` records; `historical_published_cut`,
  `recover_published_prefix`, `read_historical_record` → `head(Acknowledged)`, `verify_cut`,
  `read`, `verify_inclusion` (E42–E44).
- `sample_clock` → `stamp` with per-member bounds (U2b); the timed-original protocol as records
  (U2a).
- Keyed opening → the deterministic keyed genesis (U8(d)).
- Harness changes of A.4: `move_stream` versus `move_stream_custody`, the new `FaultJournal`
  faults, `Options.limits` → `Params`.
- `trust_base()` in settlement (U22); the doc corrections of U16; the test audit of U21.

---

## H. Critique resolutions

Every finding of the three critiques, with its resolution. **Fixed** means the design changed;
the "Where" column names the place. **Fixed (modified)** means the fix differs from the
critique's proposal, for the stated reason. **Rejected** means the design is unchanged, for the
stated reason. Findings that change a product guarantee are owner decisions in section F.

### H.1 Soundness (`critique-soundness.md`)

| ID | Sev. | Finding | Verdict | Resolution | Where |
| --- | --- | --- | --- | --- | --- |
| CS-S1 | blocking | Stale reader misses acknowledged records after a move | Fixed | `Observed` carries `links` above `after_link`; `Observe` runs the read-only named-ensembles loop through `authority::named_ensembles`, shared with `Seal`; KL21 hypothesis `known ⊑ C(s)`; TLC `stale-reader-after-move`; control NB1; P4. Not an owner decision: restores G5 as stated. | X21, B.1, B.2, B.2 machines, C.3 KL21, D.4, D.5 |
| CS-S2 | blocking | Custodian cannot `Join` a spare | Fixed | `Join` admitted for `Writer \| Repairer`; KK16; NK10. | X23, B.2, B.3, G9 |
| CS-S3 | blocking | Kernel over digests, contract over bytes | Fixed | Kernel generic over `Payload`; `leaf` only at I2; refinement relation leaf-below/bytes-above floor; DU20; ND22. | X20, A.1 rule, G4, B.1, B.4, B.8 I2, C.3 |
| CS-S4 | important | Ballot identity unbound; only `Promise` checks the role | Fixed | `Ctx.identity`; authorization on `Promise`, `Accept`, `Fetch`, `Trim`, `Discard`; `Trim` needs Writer tenure; holder confirmation needs identity; KK17; NK11, NK12. | X24, B.2, G2, G9, KK10, KK11 |
| CS-S5 | important | Amnesia defense removed; A-identity dropped | Fixed (modified) | A-identity restored in A.1 and enforced mechanically by a `store_id` check at start (ND20); `Join{Create}` requires `(keeper, key) ∈ genesis.members`; `wipe` action in `System`; KL23, KL24. The key check alone does not stop the critique's schedule when the identity directory (with its key) survives a wipe, which is why the `store_id` check carries the defense. | A.1, X23, B.2, B.4, C.3 |
| CS-S6 | important | Guard refuses the joiner's promise | Fixed | Guard exemption `promised = none`; a fresh `Join` is not activity; KK11, KK12; NK13; LV6 premise. | B.2 Promise, Join; C.3 |
| CS-S7 | important | Disk-reserve deadlock after writer loss | Fixed | Every record-free request is admitted from the reserve; KK19; NK16. | X28, G6, B.2, B.4 |
| CS-S8 | important | Learner's floor never set | Fixed | Option (a): `Accept` carries `floor`; KK20; NK17. | X27, B.2 |
| CS-S9 | important | `idle_ms` outside `plan_round` | Fixed | `plan_round` threads `Activity`; DUR over `(σ, touched)`; DU21; ND21. | X29, B.4, C.3 |
| CS-S10 | minor | `Join`/`Life` inconsistencies | Fixed | KK7 excludes `Join`; `Departed` answers `Join` with `Ended{size}` or `Departed`, which `create` maps to `Ok`; learner re-`Join` on an ended stream is `Joined` (the `role` field separates it from `Create`). | X23, B.2, G7, KK7 |
| CS-S11 | minor | Custody rule placed in `valid_next` | Fixed | Moved to `tenure_admits` in the `Accept` rule; `Trim` tenure check per CS-S4. | B.1, B.2, KK8 |
| CS-S12 | minor | `spare` and departed copies | Fixed | `spare(..., unavailable)` excludes `Departed`/`Gone` answers. `Join` on `Departed` stays refused (CM-3 offered either). | B.3, X22 |
| CS-S13 | minor | Assumption rule contradicts A-crypto's "used by G7" | Fixed | Rule states G7's "never reused" clause uses `TruncInj`; nothing else in G1–G9 uses A-crypto. | A.1 |
| CS-S14 | minor | `Full` vs `Busy`; KK15 link exemptions | Fixed | Disk reserve and keeper backstops answer `Busy` (classified `Unavailable`); contract `Full` is the holder's quota refusal; the quota counts records only. | X25, X28, G6, KK15 |

### H.2 Minimality and consumer fit (`critique-minimality.md`)

| ID | Sev. | Finding | Verdict | Resolution | Where |
| --- | --- | --- | --- | --- | --- |
| CM-1 | blocking | Design based on a superseded `main`; RTDB depends on managed grants | Fixed | Verified: `origin/main` = `60294046`, 18 commits, 2,443 insertions; RTDB pins it. New owner decision U0, recommend (b); E42–E44; W8.0 re-base census; Phase 2 checkpoint. RTDB's own requirements doc keeps takeover in RTDB's lease rule (line 33). | header, U0, E42–E44, G.1, G.2c |
| CM-2 | blocking | Custodian cannot restore (Join + guard) | Fixed | As CS-S2 and CS-S6. | X23, B.2 |
| CM-3 | blocking | `Discard`/`Forget` remove votes outside the kernel | Fixed (modified) | `Discard{b}` is a kernel request with a syntactic rule over the keeper's whole log; `forget` is `lose`; KK18; NK14; TLC `stale-discard`. The critique's second condition ("never `synced` at a ballot whose `issued` named it") is replaced by checking `gov` over the whole accepted log, because a keeper cannot observe `issued`; the fence check on `b` covers the in-flight move. Spare exclusion chosen over re-`Join` of `Departed`. | X22, B.2, E kept-outside list |
| CM-4 | blocking | G7 has no kernel law; new `Join` breaks it | Fixed (modified) | Member-key check on `Join{Create}`; `Departed` answers; KL24 with `wipe`; TLC `wipe-then-recreate`; NK15. The proposal that a reconfigure joiner's `Join` names its `Reconfigure` is rejected: in B1's move the `Join` precedes the `Reconfigure` (`1-authority.md:363`). Instead a learner votes only once its log holds the `Reconfigure` naming it. | X23, G7, C.3 |
| CM-5 | important | `Full` and other refusals cannot be definite | Fixed | The `Holder` decides `TooLarge`, `Conflict`, `Trimmed`, `Full` before sending; keeper checks are `Busy` backstops; KL25; NO7. Changes U6's recommendation (OWNER DECISION, U6(d)). | X25, B.2, G3, U6 |
| CM-6 | important | U7 misreads `mark_replay` | Fixed | U7 adds option (c), recommended: deletion plus an RTDB `replay_from` envelope pointer as a G.5 obligation. | E5, U7, G.5 |
| CM-7 | important | E9/E10 send RTDB runtime calls to "ops" | Fixed | Destination RTDB over public `verify_authority` returning zones; W4 public-API test; G.5 lists both call sites. | E9, E10, B.5, G.2 W4, G.5 |
| CM-8 | important | U8(c) loses local address derivation | Fixed | U8 adds option (d), the deterministic keyed genesis, recommended; else (b). | U8 |
| CM-9 | important | G12 is an R-G2 need; U2 couples it to timed originals | Fixed | U2 split: U2a (owner decision) and U2b (in the wave); verifier returns per-member bounds; R-G2 added to G12. | G12, B.7, U2a/U2b, G.2 W7, G.4a |
| CM-10 | important | H1–H9 absent | Fixed | New A.4; W6 self-tests per H item; G.5 harness changes. | A.4, G.2 W6, G.5 |
| CM-11 | important | `stream_append_wire` "unchanged" but its subject is deleted | Fixed | Replaced by `stream_accept_wire`, owned by W2. | X19, D.1, D.3, D.4, G.2 W2 |
| CM-12 | minor | `Ballot.identity` never checked | Fixed | As CS-S4 (the check, not removal). | X24 |
| CM-13 | minor | `View.quota` duplicates a genesis parameter | Fixed | Dropped from `View`; part of U6(d). | B.6, U6 |
| CM-14 | minor | G.5 omits `close_at` and `ended` mapping | Fixed | Added to G.5. | G.5 |
| CM-15 | minor | `attachment` inside the kernel `Accept` | Fixed | Moved beside the kernel request; `σ` loses `certified`; store image. | X26, B.2, B.5 |
| CM-16 | minor | `Join` cases overlap | Fixed | Ordered cases, as CS-S10, with `role`. | X23, B.2 |
| CM-17 | minor | KK8 not forced under A-writers | Fixed | Kept, justified by LC2 in G9; deleted if U0(a). | G9, U0 |

### H.3 Executability (`critique-executability.md`)

| ID | Sev. | Finding | Verdict | Resolution | Where |
| --- | --- | --- | --- | --- | --- |
| CE-X-1 | blocking | The serial Rust spine cannot pass any per-branch gate | Fixed | Strangler: new modules beside old (`history::kernel`, `kwire`, `keeper/engine.rs`, `proposer/{seal,holder,observe,outcome}.rs`, `writer/session.rs`, `contract::next`), switch S, retirement R; each grep gate belongs to the step that can empty it. | G.1, G.2, G.3 |
| CE-X-2 | blocking | W1's Lean deletions break `main` and CI | Fixed | W8.0 moves the legacy model to `Logkeeper/Legacy/` with no verdict change; W1 writes only new files; R deletes `Legacy/`. | C.1, C.4, G.2 W8.0, R |
| CE-X-3 | blocking | Owner decisions unsettled before Phase 2; F and G contradict | Fixed | Launch checkpoints (Phase 0: U23, U24; Phase 2: U0, U1, U5, U10, U13, U14; switch: U2a, U7, U8), with options (a)–(c) for the switch-blocking ones; U-blocked deletions moved to R. | F, G.3 |
| CE-X-4 | blocking | `kernel/cutover` breaks the land-on-main rule | Fixed | OWNER DECISION U23, recommend (b) strangler on `main`. | U23, G.1 |
| CE-I-1 | important | Gates omit Cargo features | Fixed | `--locked --features testing` on every root-crate command; `gate.py` fails zero-test runs; `--test-threads=1` for simulations. | G.1, G.2 |
| CE-I-2 | important | W6's conformance gate cannot run; W6 writes W5's files | Fixed | Gate runs in the root crate over `testing::next`; C1–C7 cases are W5's, wired by W6. | G.2 W5, W6 |
| CE-I-3 | important | Boundary step tables give other owners | Fixed | G.2b maps every boundary step to a W; G.2 supersedes. | G.2b |
| CE-I-4 | important | Ownership overlaps | Fixed | G.2c resolves each row. | G.2c |
| CE-I-5 | important | Retirements without owner | Fixed | Step R (W8) with the full list, absence script and deploy test; `verified_ensemble` re-pointed to RTDB. | G.2 R, E10, E31 |
| CE-I-6 | important | Verus/link targets too large for the toolchain | Fixed | W8.0 spike; D.4 floor of scalar/per-arm gate links, extended by landed whole-function links; vstd-only kernel types; `H(genesis)` check in the shell. | D.3, D.4, X23, G.2 W8.0 |
| CE-I-7 | important | Log representation and retry check contradictory | Fixed | As CS-S3: `LogView`, byte comparison. | X20 |
| CE-I-8 | important | Gates that cannot run or be checked | Fixed | Power-cut is a human release qualification; every control is a runner entry; `check_journal_wire.py` runs at S; `globs`; explicit area list; named scripts (`run_decide_replay.py`, `attest_exec`), line-count rule; conditional clauses moved to G.4a. | D.5, G.2, G.4a, G.4b |
| CE-I-9 | important | Host, toolchain, evidence unspecified | Fixed | G.0 host sheet, `probe.sh`, `LK_TOOLS`, shared target dir, `gate.py` evidence bundle, no `[skip ci]`. Tool paths on M1/M4 are probed by W8.0, not assumed. | G.0 |
| CE-I-10 | important | G.4 waits on the largest proofs; no arithmetic library | Fixed | `Nat` ms and ppm; G.4a (switch, merge) versus G.4b (evidence complete). | C.1, G.4a, G.4b |
| CE-I-11 | important | Scope of "end to end" | Fixed | OWNER DECISION U24, recommend (c): W9 RTDB adapter. | U24, G.2 W9, G.5 |
| CE-I-12 | important | Phase 1 hidden dependencies; two authors per machine link | Fixed | W1 publishes types on day 1; I-Leaves becomes an interface hypothesis (removes W4→W3); TLC `custody`/`theft` move to W7/W4 modules; W6 owns the Lean machine definitions. | B.8 I2, D.4, G.2, G.3 |
| CE-M-1 | minor | `run.py` area registration | Fixed | Registration is in `.github/workflows/test.yml`. | D.3, G.1 |
| CE-M-2 | minor | "eight scalar links", seven named | Fixed | Seven in `contract_spec`; the eighth, `link_contract_outcome`, is `kernel_outcome`'s `link_outcome_classify`. | D.4 |
| CE-M-3 | minor | Branches for mixed workstreams | Fixed | Separate branches per step; all from `main`. | G.1 |
| CE-M-4 | minor | 10,000-seed replay has no budget | Fixed | Sharded, with budgets; G.4a uses 2,000 replay seeds, G.4b 10,000. | G.4a, G.4b |
| CE-M-5 | minor | `Holder` measure per machine | Fixed | Per operation. | B.2, LV1 |
| CE-M-6 | minor | FI area recount timing | Fixed | After R. | D.3 |
