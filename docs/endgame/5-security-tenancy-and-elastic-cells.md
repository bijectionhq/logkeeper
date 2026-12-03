> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

# Boundary 5, converged: security and tenant isolation, scale to zero, admission and autoscaling, many cells, scaling one database

2026-12-02. This file converges three independent drafts of the boundary:
- **[M]** `drafts/5-security-tenancy-and-elastic-cells-minimal.md`;
- **[O]** `drafts/5-security-tenancy-and-elastic-cells-operator.md`;
- **[P]** `drafts/5-security-tenancy-and-elastic-cells-proof.md`.

Every claim the drafts dispute was re-checked through git at `origin/main` after `fetch`. Nothing was built, run or modified, and this is the only file written.

| Repo | Pin read | Abbreviations |
| --- | --- | --- |
| Logkeeper | `ee14581deb`. Every file cited is unchanged since the drafts' pin `a87b945f4f`. The NOTE's last commit is still `3491db3b` | **NOTE** = `docs/design-issues-2026-12-02.md`; **SCP** = `docs/research/notes/serverless_sql_control_planes.md`; **LKR** = `verification/kernel/README.md`; **LKD** = `verification/kernel/DECISIONS.md`; **LKK** = `src/stream/keeper/kernel.rs`; **LKT** = `src/stream/transport.rs`; **LKTY** = `history/src/kernel/types.rs` |
| RTDB | `81cb577b20`. Every file cited is unchanged since `07df58396f` | **RTR** = `verification/kernel/README.md`; **RTF** = `verification/kernel/5-fencing.md`; **MS** = `rust/crates/multi/src/`; **OWN** = `verification/rtdb/OWNERS.tsv` |
| Bijection | `c032f79226`. Every file cited is unchanged since `95ce351912` | **BJR** = `verification/kernel/design-3/README.md`; **CTL** = `external/control/control/infra/runtime/cell/` (read only) |
| Local | — | **EGL** = `endgame-design/00-guarantees.md`; **B1** = `endgame-design/1-readiness-and-simulation.md`; **B3** = `endgame-design/3-storage-engine.md`. Boundaries 2 (log segments and keeper pool) and 4 (liveness, routing and reads) are cited by name, only where this boundary hands them an interface. Briefs: `~/code/{lk,rtdb,bijection}-kernel-wave/briefs/<lane>.md` |

Citation form: `DOC:line`.

---

## 0. Result in brief

### 0.1 The design in nine points

1. **One credential kind carries per-database authority: the holder leaf.** It is an X.509 leaf from the region's one issuer that certifies the **node's own key** and names one principal `(database, incarnation, mode)`. The node presents it in-band on its existing mTLS channels (`Attach`). A stolen leaf is useless without the node's private key, and no bearer token or symmetric key remains between RTDB processes. The same leaf authorizes `d`'s streams at keepers, `d`'s keys at the key service, `d`'s data at peer nodes, the server identity of `d`'s endpoint, and the issuer's brokered storage session for `d`'s prefixes. This deletes the HMAC cell secret and everything it mints (MS `capability.rs:17-107`; MS `control.rs:192-213`).
2. **Keepers check the database principal beside the process identity, not instead of it.** `Ctx` keeps `identity` (the process, as LK X24 built it) and gains `principal`. The conjunct is `b.tenure = Custody ∨ ctx.principal = some genesis.writer`. With a shared identity, LK's A-fresh and X24's activity rule would stop distinguishing the holder from any other process holding `d`'s leaf (LKR:81, 105). The genesis names the RTDB **holder** principal, not Bijection's D115 client principal, so a Bijection process cannot write raw records to its database's stream.
3. **A small RTDB Access kernel is forced (EG17, RT G19).** Two pure decisions, `authorize` and `issue`, with Lean laws and Verus copies. Today one HMAC key signs every scope (MS `capability.rs:17-92`), which turns every scope check into "signed by the cell". The blast-radius theorem BR1 makes "a compromised node reaches only what was routed to it" a proved statement.
4. **The gateway becomes a layer-4 router keyed by the TLS server name (SNI).** It splices the client's TLS end to end to a node that holds `d`'s leaf, which carries `d`'s DNS name. The router signs nothing, mints nothing and authenticates nobody. It leaves every trust path.
5. **Renewal does not make the control plane a serving dependency.** The issuer renews against a route map kept in memory from the table's change feed, so a route-store outage blocks no renewal. A new RTDB session law, **S-AUTH**, makes `Unauthorized` keep the tenure; the settled session `step` has no `Unauthorized` arm today (RTF:304-313). The issuer and its KMS key are named as data-plane dependencies of serving, like the object store (OD-SC2).
6. **Admission is a pure function and a type gate, with no kernel (EGL C11).** Only `admit` constructs an `Admitted` token, and every gated port call requires one. Refusals become `Busy` with code `rtdb/overloaded`; today they are `Unavailable` (MS `agent.rs:378,454,492`), which RT G13 reads as "maybe committed". Fair share has two levels: an opaque share key set by Bijection, then the database.
7. **Scale to zero reuses settled laws.** A park ends in `Release{to: None}`, so the wake is RT `plan`'s unguarded claim with `expect = p` (RTF:335, step 4). A wake appends nothing to the activation control stream. Park and wake is one rate-limited queue of one placer, and the warm pool is headroom on running nodes.
8. **Scale-in gets an exact victim.** A node holds ECS task scale-in protection while it holds any database, and the placer drains least-busy nodes first. That removes the reason Bijection's Terraform suspends node scale-in (CTL `hosting_rtdb_compute.tf:5-7`).
9. **Many cells need region-scoped storage, issuance, routing and activation.** A cross-cell move copies nothing only if the data bucket is per region; today it is per cell (CTL `hosting_rtdb_signed.tf:7-14,66`). Activation control streams are written by one issuer-held principal, not by every node.

### 0.2 Findings against the converged list and sibling boundaries

- **(a) EGL OD-EG4's migration text names the wrong principal.** "Keyed genesis takes D115's database principal" (EGL:640) would let any process that authenticates to RTDB as `d`'s client also append to `d`'s keeper stream and bypass `Resolve` (RT G2). D115 is the client principal (BJR:81, 622). The genesis names the holder principal of the same database (§2.3).
- **(b) The settled RTDB session has no `Unauthorized` arm** (RTF:304-313), and LK's proposer still maps `Unauthorized` to `Unavailable` (LK `src/stream/proposer/mod.rs:236-241`) against LK G3 (LKR:126). Without S-AUTH, an expired leaf makes RTDB release or report `unknown`, and leaf expiry then makes the issuer a stop switch for every database (§2.6).
- **(c) B3's OS-ST2 trust policy lets the node choose its own scope.** Its roles trust "the node role and the worker instance profile, with `sts:TagSession`" (B3:735). A node that can assume `rtdb-holder` with its own session tags can scope itself to any database, so EG17.4's per-database blast radius does not hold. This boundary keeps B3's policies and changes only who may assume the roles: the issuer (OS-SC3).
- **(d) Reader issuance must be route-gated.** If any node in a cell may obtain a read leaf for any database ([O] §2.5), a compromised node reads every tenant in its cell. Read leaves go only to nodes the route row lists in `servers` (OD-SC10, a request to Boundary 4).
- **(e) Two draft claims were wrong and are not used.** [P] §2.7 has a moved source return `Release{to: Some(n_B)}`, but RT `plan` step 2 returns `Release{None, false}` on displacement (RTF:333). The move uses the settled `plan` unchanged (§2.10). [P] cites BJ D113 (b) for cross-cell Flight, but D113 concerns Bijection's edge re-routing of request bodies (BJR:620), not RTDB gateways.
- **(f) A per-epoch credential (NOTE D10.2) cannot exist.** The leaf must exist before the epoch is claimed, because the claim is a keeper `Promise` that the leaf authorizes. It would also fence nothing that EG6.4–6.5 do not already fence. EGL narrowed it (EGL:607); this records why.

### 0.3 Convergence record

**Agreements adopted unchanged (all three drafts).**

| Topic | Adopted position | Ground |
| --- | --- | --- |
| Per-database, not per-epoch, credentials | Scope is `(database, incarnation)`; staleness stays with the epoch and create-only writes | EG6.4–6.5; EGL:607 |
| Channel binding | A credential certifies or names the presenter's key; the TLS handshake proves possession | EG17.2 |
| Keeper `step` stays signature-free | Signatures are checked in the transport shell; the kernel compares `IdentityId`s | LKR:52 X1 |
| Admission | Pure function, no kernel, before any effect, typed retryable refusal | EGL:85 C11 |
| Wake | Unguarded claim with `expect = p` after a park; install from root and tail | RTF:335 step 4; EGL EG14 |
| Warm pool | Headroom on running multi-tenant nodes, not unbound processes | SCP:115-116 inferences |
| Cross-cell move | Keeps `RtIncarnation`; needs segments that cross journals (OD-EG6 a) | BJR:49 XC7; EGL:642 |
| Data bucket per region | Otherwise a cross-cell move copies objects | CTL `hosting_rtdb_signed.tf:66` |
| D11 | Interfaces only; the locality key stays OD-EG9 | EGL:645, §9 |
| Operator verbs | Authenticated intents; `seal-unused-writer` is subsumed by the keeper guard | NOTE:57; EGL:590 |
| Directory TCP protocol | No production use, because OD-EG5 makes the managed table the store | EGL:641 |

**Disagreements decided.**

| # | Question | [M] | [O] | [P] | Decision and reason |
| --- | --- | --- | --- | --- | --- |
| S1 | Keeper `ctx.identity` | The database principal | The process; new `ctx.principal` | The claimed principal | **[O].** X24 binds activity to `b.identity = ctx.identity` and A-fresh to `(identity, proposal)` (LKR:81, 105). With one identity per database, every process holding `d`'s leaf refreshes the holder's activity and shares its ballot identity. [M]'s separate reader identity fixes only readers. A second writer-leaf holder (a fenced node whose leaf has not lapsed) would still keep a dead holder "active". `principal` is additive in Phase 2 types. |
| S2 | Credential format | Binding leaf over the node key | Holder leaf over the node key | KMS-signed delegation bound to the certificate thumbprint | **Leaf over the node key ([M], [O]).** One format that chains to the region root, so every verifier uses one path. A delegation is a second format and a second verifier. |
| S3 | Who signs leaves | Stateless issuer with a KMS-held CA key | Per-replica in-memory CAs from ACM PCA | KMS key for delegations, PCA for role leaves | **[M].** The key never leaves KMS, so a compromised issuer process signs only while compromised, and every signature is logged. Per-replica in-memory CA keys can be exfiltrated and stay valid until their CA certificates expire. PCA per role template cannot bind a SAN to a role: templates take the SAN from the request, and IAM conditions restrict only the template ([O] OS-T1 admits it). Role leaves therefore come from the issuer after bootstrap authentication ([M] OS-SC2). |
| S4 | Renewal when the route store is down | Fail open | Fail open | Renew against the feed-cached map | **[P].** It subsumes [M] and [O] and is strictly tighter: a node displaced before the outage is still refused. Moves need the same store, so the cached map is accurate where it matters. |
| S5 | Storage credentials | Roles Anywhere by the node | Roles Anywhere by the node | Issuer-brokered STS session | **[P].** B3 settled per-incarnation prefixes plus a list of fork-domain ancestors and live children's ledgers (B3:735 `<F>`, `<C>`). A static role policy over certificate tags cannot express a list. The broker adds no trust: the issuer that signs leaves is already the root of isolation. The same pattern serves GCS downscoping and Azure SAS. |
| S6 | Delete right | Write role deletes | No delete for holders; a collector role | Separate `Reclaim` grant | **B3's settled position.** Holders keep `s3:DeleteObject` on their own prefix, and `ObjectStore::delete` takes only a `&VerifiedGrant` signed by the writer principal (B3:433-437, 734). The collector is the writer tenure (RTR:57 X14), so a separate credential would sit in the same process. |
| S7 | Client path through the gateway | SNI layer-4 router | Pass-through login plus resumption tickets | Gateway authenticates and signs channel-bound assertions | **[M] (OD-SC5).** Under [P], a compromised gateway asserts any principal for any database. Under [O], it replays sessions it carried. Under [M], it reaches nothing, because it never sees plaintext. No guarantee forces transparent re-homing: in-flight requests end `unknown` and resolve by keyed retry (RT G10; BJR:103 B39.2). |
| S8 | A new Access kernel | No (three laws in settled kernels) | Yes, `bind_request` | Yes, `authorize` plus `issue` | **Yes, [P]'s two decisions, with [M]'s three laws added.** RT G19 promises capability scoping (RTR:139), and RT A-auth is an assumption the shells falsify today (RTR:104). The decision is what failed. Encodings stay tests only (EGL §4.6). |
| S9 | `Genesis.reader` | One field | List with one derived entry | List with one derived entry | **One field.** Every reader node holds the same principal, and a list would invite node identities, which are placement (EG1.3). A D11 executor is a reader principal too. |
| S10 | Activation control stream writer | Issuer-held principal only | Unchanged | Unchanged | **[M] (OD-SC4).** If every node may append, a compromised node rebinds any name in its region shard. Wakes append nothing, so this stays off the wake path. |
| S11 | Park-and-wake service | One placer, separate queues | A role of the reconciler | Separate waker, reconciler and mover services | **[M]/[O] (OD-SC6).** Separate queues give the isolation Neon needed (SCP:116). Separate deployables add a hop and a failure domain on every cold connection. |
| S12 | Scale-in | `SIGTERM` drain, no protection | Task protection plus self-elected drain | Task protection plus placer drain | **Task protection plus placer-chosen drain ([P]), with [M]'s `SIGTERM` drain as best effort.** Self-election ([O]) adds a drain token and per-node policy that the placer already has. Without protection, ECS picks a holding node and safety falls back on failover. |
| S13 | Fair-share unit | Database principal | Opaque share key, then database | Installation, then database | **[O] (OD-SC7).** Per-database alone gives a tenant with many databases more of the node. An installation id would make RTDB learn Bijection's model. An opaque key keeps two-level fairness without that. |
| S14 | Autoscaling signal | Placer publishes headroom | Nodes emit samples (EMF) | Map to Bijection's elastic pool | **[O].** The elastic pool scales Bijection deployment work (Bijection `external/control/control/internal/hosting/elasticpool/scale.go:22-31`), not RTDB nodes. RTDB nodes scale by ECS target tracking (CTL `hosting_rtdb_compute.tf:11-14`). |
| S15 | Directory TCP protocol | Delete | Loopback, development | Loopback, development | **Loopback, development ([O], [P]).** It amends EGL §6's "Replace with mTLS" (EGL:588). |
| S16 | Router scope | Regional | Per cell, cross-cell proxy | Per cell, Flight `Location` redirect | **Regional router fleet.** With SNI routing a router splices to any cell's node, so no gateway-to-gateway hop or redirect is needed. Routers are stateless, so they couple no cell state. |
| S17 | D11 additions | No positions in credentials | Four grep gates | Prefix lists, key-range subjects, role sets | **[M] + [O]'s gates.** [P]'s `Option<KeyRange>` admission subject is rejected: a field with no current meaning is not separable (EGL C9). |
| S18 | Cross-region recovery (item 14) | Out of scope | S3 other region with Object Lock | Replicate data, archive **and vault** | **[P] (OD-SC11).** A ciphertext replica recovers nothing without the key vault, and ERASE must then reach the replica vault. |

---

## 1. Guarantees, assumptions, interfaces

### 1.1 Guarantees delivered

| EG | What this boundary delivers | Form |
| --- | --- | --- |
| **EG17** | All of it: mTLS on every internal path, holder leaves, the Access kernel, per-database storage sessions, deletion of the cell secret | S |
| **EG16** | The credential side and the keeper conjunct refinement (`ctx.principal`). The `Genesis` field edit is shared with Boundary 2 | S |
| **EG19** | All of it: dimensions, `admit`, the `Admitted` gate, the refusal class, two-level fair share. Engine-level `admit_bytes` is B3's (B3:230-242) | S, L |
| **EG14** clauses 2 and 5 | The wake order with issuance, the wake queue, the warm pool as headroom | St, L |
| **EG15** | Cross-cell mechanics, region-scoped resources, A-MOVE | S |
| **EG2** (security part) | S-AUTH; renewal without the route store | S, L |
| **EG4** (cells part) | SNI routing; `cell`, `servers`, `share` in the route row | St |
| **EG22** (credential row) | TL-LEAF and AC5: clocks only narrow access | S |
| **EG18** | Two inventory rows (§2.8) | S |
| **EG20** (R6) | The signed clock across cells and loglets | — |
| D11 (R9) | Interfaces kept separable (§2.12) | — |

Boundary clauses (each sits under the EG it cites; no new EG id):
- **SC-1 (EG17.1)** Every connection between processes is TLS 1.3 with mutual authentication under the region root, or is bound to loopback and labelled development-only.
- **SC-2 (EG17.2, EG16)** A peer's class is a function of the issuer's chain and the URI shape of its leaf. No request field and no per-identity list decides it.
- **SC-3 (EG17.4)** A process acts for `(d, inc)` toward keepers, the key service, peers and the object store only while it holds a holder leaf for `(d, inc, mode)` that certifies its channel key, or a storage session issued against that leaf.
- **SC-4 (EG19.1)** A request over a configured limit is refused `rtdb/overloaded{dimension}`, category `Busy`, before any port call.
- **SC-5 (EG19.2)** Node I/O lanes and keeper rounds serve share keys by deficit round-robin, then databases within a share.
- **SC-6 (EG14.4)** A parked database has no holder, no leaf, no storage session and no timer.
- **SC-7** A node is terminated by scale-in only when it holds nothing.
- **SC-8 (EG15)** A cross-cell move keeps `RtIncarnation`, the principal, positions, tokens and cursors.

Items answered: 7–11 (11 is routed to LK U18), 14 and 22 (as OD-SC11), 17 (the allowlist half), 21, 23 and 24 (routed to EG3), 29, 30, 31, 33 (`status`), 34 (connections stop scaling with awake databases), 36, 37, 53. Path items 13–24 (NOTE:303-338). The Security, Idle cost and Cells rules (NOTE:415-417). D9, D10 and D11.

### 1.2 Assumptions

Settled ones are used unchanged: LK A-crash, A-identity, A-writers as narrowed by EGL EA4, A-crypto, A-clock(ε) (LKR:99-111); RT A-node, A-obj, A-keys, A-crypto, A-auth (RTR:99-106); BJ A-principal (BJR:81); EGL EA2 A-hint, EA4, EA6. New:

| Id | Statement | Used by |
| --- | --- | --- |
| **SA1 A-issuer** | The regional issuer signs a holder leaf only as `issue` decides, and a role leaf only for a caller whose bootstrap authentication maps to that role. It is the **root of isolation, not of safety**: a lying issuer can break isolation, but not LK G1–G9 or RT G1–G18, because wrong leaves still meet the epoch fence (RTF:40 S0). | EG17, BR1 |
| **SA2 A-kms** | The issuer's CA key is usable only through KMS `Sign` by the issuer role. KMS and STS are as available as the object store. | EG2.3 as amended (OD-SC2) |
| **SA3 A-route-writers** | Only placer and operator roles may write route rows, and operators only the `intent` attribute (IAM, OS-SC5). Row content is still arbitrary (EA2). | BR2 |
| **SA4 A-cloud-scope** | The object store enforces a session policy's prefixes and the bucket's conditional-write statements (B3 OS-ST1). | EG17.4, EG6.5 |
| **SA5 A-sched** | ECS never stops a task that holds scale-in protection, except on host loss, which is a crash under A-node. | SC-7 |

Not assumed: no clock comparison decides an access verdict beyond narrowing (AC5); route content is never trusted (EA2).

**Leakage to the cell operator: the masking bit.** Logkeeper stores a masking class bit with every record (CONTRACT §5a), so that a reader can serve an exact cut from its mirrored head while the journal runs ahead of it. Whoever runs the keepers can therefore infer, per database, the rate of erasures, custody revocations and transfers, and key-destruction events. The bit does not reveal which rows, tables or custody groups those records concern: record bodies stay sealed under the database's unit generation, and plain row writes, flush announcements and floor raises (`HistoryWindow`) carry the same class.

**Visible by design: the masking bit and record sizes.** Keepers, their WALs and the roots see each record's masking bit (above) and its length, position and time. Both are accepted by design. Logkeeper does not pad records; padding to size classes is optional and may come later, in the writer, with no Logkeeper format change. Record digests leak nothing more because the writer seals every payload under a fresh random nonce before append (CONTRACT §2, client obligation): a plain SHA-256 leaf of a sealed payload is no oracle for a guessed record. Logkeeper's at-rest epoch sealing of record bytes (SPEC r4 §2.9) stays as defence in depth.

### 1.3 Interfaces with the settled kernels

| Settled item | How this boundary uses it | Change |
| --- | --- | --- |
| LK X24 `Ctx`, `authorized(ctx, b)` (LKR:81; LKK:31-38, 335-336) | `Ctx` gains `principal: Option<IdentityId>`; `authorized` gains the genesis | **Refines OD-EG4 (OD-SC1).** Additive |
| LK X1 (LKR:52) | Leaf chains and SPKI equality are checked in the transport shell | none |
| LK G9, G3 `Unauthorized` definite (LKR:126, 132) | Narrows to per-stream principals; S-AUTH consumes it | none |
| LK transport `authenticate` with exact-match `writers`/`repairers`/`clients` (LKT:87, 116, 150-173) | Replaced by class from the chain and URI shape, plus `Attach` | shell (w2-kwire) |
| LK `identity_id` = SHA-256 of the URI SAN (LKT:176-183) | Reused unchanged for principals | none |
| LK G12 `stamp` (LKR:135) | Unchanged (§2.13) | none |
| RT A-auth (RTR:104) | Becomes lemma BR1 over the Access area | new area |
| RT G13 (RTR:133), session `step` (RTF:304-313) | Admission refusals are `Busy`; `Unauthorized` gets an arm (S-AUTH) | **law added** |
| RT G19, G20 (RTR:139-140); "capability issuance" in the hosted layer (RTR:160) | The Access area and the issuer are that layer | new area |
| RT `plan`, D1–D6, L3 (RTF:328-340, 451-462) | Wake, park, drain and move use it unchanged | none |
| RT activation `change_step` (RTF:42) | Writer principal of the control streams is the issuer's (OD-SC4) | shell moves |
| RT X37, G15, G19 rev. 2 (RTR:80, 135, 139) | Sharing forks stay in one tenant, so a leaf's read scope may include its fork-domain ancestors | none |
| RT X14 collector = writer tenure (RTR:57) | The holder leaf signs grants (B3 §2.12) | none |
| RT clock confinement (RTR:182) | The Access crate is sans-IO; `now` is an input | none |
| BJ D115 A-principal (BJR:81, 622) | The client principal of `d`, authenticated at the node by RT's existing authenticators (`rust/crates/auth/src/{oidc,workload_grant,managed_workload_oidc}.rs`) | none |
| BJ B38, K10, D108 (BJR:62-69, 102) | Moves go through a log-epoch claim; same `RtIncarnation` (§2.10) | none |
| BJ B39.2, XC6 (BJR:48, 103) | `rtdb/overloaded` maps to `Overloaded`: retryable, no charge | none |
| BJ B36, XC1 (BJR:43, 100) | Tokens carry no epoch and no cell; untouched (R7) | none |
| B3 OS-ST1, OS-ST2, signed grants (B3:433-437, 734-735) | Policies kept; trust policies amended (OS-SC3); grants signed by the holder leaf's key | **amends OS-ST2** |
| B1 FC-PRINCIPAL, FC-KEY, FC-LOAD, O-Security, O-Admit (B1:340-347, 387) | Refined in §5 | request to eg-w2-sim |
| Boundary 2 `Genesis`, `Extend`, keeper fair queues | `writer`, `reader` (one field); VS8; DRR key = share | request |
| Boundary 4 route row, node rows, reconciler | `servers`, `share`, `state`, `intent`; the placer is the reconciler's function | request |

---

## 2. The design

### 2.1 Who decides, who enforces

| Decision | Decided by (hint, EA2) | Enforced by | Law |
| --- | --- | --- | --- |
| Who may append to `d`'s stream | `plan` over the route hint | keepers: epoch (LK G2) and `genesis.writer` | LK G2; KK-A1 |
| Who may read `d`'s log | route `servers` → issuer | keepers: `{writer, reader}` principals or Repairer | KK-A3 |
| Who may read or create `d`'s objects | route → issuer | object store: session prefixes and bucket conditions | IS1, IS2, SA4 |
| Who may unwrap `d`'s keys | route → issuer | key service: `authorize` | AC3, IS1 |
| Which verbs a peer may call | role matrix (configuration) | node shells: `authorize` | AC1 |
| Which incarnation a name denotes | — | activation control stream, written only by the issuer's activation principal | RT A1–A3; OD-SC4 |
| Whether a request fits | `Limits` (configuration) | `admit` before any port call | `Admitted` gate |
| When to wake, park, move, drain or scale | placer, node idle policy, ECS | nothing (S0) | simulation only |

### 2.2 Identity: one regional issuer, role leaves and holder leaves (EG17, EG16)

**Trust domain.** Each region has one offline root (OS-SC1). The issuer service `rtdb-issuer` holds one subordinate CA whose private key is a KMS asymmetric key. It is stateless apart from an in-memory route map and runs in every zone.

**Role leaves.** A process obtains one at start. It sends the issuer a presigned `sts:GetCallerIdentity` request. The issuer executes it, maps the returned role ARN to a role (OS-SC2), and signs a leaf over the process's own key with the URI SAN that role allows. The issuer, not the caller, chooses the SAN.

| Leaf | URI SAN (exactly one principal URI) | Gives |
| --- | --- | --- |
| Node, worker, router, placer, key service, issuer | `urn:rtdb:<role>:<uuid>` | channel identity only; no stream, object or key rights |
| Keeper, repairer, enroller | `urn:logkeeper:<role>:<id>` | keeper to keeper; class `Repairer` for repairers (LKR:132) |
| Operator | `urn:rtdb:operator:<person>` | `UpdateItem` on route `intent` only (via IAM, OS-SC5) |
| **Holder, write** | `urn:rtdb:holder:<d>:<inc>:write` | `d`'s streams as Writer; keys; peers; endpoint `<d>.<region-domain>`; storage session `write` |
| **Holder, read** | `urn:rtdb:holder:<d>:<inc>:read` | `d`'s streams as reader; keys; endpoint `<d>.r.<region-domain>`; storage session `read` |
| **Worker job** | `urn:rtdb:work:<d>:<inc>:<producer>` | storage session `work` and key unwrap for that job (B3:735) |
| **Activation** | `urn:rtdb:activation:<region>:<shard>` | Writer of the region shard's activation control stream; held only by the issuer (OD-SC4) |

`<d>` is the database id of D115's principal; `<inc>` is the `RtIncarnation`. A restore, a declared-loss successor and a fork create a new incarnation and new streams (RT G16), so a predecessor's leaves cannot touch a successor. A cross-cell move keeps `inc`, so the principal does not depend on the cell.

**Scope extension.** Every holder and job leaf carries one non-critical extension `rtdb-scope` under an OID in the `2.25` UUID arc (no registration needed). It holds:
- the share key (§2.9);
- the fork-domain ancestors `[(d', inc')]` that the incarnation may read (RT X37; B3 `<F>`);
- the live fork children whose ledgers it may read (B3 `<C>`).

The issuer reads lineage from the activation control streams, which it writes (OD-SC4).

**Channel binding.** A holder leaf is valid on a channel iff it chains to the region root through the issuer CA, its `SubjectPublicKeyInfo` equals the TLS peer leaf's, and `notBefore ≤ now < notAfter` on the verifier's clock. The last clause only narrows (TL-LEAF).

**`Attach`.** A node opens one mTLS channel per keeper, peer or key service with its role leaf. For each database it then sends `Attach{leaf_chain}` once per channel. The receiving shell verifies it and records `(channel, d, inc) → (principal, mode)`. Later requests name the stream or target, and the shell supplies the principal. Connection count therefore does not grow with the number of awake databases (item 34). A leaf is re-attached after renewal.

**What is not in a leaf.** No epoch, no position and no node placement (§0.2 f; §2.12).

### 2.3 Keeper per-stream authority (EG16; Logkeeper kernel)

**Values.** One `Genesis` edit, shared with Boundary 2 (`history/src/kernel/types.rs`, w2-types-keeper):

```rust
pub struct Genesis {
    /* journal, creator, nonce, roster_at, params, members (LKTY:48-55) */
    pub writer: IdentityId,   // identity_id("urn:rtdb:holder:<d>:<inc>:write")
    pub reader: IdentityId,   // identity_id("urn:rtdb:holder:<d>:<inc>:read")
    pub prev: Option<Prev>,   // Boundary 2, EG10.4
}
```

- `writer` cannot fold into `creator` (LKTY:50). The custodian creates successor segments for idle streams (EGL:278), so `creator` is sometimes a repairer.
- `writer` is the **holder** principal, not the D115 client principal (§0.2 a).
- Other streams: the journal stream names the enroller principal, and activation control streams name the activation principal.

**Kernel** (`src/stream/keeper/kernel.rs`, replacing LKK:335-336):

```rust
pub struct Ctx { pub identity: IdentityId, pub principal: Option<IdentityId>, pub class: IdentityClass,
                 pub keeper: KeeperId, pub key: [u8; 32], pub idle_ms: u64, pub below_reserve: bool }

pub fn authorized(ctx: Ctx, b: Ballot, g: &Genesis) -> bool {
    same_identity(&b.identity, &ctx.identity)                       // X24, unchanged: the process
        && role_allows(ctx.class, b.tenure)                         // G9, unchanged
        && (b.tenure == Tenure::Custody || ctx.principal == Some(g.writer))
}
pub fn may_read(ctx: Ctx, g: &Genesis) -> bool {                    // read, Fetch payloads, Observe
    ctx.class == IdentityClass::Repairer
        || ctx.principal == Some(g.writer) || ctx.principal == Some(g.reader)
}
```

- `authorized` gates `Promise`, `Accept`, `Fetch`, `Trim` and `Join{Create}` under a Writer ballot. `Join{Create}` checks against the carried genesis.
- **Class per stream.** The channel's role leaf gives `Repairer` for repairers and `Client` otherwise. An attached write leaf gives `Writer` for that stream only. A read leaf gives `Client` with a principal. So Writer access exists only through an attachment, and the keeper's `writers` list is empty in steady state.
- Every refusal is the definite `Unauthorized` with `σ` unchanged and no activity. A foreign principal therefore cannot keep a stream "active" or reset the quiet guard.
- X24's activity rule is unchanged: `Observe{b}` counts only if `b.identity = ctx.identity`, which is the process. A reader, or a fenced node whose leaf has not lapsed, cannot refresh a dead holder's activity.

**`Extend` admission (request to Boundary 2).** `Extend{next}` travels with `next_genesis`. The shell checks `H(next_genesis)[..16] = next`, as CE-I-6 does for `Join` (LKR:80). The kernel admits it only if `next_genesis.writer = g.writer`, `next_genesis.reader = g.reader`, and `next_genesis.prev.stream = self`. Custody may `Seal` and `Extend` (EGL:286), so without this a compromised repairer could divert `d`'s chain to a principal it controls. This is defence in depth under A-writers, as KK8 is (LKR:132), and it makes EG16.5 hold across segments as law VS8.

**Keeper trust (shell, w2-kwire).** A keeper trusts the region root bundle and classes peers by URI shape (SC-2). The SSM runtime parameter (OS2) keeps an optional **deny list** of process identities for incident response. No allowlist edit replaces a keeper (NOTE item 17).

**What a compromise reaches.** A compromised node acts only through leaves it holds, and `issue` limits those to routed databases (BR1). A compromised repairer may `Seal` and `Extend` any stream (liveness) and reads only RT-sealed ciphertext (RTR:343 LA-20).

### 2.4 The RTDB Access area (EG17, RT G19)

**Home.** A new sans-IO crate `rust/crates/access` (`rtdb-access`), owned by the new lane eg-w8-access. RTR:182's `forbid(unsafe_code)`, dependency test and `disallowed-methods` apply. It is new so that it needs no carve from `auth/**`, which r-w2-replication owns (OWN:48).

**Values.**

```rust
pub enum Role { Node, Worker, Router, Placer, Issuer, KeyService, Operator }
pub enum Mode { Write, Read, Work { producer: u64 } }
pub struct Scope { pub d: DbId, pub inc: Incarnation, pub mode: Mode,
                   pub ancestors: Vec<(DbId, Incarnation)>, pub children: Vec<(DbId, Incarnation)>, pub share: ShareKey }
pub struct Leaf { pub scope: Scope, pub spki: [u8; 32], pub not_after: Micros }   // built only by the identity shell (G-SC3)
pub struct Channel { pub peer_role: Option<Role>, pub peer_spki: [u8; 32], pub client: Option<ClientPrincipal> }
pub struct Request { pub verb: Verb, pub target: Option<(DbId, Incarnation)>, pub reads_of: Vec<(DbId, Incarnation)> }
pub struct Matrix { pub direct: Table<(Role, VerbClass)> }                         // configuration
pub enum Decision { Admit { scope: Option<Scope> }, Refuse(AccessRefusal) }
```

**Primitive 1, `authorize(m, ch, attached: Option<&Leaf>, r, now) -> Decision`**, in order:
1. If `r` has no target: admit iff `(ch.peer_role, class(r.verb)) ∈ m.direct`. This covers control verbs such as the placer's `Prefer` and `Park` to a node.
2. If `r` has a target `(d, inc)`, either:
   - `ch.client = Some(p)` with `p.database = d` and `class(r.verb)` a client verb (RT G19's admission check; the client was authenticated by `rust/crates/auth`); or
   - `attached = Some(l)` with all of: `l.spki = ch.peer_spki`; `(l.scope.d, l.scope.inc) = (d, inc)`; `mode_allows(l.scope.mode, r.verb)`; and every `x ∈ r.reads_of` is `(d, inc)`, an ancestor, or a child ledger in `l.scope`.
   Otherwise `Refuse(NotScoped)`.
3. `now < l.not_after`, or `Refuse(Expired)`. This is the only clause that reads `now`.

**Primitive 2, `issue(v: &RouteView, q: &IssueRequest, lineage: &Lineage, now, lifetime) -> IssueDecision`**, in order:
1. If `v.version < q.at_least`, return `Reread`. The shell does one consistent `GetItem` for that database (EGL EG4.2's single-database read) and calls again.
2. `Write` needs `v.preferred = Some(q.node)`. `Read` needs `q.node ∈ v.servers ∪ {v.preferred}`. `Work` needs a job grant signed under a write leaf of the node that `v.preferred` names, naming `q.node`'s key and the producer. Otherwise `Refuse(NotRouted)`.
3. If the lineage's ancestors or children exceed the configured bound, `Refuse(ScopeTooWide)`. The bound keeps the storage session policy within STS's packed-policy limit; forks are admitted against the same bound (§2.9).
4. Otherwise `Issue(spec)` with `spec.scope` from `q` and `lineage`, `spec.spki = q.spki`, and `spec.not_after = now + lifetime`.

**Why `issue` reads a cached map.** The issuer keeps the route map in memory from the table's change feed, as routers do (EGL EG4.2). A route-store outage therefore stops new placements only. Renewals continue against the cached view, which still refuses a node displaced before the outage. The placer passes the version it wrote as `at_least`, so a fresh wake never waits on feed lag.

**The issuer's shell.** For `Issue(spec)` it does three things:
- it signs the leaf through KMS;
- for storage it calls `sts:AssumeRole` on the role for `spec.mode` with a session policy over B3's `<p>`, `<F>` and `<C>` ARNs (B3:735), session tags `db`, `incarnation` and `producer`, and a duration that ends no later than the leaf;
- it returns both.

The object-store session is the one bearer credential kind left. It is scoped to one incarnation's prefixes and expires with the leaf. The key service needs no token: it runs `authorize` over the attached leaf.

**Deleted** (Multi lane, under OD-EG8):
- `CellSecret`, `mint`, `node_grant`, `flight_peer*`, `sign_route`/`verify_route`, `flight_session_cipher` (MS `capability.rs:17-107`);
- `ControlKey`, `CONTROL_SCOPE`, `control_grant` (MS `control.rs:192-226`);
- every `--cell-secret` flag (MS `main.rs:24-47` and their parsing);
- the injected `RTDB_CELL_SECRET` (OS-SC8).

The `CapabilityVerifier` impl over the cell secret (MS `capability.rs:96-107`) is deleted. The `pgwire` trait (r-w2-replication) is replaced by the authenticated client principal.

### 2.5 The router (EG4, EG17.1, item 30, NOTE path item 21)

- **Names.** Database `d` is reached at `<d>.<region-domain>` for writes and `<d>.r.<region-domain>` for reads.
- **Splice.** The router reads only the SNI. For pgwire it first answers the `SSLRequest` with `S`, then reads the ClientHello; it never decrypts. It looks `d` up in its in-memory route map, fed by the change feed, and splices TCP to `preferred` (writes) or to a node in `servers` or `preferred` (reads).
- **Miss.** On a miss or a `parked` row, it enqueues `wake(d)` at the placer, waits with bounded backoff, then refuses retryably (`Overloaded`, BJR:48 XC6).
- **Server identity.** The node terminates TLS with `d`'s holder leaf, which carries the DNS SAN. A client therefore reaches a node that holds `d`'s leaf, or nobody. Client authentication runs at the node with RT's existing authenticators and the G19 principal check. Bijection processes trust the region root and use these names (OS-SC10, step SC15).
- **One regional fleet.** Routers hold no state and no key, so one region-scoped fleet serves every cell. Cross-cell pgwire and Flight routing is the same lookup (NOTE path item 21). The separate Flight gateway merges in (MS `flight_gateway.rs`).
- **Deleted.** The gateway's pgwire authentication and per-connection 30 s capability (MS `gateway.rs:469-490`; NOTE item 9); plain `TcpStream::connect` to nodes (MS `gateway.rs:575`); route receipts; the Flight session cipher.
- **Router loss** drops spliced connections. In-flight requests end `unknown` and resolve by keyed retry (RT G10; EGL §7). A planned move or drain also closes client connections; clients reconnect through the router. That is the price of taking the gateway out of every trust path (OD-SC5).
- **Connection caps** per database (by SNI) and per router are enforced here (EG19).

### 2.6 Renewal, expiry and EG2 (S-AUTH)

- **Renewal.** A node renews each leaf at a configured fraction of its lifetime. The issuer runs `issue` against its cached map. A refusal is `NotRouted`, and the node stops using the leaf; the placer has already moved `d`.
- **S-AUTH (RT session law, r-w6-tenure).** Two new arms in `session::step` (RTF:304-313):
  - `AppendFailed{Unauthorized}` in `writer`: emit `Refuse{CredentialRefused}` for the in-flight range (definite: nothing committed, LK G3) and `Reattach`. The phase, `seen` and the tenure are unchanged. No `Release`, no `Demote`.
  - `ClaimRefused{Unauthorized}` in `claiming`: phase `follower`, emit `Reattach`, as `Active` does.
  `Reattach` is answered by the identity shell: renew, attach, then retry. A credential error never leaves a tenure (EGL EG2.2).
- **LK side (request to w6-session).** The proposer reports `Unauthorized` only when no keeper of the round may have accepted, and otherwise `Unavailable` (LKR:126 G3). Today it always maps `Unauthorized` to `Unavailable` (`src/stream/proposer/mod.rs:236-241`).
- **The one way issuance bounds serving.** If the issuer or KMS stays down longer than a leaf's remaining lifetime, keepers refuse that node's attach. Writes for its databases then refuse definitely until renewal succeeds, with no release and no unsafe takeover. OD-SC2 records this and amends EG2.3 to name the issuer and KMS beside the object store.
- **Exposure.** A displaced node keeps `d`'s rights for at most one leaf lifetime plus ε after its last successful renewal (TL-LEAF). It is already fenced by the epoch, so this is exposure only.

### 2.7 Object store, key service and peers (EG17.4–5, EG6.5)

- **Object store.** B3's bucket statements and role policies stand (B3:734-735). This boundary changes three things:
  - the roles trust only the issuer role (OS-SC3);
  - the bucket is per region (OS-SC3; §2.10);
  - the node task role loses its `multi/*` grant (CTL `hosting_rtdb_signed.tf:60-67`).
- **Key service.** Unwrap and rotation calls run `authorize` with a write or read leaf attached on the channel. Ancestor generations are admitted through `scope.ancestors`. The checkpoint key vaults leave the nodes' filesystems (CTL `hosting_rtdb_signed.tf:3-4,25-30`) and move into the key service task (OS-SC4). RT's key supply stays the platform's (RTR:132 G12).
- **Peers.** Every node-to-node request for `d` (cache fill, change feed, forwarding, Flight peer reads) requires an attached leaf for `d` on that channel. This replaces `node_grant` and the Flight peer proofs (MS `capability.rs:38, 57-75`).
- **Signed grants (B3 §2.12).** The collector signs each grant with the node key under its write leaf. `VerifiedGrant` checks the chain, the principal `(d, inc, write)` and that the grant's epoch is installed. It does not check `notAfter`, because it proves authorship under an installed epoch, not current authority.

### 2.8 Erasure (R4)

Nothing here changes ERASE's meaning (RT G11; EGL EG18). The inventory (EG18.3; r-w7-erase) gains two rows:
- leaf, session and attachment caches, which hold no data and are dropped on park (X35, RTR:78);
- the cross-region replica and its vault replica, if OD-SC11 (b) is taken. They hold RT-sealed frames, so key destruction in both vaults reaches them.

### 2.9 Admission and fair share (EG19; no kernel)

```rust
// rust/crates/multi/src/admission.rs (Multi lane). Pure, total.
pub enum Dimension { AwakeState, WakesInFlight, Forks, ForkScope, Connections, IssueRate, ShareStreams, ShareBytes }
pub struct Admitted { /* private fields; only admit constructs one */ }
pub fn admit(l: &Limits, u: &Usage, ask: &Ask) -> Result<Admitted, Overloaded>;   // Overloaded { dimension, scope }
```

| Dimension | Gate (before any effect) | Measured by | Refusal scope |
| --- | --- | --- | --- |
| Awake state per node | node, on `Prefer`, wake, fork | live index, unflushed, cache reservation and root, **measured** (replaces declared size and `max_active: None`, MS `agent.rs:41,57`) | node; the placer tries another |
| Wakes in flight | node; the placer's wake queue per cell | installs in progress | node, cell |
| Forks, fork depth and live children | activator (issuer), before the control append | lineage | database, share |
| Databases and keeper bytes per share | activator, at create and fork; RT before `StartExtend` | `Σ Params.quota_bytes` (LKD:23 U10) per share | share |
| Connections | router (by SNI) and node accept loop | open sessions | database, node |
| Control server connections (item 36) | accept loop | open connections | process |
| Leaf issues | issuer | rate per node | node |
| Unflushed bytes | B3's `admit_bytes` (B3:230-242) | `U` | holder |
| Object-store requests | `io_lane` | queue | queued, never refused (EG19.2) |

- **No effect before refusal is structural.** Activation, fork, create and wake port calls in `multi`, `node` and `db/src/multi` take `&Admitted`, and only `admit` constructs one (gate G-SC4). This is the B40 pattern (BJR:104).
- **Refusal class.** `Busy`, code `rtdb/overloaded{dimension}`, never `Unavailable` (fixes MS `agent.rs:378,454,492`). Bijection maps it to `Overloaded` (XC6, B39.2).
- **Share key.** An opaque value set by Bijection at database creation (one per installation or per tenant, Bijection's choice), stored in the route row and copied into the leaf's scope. RTDB does not interpret it. A wrong share key changes only fairness.
- **Fair share.** Deficit round-robin over share keys, then databases:
  - node `io_lane` (`storage/src/io_lane.rs:8-18`, r-w3-storage), whose per-deployment waiter cap stays;
  - query admission in the node, in the same order;
  - keeper rounds, keyed by the attached leaf's share, then principal (request to Boundary 2).
- **Hot databases.** A holding whose smoothed `LoadVector` share (MS `load.rs:11-19`) exceeds a configured fraction of its node gets its neighbours moved off first, so it keeps its cache. A read-hot database gets more `servers` (EG8.5). A database alone on a node and still over a limit gets `Overloaded{database-ceiling}` on its own writes only; each such event is counted per database. That count is the evidence for D11 step 1. This is policy, tested only.

### 2.10 Scale to zero, the placer, scale-in, many cells

**The placer.** One pure decision function with a shell, in the Multi admin process (`rust/crates/multi/src/placer.rs`, Multi lane). It is the same function as Boundary 4's reconciler. It has separately rate-limited queues: `wake`, `failover`, `park`, `moves` and `drain`. Instances run per cell, plus one in region scope. Every output is a conditional write on the route row's `version` (OD-EG5), so duplicates are harmless (EA2). It replaces `retry_activation` (MS `control.rs:29-43`).

**Wake**, in order; each step's failure is retryable and has no effect:
1. A router misses or finds `parked`, and enqueues `wake(d)`.
2. The placer picks a node by measured headroom and sends `Prefer{d, version}`. The node runs `admit(Wake)` and replies; a refusal makes the placer try the next node.
3. The placer CASes `{preferred := n, state := placed}` and gets version `v`.
4. `n` obtains a write leaf and storage session with `at_least = v` (§2.4), or reuses cached ones.
5. `n` attaches at the current segment's keepers and runs `plan`. `released = Some((p, None))`, so the result is `Claim{guard: None, expect: Some(p)}` (RTF:335, step 4), with cover `p` (S10). It does not wait `q_W`.
6. `LedgerInstall` (RTR:69 X26), install from the newest `Announce` (top page only, B3:467-473), empty catch-up. `t_through` comes from `σ` (EG9.4).
7. Serve at `readiness = Writable`.
Steps 4–6 are constant in number and read no data file. **Wake time therefore does not depend on data size.**

**Park.** On `park_after` idleness (MS `agent.rs:36`), drain or move: flush cut, `Announce`, trim through it, `Release{to: None, retire: false}` (EGL EG14.1). Then CAS `{state := parked}` (`preferred` stays as an affinity hint), drop leaves, sessions and caches, and clear task protection if the node now holds nothing. No component then acts periodically for `d` (RTF:455 D5; law PW3). A wake appends nothing to the activation control stream (A-MOVE).

**Warm pool = headroom.** All wake-independent work happens at node start: role leaf, keeper channels, object-store clients, registration. This is Neon's lesson (SCP:115-116). Pool size is the autoscaler's headroom (§2.11). Park and wake is the placer's `wake` queue, not a separate deployable (OD-SC6).

**Scale-in and deploys.**
- A node holds ECS task scale-in protection while its holdings are non-empty, renewing it before it expires.
- When the cell's utilization sits below the scale-in threshold, the placer's `drain` queue picks the least-busy node and writes `preferred = other` for its holdings at the moves rate. Each holder runs `plan` step 2, `Release{None, false}`, and the successor claims unguarded (RTF:462 L3). With zero holdings the node clears protection, and ECS's scale-in may stop it.
- On `SIGTERM` (host events, spot), a node drains the same way until its stop timeout. What remains fails over through the guard. Safety never depends on a drain finishing (S0).
- Rolling deploys send operator `Drain` intents, one node at a time per pool.

**Many cells.**

| Region-scoped | Cell-scoped |
| --- | --- |
| route table (OS1), issuer, CA and KMS key, data bucket, archive bucket (OS6), key vault (OS4), activation control streams (OD-EG6 b), router fleet, region placer | nodes, keeper journal and pool, worker pool (B3 OS-ST3), cell placer |

A cell is a failure boundary, not a capacity boundary (NOTE:417). Cells have configured limits on registered and awake databases. A cell at a limit is closed to new placements, and the region placer places elsewhere.

**Cross-cell move.**
1. The region placer picks target cell `C'` and node `T'`. `T'` admits through `Prefer`.
2. CAS `{cell := C', preferred := T'}`.
3. The source holder runs `plan` step 2 (`preferred = Some(false)`): `Release{None, false}` at `p`. If `d` was parked, this step is already done.
4. `T'` obtains a write leaf; the issuer sees `preferred = T'`. `T'` attaches to the **current segment's keepers in cell `C`** (the principal is cell-free), claims `Claim{None, Some(p)}`, installs and serves.
5. `T'` runs `StartExtend` onto an ensemble from `C'`'s journal (Boundary 2, OD-EG6 a).
6. A Bijection K10 handoff reply is `(e, c = p)` under the same `RtIncarnation`.

No object is copied, because the data bucket is regional. The source reaper's missing key authority (NOTE path item 20) disappears: reclamation runs in `d`'s writer tenure wherever it is (RTR:57 X14), and keys go to any attached leaf of `d`.

**R5 holds.** Route rows and `preferred` are hints. B38.1 rests on `handoff_fences`, RT S2 over LK G2 (BJR:65). K10 stores cuts. Moves append no control record (A-MOVE), so `handoff_incarnation` holds. EGL's R5 gaps (1)–(5) stand (EGL:684-690). D114: a Bijection domain relocation across cells still needs its residency conjunct in `succeed` before it ships (BJR:621). An RTDB-internal move under B39 needs no K10 action.

**Region loss** is beyond the model. Recovery is RT's successor path from OD-SC11's replica, with a **new** incarnation, so tokens expire with `Expired{InstallationRestored}` (BJR:49 XC7). That is honest: history above the newest copy is gone.

### 2.11 Autoscaling signals (path item 13; amends OS9)

- **Node samples.** Each node emits a CloudWatch Embedded Metric Format line on stdout at a configured period, into its existing log group. Namespace `RTDB/Cell`, dimension `Cell`:
  - `NodeUtilization`: the maximum over §2.9's node dimensions of smoothed use over limit;
  - `AwakeDatabases`, `WakesInFlight`, `HotDatabases`;
  - `AdmissionRefusals` with a `Dimension` property, and `DatabaseCeilingEvents`.
  No new AWS API call is on the node's path.
- **Scale-out.** ECS target tracking on the average `NodeUtilization` of the cell's node service (OS-SC7). The target is configuration. It is chosen so that the nodes left after a zone loss can absorb that zone's holdings, which is a structural property, not a number.
- **Status.** `rtdb-multi status` aggregates node rows and samples instead of scanning deployments and members (NOTE item 33; MS `admin.rs`).
- The placer and ECS read the same metric. Neither can make the other unsafe: a node with holdings is protected (SA5), and a drained node that ECS keeps is headroom.

### 2.12 Scaling one database (D11, R9): interfaces kept separable

| Interface (NOTE:494-502) | Constraint here | Gate |
| --- | --- | --- |
| A log position that can become global | Leaves, sessions and routes never name a position or an epoch | **D11-G1**: no code outside the W9 adapter (`rust/crates/journal-logkeeper/**`) maps `Pos` to a keeper record index or segment |
| Execution that reads the log | Read rights at keepers belong to a principal, not to "the holder". A future executor holds a reader leaf | **D11-G2**: `fold::admit` stays pure over `(state, entry)` |
| State split by key prefix | Storage scope is a prefix list; admission measures per `(database, node)` | **D11-G3**: file and page keys stay IID-prefix-ordered (B3:264) |
| Batches with declared read and write sets | Unaffected: Bijection `ASSERT`, RT J7/J40 `guard_exact` | **D11-G4**: guards stay data in the record |
| Per-table locality key | **OD-EG9**, unchanged. B3 makes it an IID-prefix layout parameter (B3:282) | — |

Nothing here assumes one node per database for reads. `DatabaseCeilingEvents` (§2.9) is the measurement that tells the owner when D11 step 1 is needed. No number is set.

### 2.13 Signed time across cells and backends (R6, EG20)

`stamp` is served by the region's journal ensembles (LKR:135). Every cell's journal is verified under the region's anchor set (OD-EG6 a), so a database in any cell, on keepers or on an object loglet, uses its region's journal ensembles. A verifier accepts `f + 1` members of a journal ensemble current at a verified `roster_at`, with a fresh challenge, so keeper pool scaling changes the members and not the rule. `stamp` uses roster attestation keys, never the issuer key, so nothing here changes it.

### 2.14 Delete, merge, move

| Mechanism | Where | Verdict | Forced by | Owner (R10) |
| --- | --- | --- | --- | --- |
| Cell secret and everything it mints | MS `capability.rs:17-175`; callers in `multi/src/{admin,agent,control,flight_gateway,gateway,main,session,process}.rs`, `server/src/runtime.rs` | **Delete** | EG17.2–3 | Multi lane (OD-EG8) |
| `ControlKey`, `control_grant`, plaintext control TCP | MS `control.rs:192-259` | **Replace** by mTLS plus `authorize` | EG17.1 | Multi lane |
| Gateway pgwire authentication; 30 s capability; plain dial | MS `gateway.rs:469-490, 575`; `session.rs` | **Replace** by the SNI router | EG4, EG17 | Multi lane |
| Separate Flight gateway | MS `flight_gateway.rs` | **Merge** into the router | NOTE path item 21 | Multi lane |
| Move verbs (`ActivateForMove`, `ParkForMove`, `MoveTicket`, regional source and writer verbs) | MS `control.rs:50-110` | **Merge** into `Prefer` and `Park` | EG15, EG1.3 | Multi lane |
| `--cell-secret` and its commands | MS `main.rs:24-47` | **Delete** | EG17.3 | Multi lane |
| Unauthenticated operator verbs | MS `main.rs:94,116-133` | **Merge** into route `intent` writes | EG17, EG3 | Multi lane |
| `max_active: None`; declared-size admission; pressure as `Unavailable` | MS `agent.rs:41,57,378,454,492` | **Replace** by `admit` | EG19 | Multi lane |
| Directory TCP protocol in production | `directory/src/network.rs:1-6` | **Loopback, development only** | EG17.1, OD-EG5 | r-w9-retire-docs (OWN:56) |
| Exact-match keeper allowlists | LKT:87, 116, 150-173 | **Replace** by URI-shape class plus `Attach` | EG16, item 17 | w2-kwire |
| `pgwire` `CapabilityVerifier` | `rust/crates/pgwire` | **Replace** by the authenticated client principal | EG17 | r-w2-replication (OWN:94) |
| Activation appends by nodes | Multi activation shells | **Move** to the issuer's activation principal | EG17 | Multi lane plus eg-w8-access |
| `RTDB_CELL_SECRET`; node task `multi/*` grant; vault mounts; suspended node scale-in; per-cell data bucket | CTL `hosting_rtdb_runtime.tf:310`; `hosting_rtdb_signed.tf:3-4,25-30,60-67`; `hosting_rtdb_compute.tf:5-7,28-35,49` | **Owner steps** OS-SC3, OS-SC4, OS-SC7, OS-SC8 | EG17, SC-7 | Owner |

**Not deleted:** `rust/crates/auth/**` (client authenticators and `StoreScope`), `rust/crates/tls/**` (Kafka keystores), `rust/crates/tenure` (it is `rtdb-tenure`, EGL:609).

---

## 3. Laws (Lean 4.35, no Mathlib; each line is one theorem)

### 3.1 Logkeeper access (`verification/lean/Logkeeper/Kernel/{Keeper,Laws,System}.lean`; w1-kernel)

`Genesis` gains `writer reader : IdentityId`, and `Ctx` gains `principal : Option IdentityId`.

- **KK-A1 `foreign_principal_refused`**: `req ∈ {Promise b, Accept b …, Fetch b …, Trim b …, Join g Create} → b.tenure = .writer → ctx.principal ≠ some g.writer → step σ req ctx = (σ, .unauthorized)`.
- **KK-A2 `reader_never_mutates`**: an attached read principal (`ctx.class = .client`) gets `(σ, .unauthorized)` for every ballot-bearing request.
- **KK-A3 `read_admission`**: `read`, `Fetch` payloads and `Observe` reply with content iff `ctx.class = .repairer ∨ ctx.principal = some g.writer ∨ ctx.principal = some g.reader`; otherwise `(σ, .unauthorized)`.
- **KK-A4 `unauthorized_inert`**: every `.unauthorized` reply leaves `σ` unchanged and has `activity = false`.
- **KK-A5 `custody_principal_free`**: under `b.tenure = .custody`, `step` does not read `ctx.principal`.
- **KK-A6 `activity_per_process`**: `Observe (some b)` sets `touched` only if `b.identity = ctx.identity`. So two contexts with equal `principal` and different `identity` cannot refresh each other's activity. This is X24 restated over the new `Ctx`.
- **System corollary `principal_isolation`** (`Kernel/System.lean`): for a stream `s` and a non-Repairer process whose attachments never name `genesis(s).writer` or `.reader`, no step of that process changes any keeper's `σ` for `s`, and no reply carries `s`'s content. From KK-A1 to KK-A4 and `step_deterministic_local` (KK14).

**Request to Boundary 2** (`Kernel/Segment.lean`, beside VS1–VS7):
- **VS8 `principal_inherited`**: along a chain, `(genesis (k+1)).writer = (genesis k).writer ∧ (genesis (k+1)).reader = (genesis k).reader`. From the `Extend` admission clause of §2.3.

### 3.2 RTDB Access (`verification/rtdb/RTDB/Access/{Authorize,Issue,Isolation}.lean`; eg-w8-access)

Definitions mirror §2.4. Signatures are abstract: a `Leaf` value exists only as output of `issue` (A-crypto, SA1).

- **AC1 `role_gate`**: `authorize m ch a r now = .admit s → r.target = none → (ch.peer_role, cls r.verb) ∈ m.direct`.
- **AC2 `channel_bound`**: `authorize m ch (some l) r now = .admit (some s) → l.spki = ch.peer_spki`.
- **AC3 `target_bound`**: `authorize … = .admit (some s) → r.target = some (s.d, s.inc) ∧ mode_allows s.mode r.verb ∧ ∀ x ∈ r.reads_of, x = (s.d, s.inc) ∨ x ∈ s.ancestors ∨ x ∈ s.children`.
- **AC4 `read_never_writes`**: `l.scope.mode = .read → isWrite r.verb → authorize m ch (some l) r now ≠ .admit _`.
- **AC5 `time_only_narrows`**: `authorize m ch a r now = .admit s → authorize₀ m ch a r = .admit s`, and `authorize₀ m ch (some l) r = .admit s → now < l.not_after → authorize m ch (some l) r now = .admit s`. `authorize₀` drops clause 3.
- **AC6 `no_cross_database`**: for target-bearing verbs, `l.scope.d ≠ d' → ¬ authorize m ch (some l) {r with target := some (d', i)} now = .admit _`, unless `(d', i)` is an ancestor or child and `r` is a read.
- **AC7 `client_bound`**: `ch.client = some p → authorize m ch none r now = .admit _ → r.target.map (·.1) = some p.database`.
- **IS1 `issue_only_routed`**: `issue v q L now T = .issue spec → v.version ≥ q.at_least ∧ (q.mode = .write → v.preferred = some q.node) ∧ (q.mode = .read → q.node ∈ v.servers ∨ v.preferred = some q.node)`.
- **IS2 `grant_exact`**: `issue … = .issue spec → spec.scope.d = q.d ∧ spec.scope.inc = q.inc ∧ spec.scope.mode = q.mode ∧ spec.spki = q.spki ∧ spec.not_after = now + T`.
- **IS3 `reread_iff_stale`**: `issue v q L now T = .reread ↔ v.version < q.at_least`.
- **IS4 `moved_refuses`**: `v.version ≥ q.at_least → q.mode = .write → v.preferred ≠ some q.node → issue v q L now T = .refuse .notRouted`. A renewal after a move refuses.
- **IS5 `scope_bounded`**: `issue … = .issue spec → spec.scope.ancestors.length + spec.scope.children.length ≤ L.bound`.
- **BR1 `blast_radius`** (`Isolation.lean`, over an abstract trace): take a compromised node set `C` and any `.admit (some s)` on a channel whose peer is `c ∈ C`. Then the trace contains `issue v q _ t T = .issue spec` with `q.node = c`, `spec.scope = s`, `t ≤ use_time < t + T + ε`, and `v` naming `c` as `preferred` or in `servers` (writes need `preferred`).
- **BR2 `two_party`**: under SA1 and SA3, a view naming `c` for `d` exists only if a placer wrote it. So `C` exercises no scope over a database never routed to `C` unless a placer or the issuer is also compromised. Today any cell process holds the cell secret, so one party suffices.

### 3.3 RTDB tenure (r-w6-tenure)

In `verification/rtdb/RTDB/Writer/Session.lean`:
- **S-AUTH `credential_refusal_keeps_tenure`**: `s.phase = .writer e c → (session.step s (.appendFailed e at .unauthorized)).1.phase = s.phase ∧ Release ∉ effects ∧ Demote ∉ effects ∧ effects.contains (.refuse _ _ .credentialRefused)`. Also `s.phase = .claiming … → (session.step s (.claimRefused .unauthorized)).1.phase = .follower`.

In `verification/rtdb/RTDB/Serve/Park.lean` (corollaries of settled laws, named so that Bijection and EG14 can cite them):
- **PW1 `wake_after_park_unguarded`**: `o.released = some (p, none) → o.active → o.preferred = some true → ¬ o.holding → plan o q = .claim none (some p)`. An instance of RTF step 4, D2, D3.
- **PW2 `wake_exact`**: a claim with `expect = some p` that reaches `writable` has cover `p`, and its first batch time exceeds `t_through p`. From S10, S5 and EG9.4.
- **PW3 `parked_inert`**: with `¬ o.holding` and `o.preferred ≠ some true`, `plan o q = .stay` for every `o`. With D5, no periodic action exists.

In `verification/rtdb/RTDB/Multi/Activation.lean`:
- **A-MOVE `move_keeps_binding`**: `(∀ op ∈ ops, op.controlAppend = none) → resolve (c.afterAll ops) n = resolve c n`, where `ops` ranges over `Release`, `Claim`, `Announce`, `Extend`, and node or cell changes. Its value is the named theorem that BJ XC7 and K10 cite: a move never needs `rebase`.

### 3.4 Timing law (EG22, credential row)

**TL-LEAF (A-clock(ε)).** A leaf issued at `t₀` with lifetime `T` is accepted at true time `t` only if `t < t₀ + T + ε`. After a move, a predecessor's residual access lasts at most `T + ε` past its last renewal, and it is exposure only (EG1). `T` is configuration, bounded above by the storage provider's maximum session for the issuer's exchange. TL-LEAF is a published parameter with a test, not a Lean theorem: no kernel state models a verifier's cache (the reason Bijection gives for T-key).

### 3.5 No law (tests and D12 only)

`admit` and every limit; the placer and its queues; hot-database policy; drain selection; autoscaling; URI and certificate encodings; the `rtdb-scope` extension codec; bootstrap authentication; the router. RT S0 makes them irrelevant to safety (RTF:40).

**No TLA+ here.** Every concurrent interaction is either a conditional write on one route key, whose races only delay (S0, EA2), or the log epoch, covered by LK, RT and Boundary 2's `SealExtend.tla`. `authorize` and `issue` are single steps. The issuer's cache-versus-store race is IS3 plus `Reread`.

---

## 4. Rust shape

### 4.1 Verified functions (Verus, linked to Lean)

| Function | File (owner) | Verus area | Lean link |
| --- | --- | --- | --- |
| `authorized(ctx, b, g)`, `may_read(ctx, g)`; KK-A1–A6 as `ensures` on `step`'s arms | LK `src/stream/keeper/kernel.rs` (w2-types-keeper) | `kernel_keeper` | `Kernel.Keeper`, `Kernel.Laws` |
| `valid_next` `Extend` principal clause | LK `history/src/kernel/authority.rs` (w2-types-keeper; Boundary 2 request) | `kernel_authority` | VS8 |
| `authorize`, `issue` | `rust/crates/access/src/{authorize,issue}.rs` (eg-w8-access) | `access` (new) | `RTDB.Access` |
| `session::step`, `Unauthorized` arms | `rust/crates/tenure/src/session.rs` (r-w6-tenure) | `writer_session` | S-AUTH |

Each law has a failing control in its Verus area: the variant that drops the clause must fail verification.

### 4.2 Shells (thin, each behind a gate)

| Shell | Path (owner) | Does | Must not |
| --- | --- | --- | --- |
| LK transport classing and `Attach` | `src/stream/transport.rs` identity items, `src/stream/kwire/**` (w2-kwire) | chain to the root, SPKI equality, `notAfter`, URI shape to class, per-`(channel, stream)` `Ctx` | build `Ctx` anywhere else; put a signature into `step` |
| LK proposer refusal | `src/stream/proposer/mod.rs` (w6-session) | `Unauthorized` only when no keeper may have accepted | map it to `Unavailable` otherwise |
| RTDB identity | `rust/crates/identity/**` (new; eg-w8-access) | rustls configs from the role leaf; hot reload; `Attach`; leaf and session cache; renewal; `Reattach`; `VerifiedLeaf` construction | decide any verb |
| Issuer | `rust/crates/issuer/**` (new binary; eg-w8-access) | bootstrap auth; feed-cached `RouteView`; `issue`; KMS `Sign`; `sts:AssumeRole` with session policy; activation principal for `change_step` | write route rows; keep tenant data |
| Router | `rust/crates/multi/src/router.rs` (Multi lane) | SNI parse, pgwire `SSLRequest`, splice, miss to `wake` | terminate TLS; hold a key |
| Placer | `rust/crates/multi/src/placer.rs` (pure) and `admin.rs` shell (Multi lane) | §2.10 queues | read a clock in `decide` (RTR:182) |
| Admission | `rust/crates/multi/src/admission.rs` (Multi lane) | measure `Usage`, `admit`, mint `Admitted` | call a port |
| Node agent | `rust/crates/multi/src/{agent,load,ecs_protection}.rs` (Multi lane) | wake and park order; task protection; EMF samples | release on any credential, issuer or control-plane error |
| Object credentials | `rust/crates/s3/**` (r-w3-storage) | `S3Authorization::Rotating` (`s3/src/lib.rs:73-88, 246`) fed by issuer sessions per `(d, inc)` store | hold a node-wide data role |
| Fair I/O | `rust/crates/storage/src/io_lane.rs` (r-w3-storage) | DRR over share, then database | — |
| Key service | `rust/crates/{crypt,keystore-file}/**` (r-w7-erase) | `authorize` over the attached leaf before unwrap | read a vault from node disk |
| Genesis builder | `rust/crates/journal-logkeeper/**` (w9-rtdb-adapter) | `writer`, `reader` from the holder principals; `n = 5` (OD-EG2) | use the D115 client principal |

### 4.3 Gates (local runs, no CI)

- **G-SC1** No shared secret: `git grep -nE 'CellSecret|ring::hmac|cell[-_]secret|ControlKey|RTDB_CELL_SECRET' -- rust/crates/{multi,server,node}` is empty.
- **G-SC2** No plaintext dial: `git grep -n 'TcpStream::connect\|TcpListener::bind' -- rust/crates/multi/src` matches only `identity`-built listeners and `directory/src/network.rs` under its loopback check.
- **G-SC3** `VerifiedLeaf` is constructed only in `rust/crates/identity` (symbol check, in the form of Bijection's `symbols.py`).
- **G-SC4** `Admitted` is constructed only in `multi/src/admission.rs`, and every activation, fork, create and wake port method takes `&Admitted`.
- **G-SC5** `rust/crates/access` has no `SystemTime::now`, `Instant::now`, `tokio` or `std::net` (RTR:182).
- **G-SC6** No `Release` effect is reachable from `Expired`, `NotRouted`, `Unauthorized` or an issuer error: the only `Release` producer in `multi/src/agent.rs` is `plan`'s output arm.
- **G-SC7** LK: `Ctx {` is built only in the transport shell and test fixtures.
- **G-SC8** No admission refusal is `Unavailable`: `git grep -nE 'AnomalyCategory::Unavailable,\s*(NODE_UNDER_PRESSURE|ACTIVATION_RATE_LIMITED)' -- rust/crates/multi/src` is empty.
- **G-SC9** D11-G1 to D11-G4 (§2.12), one script in `rust/crates/access/gates/d11.sh`.

---

## 5. Other evidence

### 5.1 D12 (requests to eg-w2-sim and r-w10-*; B1 §2.5–2.6)

**Registry refinements.**

| Class | Change | Phases | Gates from |
| --- | --- | --- | --- |
| FC-PRINCIPAL | Widened to an **adversarial authenticated process**: a node, worker, repairer or router with valid keys that ignores the protocol. It appends, seals, trims, extends or reads another database's stream; presents a leaf on another channel; requests an unrouted leaf; keeps a leaf past a move; appends to an activation stream | all | 2 (EG-W8) |
| **FC-ISSUER** (new) | Issuer, KMS or STS down, slow or refusing; issuer feed stale; leaf expiry under load | steady, wake, takeover | 2 (EG-W8) |
| **FC-SCALE** (new) | ECS lowers the desired count at random times, honouring protection; drains interrupted; deploys one by one | steady, park, wake | 2 (EG-W9) |
| FC-LOAD | Adds wake storms at the queue limit concurrent with failover storms, a noisy share, a hot database | park, wake, steady | 2 (EG-W9) |
| FC-KEEPER (cell move) | Adds cross-cell move under route staleness and keeper loss | extend | 2 (EG-W12) |

**Oracles.** O-Security (B1:387) gets BR1's predicate: every effect at a keeper, the object-store fake, the key-service fake or a peer touches a database whose leaf the acting process held at that step, and that leaf was issued against a view naming it. The fakes enforce OS-SC3's session policies and §2.7's key policy as models. O-Serving gains: no release with a credential or issuer cause. O-Admit, O-Identity and O-Idle are used unchanged.

**Negative controls** (each fails first at the named oracle or law):

| Id | Mutation | Fails first |
| --- | --- | --- |
| NC-PRINCIPAL (re-pointed) | Drop `ctx.principal = some g.writer` | KK-A1; O-Authority |
| NC-CHANNEL (re-pointed) | `Attach` skips SPKI equality | AC2; O-Security |
| NC-READER-WRITES | A read leaf yields class `Writer` | KK-A2; O-Security |
| NC-UNAUTH-ACTIVITY | `Unauthorized` sets `activity` | KK-A4; O-Failover (a foreign principal blocks takeover) |
| NC-SHARED-IDENTITY | `ctx.identity` := the principal (EGL C5 literally) | KK-A6; O-Progress (a second leaf holder refreshes a dead holder) |
| NC-ISSUE-UNROUTED | `issue` ignores the route | IS1; O-Security |
| NC-SCOPE-SEPARATOR | Prefix match without a path separator | AC3; unit test |
| NC-AUTH-RELEASE | `Unauthorized` yields `Release` | S-AUTH; O-Serving |
| NC-ACTIVATION-NODE | Nodes hold the activation principal | O-Security |
| NC-EXTEND-FOREIGN | `Extend` admitted to a foreign writer | VS8; O-Security |
| NC-ADMIT-AFTER | A port call before `admit` | G-SC4; O-Admit |
| NC-BUSY | Admission refusal as `Unavailable` | O-Outcomes (an `unknown` for a no-effect request) |
| NC-QUEUE | Wake and failover share one queue | O-Progress (wakes starve under a failover storm) |
| NC-FIFO | DRR replaced by FIFO | O-Progress (EG19.2 clause) |
| NC-PROTECT | No task protection | O-Durable or O-Progress under FC-SCALE (a holding node stopped) |
| NC-CELL-BUCKET | Per-cell data bucket in the topology | O-Fork (a copy) or O-Security (cross-cell `AccessDenied`) |
| NC-WAKE-GUARDED | A wake after park uses a guarded claim | PW1; O-Idle |
| NC-INCARNATION | (existing) a move mints a new `RtIncarnation` | A-MOVE; O-Identity |

The gate is B1's G-SIM: every class covered, no seed fails, every control fails.

### 5.2 Tests outside the cell (local runs)

- **Handshake matrix** for every role pair: wrong root, expired, not yet valid, wrong URI shape, two principal URIs, SPKI mismatch on `Attach`, a holder leaf presented on another node's channel (eg-w8-access, w2-kwire).
- **Issuer:** refusal when the route names another node; renewal with the store down against the cache; `Reread` exactly when stale; `ScopeTooWide`; bootstrap refusal for an unmapped role ARN.
- **Storage:** a MinIO policy run with an issuer-shaped session policy: cross-prefix get refused, put without `If-None-Match` refused on data, ledger CAS accepted (B3 OS-ST1).
- **Router:** pgwire `SSLRequest` then SNI splice; gRPC SNI splice; unknown SNI; parked SNI to `wake`.
- **Admission:** a property test that a refused request leaves every port fake untouched.
- **Backends:** the `ObjectStore` conformance suite (create-only, per-key CAS, scoped credential) on the S3 fake and MinIO; on GCS and Azure emulators only under OD-SC11.

---

## 6. Owner steps (infrastructure; exact content; no lane edits infra, Terraform, `deploy/` or `.github`)

These amend EGL OS1, OS3, OS4, OS5, OS9 and B3 OS-ST1, OS-ST2. Values in angle brackets and named parameters are configuration.

| Id | Step | Content |
| --- | --- | --- |
| **OS-SC1** | Region root and issuer CA (replaces OS3's per-role templates) | Per region:<br>- AWS Private CA root `rtdb-root-<region>`, `GENERAL_PURPOSE` mode. No IAM principal may `acm-pca:IssueCertificate` on it except the one-time step below.<br>- KMS key `alias/rtdb-issuer-<region>`, `KeySpec = ECC_NIST_P256`, `KeyUsage = SIGN_VERIFY`. Key policy: `kms:Sign` and `kms:GetPublicKey` only for role `rtdb-issuer`.<br>- One-time: run `rtdb-issuer csr` (signs a CSR through KMS) and issue it from the root with template `arn:aws:acm-pca:::template/SubordinateCACertificate_PathLen0/V1`. Name constraints: permitted URI `urn:rtdb:`, `urn:logkeeper:`; permitted DNS `.<region-domain>`.<br>- SSM parameter `/rtdb/<region>/trust` = the root and the issuer CA certificate, read at start and on `SIGHUP` by every RTDB process and keeper. |
| **OS-SC2** | Bootstrap mapping | SSM parameter `/rtdb/<region>/issuer/roles`, JSON `{ "<role ARN>": "<role>" }` for the ECS task roles `rtdb-node`, `rtdb-worker`, `rtdb-router`, `rtdb-placer`, `rtdb-keyservice`, the keeper instance role `logkeeper-keeper`, and the task roles `logkeeper-repairer`, `logkeeper-enroller`. Operator roles map to `operator`. No other identity source. |
| **OS-SC3** | Storage roles and the regional bucket (amends B3 OS-ST2 and OS5) | **Bucket.** One `rtdb-data-<region>` per region, not per cell, with B3 OS-ST1's statements, lifecycle and disabled versioning unchanged.<br>**Roles.** `rtdb-holder`, `rtdb-worker`, `rtdb-reader` keep B3 OS-ST2's permissions. Replace their trust policies with: principal `arn:aws:iam::<account>:role/rtdb-issuer`, actions `sts:AssumeRole`, `sts:TagSession`. Remove the node role and the worker instance profile from them.<br>**Issuer role.** `sts:AssumeRole` and `sts:TagSession` on those three roles; `kms:Sign` on OS-SC1's key; `dynamodb:GetItem`, `dynamodb:DescribeStream`, `dynamodb:GetRecords`, `dynamodb:GetShardIterator` on the route table.<br>**Node task role.** Remove `s3:GetObject`, `s3:PutObject`, `s3:AbortMultipartUpload`, `s3:ListMultipartUploadParts` on `multi/*` (CTL `hosting_rtdb_signed.tf:60-67`), after step SC9 lands. |
| **OS-SC4** | Key service (refines OS4) | The KMS key policy admits only the `rtdb-keyservice` task role (`kms:Decrypt`, `kms:GenerateDataKey`). The vault leaves node mounts: remove `checkpoint-keys` and `source-checkpoint-keys` from node tasks (CTL `hosting_rtdb_signed.tf:3-4,25-30`) after step SC10 lands, and mount it in the key service task. Its listener requires mTLS under OS-SC1. |
| **OS-SC5** | Route table (amends OS1) | `rtdb-routes-<region>` gains attributes `servers` (SS), `state` (S, `placed` or `parked`), `share` (S), `intent` (M), beside `cell`, `preferred`, `version`, `updated_at`.<br>IAM: `PutItem`/`UpdateItem` conditioned on `version` for `rtdb-placer` only; `UpdateItem` restricted by `dynamodb:Attributes` to `intent` for operator roles; `GetItem` plus stream read for `rtdb-router` and `rtdb-issuer`. No other writer. |
| **OS-SC6** | Regional front door and cross-cell paths | One NLB per region with TCP listeners on the pgwire and Flight ports, targeting the `rtdb-router-<region>` service. Route 53 alias records `*.<region-domain>` and `*.r.<region-domain>` to it.<br>Security groups: router → nodes of every cell on the client ports; node → node across cells on the peer port; node → keepers of every cell's journal on the keeper port (claims on a source cell's segment during a move); node and keeper → issuer on its port; placer → nodes on the control port. All TLS. The directory port is never opened off-host. |
| **OS-SC7** | Autoscaling and scale-in (replaces OS9) | Node task role: `ecs:UpdateTaskProtection`, `ecs:GetTaskProtection` on `arn:aws:ecs:<region>:<account>:task/<cluster>/*` (the same grant exists for managed targets, CTL `hosting_managed_targets.tf:221`).<br>Replace the node service's CPU and memory policies (CTL `hosting_rtdb_compute.tf:11-14,38-55`) with one target-tracking policy: `customized_metric_specification { namespace = "RTDB/Cell", metric_name = "NodeUtilization", dimensions { name = "Cell", value = <cell> }, statistic = "Average" }`, `target_value = <u*>`, cooldowns as configuration.<br>Only after FC-SCALE's evidence exists (step SC13): set `suspend_scale_in = false` for nodes (`hosting_rtdb_compute.tf:7`), remove the nodes' `suspended_state` block (`:28-35`) and `disable_scale_in` (`:49`).<br>Node service: `deployment_minimum_healthy_percent = 100`, `stopTimeout` at the platform maximum, `min_capacity` = the configured warm floor. Deploys drive old tasks out with `Drain` intents. |
| **OS-SC8** | Remove the cell secret | After G-SC1 passes on the deployed release: delete `RTDB_CELL_SECRET` from every RTDB task definition (CTL `hosting_rtdb_runtime.tf:310`) and its test expectations, then schedule deletion of the Secrets Manager secret with the default recovery window. |
| **OS-SC9** | Services | ECS services `rtdb-issuer-<region>` and `rtdb-router-<region>` (at least one task per zone) and `rtdb-placer-<region>` (region scope), each with its task role from OS-SC2. The cell placer runs in each cell's existing admin service. No inbound from the internet except the NLB to routers. |
| **OS-SC10** | Bijection trust | Bijection hosts that call RTDB add `/rtdb/<region>/trust`'s root to their RTDB client trust store and address databases as `<d>.<region-domain>`. A release input in `external/control` (read only for lanes). |
| **OS-SC11** | Cross-region replica (only if OD-SC11 (b)) | Same-account S3 Replication from `rtdb-data-<region>` and the archive bucket to buckets in `<region2>`, with replica deletion markers replicated. A KMS multi-Region replica of OS4's key. The key service vault is replicated by the key service itself (not by S3), and its replica is registered in RT G12's inventory. Object Lock is **not** enabled on data prefixes, because reclamation deletes by grant (B3 OS-ST1). |

---

## 7. Implementation steps (ordered after R1's readiness; disjoint ownership)

**Rules.**
- **Readiness first (R1).** Nothing below starts before RD1 and RD2 have evidence (EGL:543-544), except decisions and the additive types RD5 forces before LK switch S.
- **Order.** EG-W8 (D10) after D1/D2, then EG-W9 (D9), then the new **EG-W12 (many cells)**, which needs EG-W6's cross-journal extend (OD-EG6 a). D12 runs throughout (EG-W2).
- **Ownership.** Paths of the Multi lane (OWN:90-91, 106, 139-143) are **requests** until OD-EG8 transfers them. Paths of running lanes are requests to those lanes. One new lane, **eg-w8-access**, owns only new paths: `rust/crates/{access,identity,issuer}/**`, `verification/rtdb/RTDB/Access/**`, the Verus area `access` and its link area. Its OWNERS rows and workspace member lines are requested from r-w0-infra.
- **Status evidence** for every step is the lane report naming the landed `origin/main` SHA and the local gate log. There is no CI.

| # | Step | Owner (paths) | Depends on | Landing gate |
| --- | --- | --- | --- | --- |
| SC0 | Owner decides OD-EG4 with OD-SC1 **before LK switch S** (RD5) | Owner; LKD entry by the coordinator | — | entry on LK `main` |
| SC1 | `Genesis.{writer, reader}` (one commit with Boundary 2's `prev`); `Ctx.principal`; `authorized(ctx, b, g)`, `may_read`; KK-A1–A6 `ensures` | w2-types-keeper (`history/src/kernel/{types,authority}.rs`, `src/stream/keeper/kernel.rs`, Verus `kernel_keeper`, `kernel_authority`) | SC0 | Verus areas pass; NC-PRINCIPAL, NC-READER-WRITES, NC-UNAUTH-ACTIVITY fail their builds |
| SC2 | KK-A1–A6 and `principal_isolation` in Lean | w1-kernel (`Kernel/{Keeper,Laws,System}.lean`) | SC1 types | `lake build`; `#print axioms` standard only; controls fail |
| SC3 | VS8 and the `Extend` principal clause | Boundary 2's owners (w2-types-keeper, w1-kernel), **request** | OD-EG1 | NC-EXTEND-FOREIGN fails |
| SC4 | URI-shape classing; `Attach` frame; per-`(channel, stream)` `Ctx`; deny list | w2-kwire (`src/stream/kwire/**`, transport identity items) | SC1 | handshake matrix (LK half); G-SC7 |
| SC5 | Proposer reports `Unauthorized` per LK G3 | w6-session (`src/stream/proposer/**`), **request** | — | NC-UNAUTH (B1) fails |
| SC6 | `rtdb-access`: `authorize`, `issue`; Verus `access`; Lean `RTDB/Access/**` with BR1, BR2 | eg-w8-access | RD1, RD2 | `cargo test --locked -p rtdb-access`; Verus `access`; `lake build RTDB.Access`; G-SC5 |
| SC7 | `rtdb-identity` and `rtdb-issuer` | eg-w8-access | SC6; OS-SC1, OS-SC2 for live runs only | handshake matrix (RTDB half); issuer tests (§5.2) |
| SC8 | S-AUTH arms; PW1–PW3; A-MOVE | r-w6-tenure (`tenure/src/session.rs`; `RTDB/Writer/Session.lean`, `Serve/Park.lean`, `Multi/Activation.lean`) | — | Verus `writer_session`; NC-AUTH-RELEASE fails |
| SC9 | Issuer-session provider per `(d, inc)` store; DRR in `io_lane` | r-w3-storage (`rust/crates/{s3,storage}/**`) | SC7 API | `cargo test --locked -p rtdb-s3 -p rtdb-storage io_lane`; MinIO policy run |
| SC10 | Key service runs `authorize`; inventory rows | r-w7-erase (`rust/crates/{crypt,keystore-file}/**`, `RTDB/Erase/**`) | SC6 | unwrap with another `(d, inc)` leaf refused |
| SC11 | Genesis builder takes the holder principals; `n = 5` | w9-rtdb-adapter (`rust/crates/journal-logkeeper/**`) | SC1; OD-EG2 | adapter tests |
| SC12 | mTLS control; delete the cell secret, `ControlKey`, flags; router; operator intents; `pgwire` verifier replaced | Multi lane (`multi/src/{router,gateway,flight_gateway,capability,control,main,session,process}.rs`, `server/src/runtime.rs`), **request**; `rust/crates/pgwire` (r-w2-replication), **request** | SC7; RD3; OD-EG8 | `cargo test --locked -p rtdb-multi`; G-SC1, G-SC2; router tests |
| SC13 | `admission.rs`, `placer.rs` queues, `Admitted` gate, `Busy` refusals, wake and park order, task protection, drain, EMF samples, `status` over node rows, merged move verbs | Multi lane (`multi/src/{admission,placer,admin,agent,load,ecs_protection,control}.rs`; `server/src/multi/activation*`), **request**; coordinate with Boundary 4's reconciler (same function) | SC12; EG-W5 | G-SC4, G-SC6, G-SC8; FC-LOAD and FC-SCALE green; NC-QUEUE, NC-PROTECT fail |
| SC14 | Activation by the issuer only | eg-w8-access (issuer side); Multi lane (remove node activation calls), **request** | SC7, SC13; OD-SC4 | no activation `change_step` caller in `rust/crates/{multi,server,node}`; NC-ACTIVATION-NODE fails |
| SC15 | Bijection addresses databases by SNI name and trusts the region root; maps `rtdb/overloaded` | b-w7 (client side of `rtdb.adapter.v1`), **request**; OS-SC10 | SC12 | b-w7 adapter test against a router fixture |
| SC16 | Directory network protocol: loopback only | r-w9-retire-docs (`directory/src/network.rs`), **request** | — | a non-loopback bind is refused (test) |
| SC17 | D12 classes, oracles and controls of §5.1 | eg-w2-sim, r-w10-system, r-w10-trace; Multi fakes, **request** | progressively | G-SIM over §5.1 |
| SC18 | Cross-cell move driver in the region placer; regional bucket prefix | Multi lane (`multi/src/placer.rs`), **request**; r-w3-storage (bucket naming) | Boundary 2's cross-journal extend; OD-EG6; OD-SC9 | FC-KEEPER cell move green; NC-CELL-BUCKET, NC-INCARNATION fail |
| SC19 | `ObjectStore` conformance suite | r-w3-storage (`rust/crates/storage/**` test module) | — | passes on the S3 fake and MinIO |

**Owner steps follow their gates:** OS-SC1 and OS-SC2 before SC7 runs live; OS-SC3 and OS-SC4 after SC9 and SC10; OS-SC8 after G-SC1; OS-SC7's scale-in clause after SC13's FC-SCALE evidence; OS-SC6 and OS-SC9 before SC18.

**What changes for in-flight work.**
- **w2-types-keeper** (Phase 2 `Ctx`, LKK:31-38; `authorized`, LKK:335-336): gains `principal` and the genesis argument additively. No landed law changes meaning: with `principal = None` only Custody passes, as today's Repairer class does. Deciding OD-SC1 now avoids writing KK1–KK20's per-arm `ensures` twice.
- **w2-kwire**: the additive `IdentityClass` and `identity_id` derivation stay (LKT:176-183). The exact-match allowlist is not extended further.
- **w6-session**: SC5 is a classification fix in its existing file.
- **w9-rtdb-adapter**: the keyed genesis takes the holder principals, not D115's (finding §0.2 a).
- **r-w6-tenure**: two new `step` arms beside rule 8 (RTF:311).
- **Multi lane (inactive)**: its queued W8 call-site work must not add uses of `CellSecret`, `ControlKey` or the move verbs.
- **B3 lanes**: OS-ST2's policies stand; only their trust policy changes (owner step).

---

## 8. Owner decisions

| Id | Decision | Options | Recommendation and reason |
| --- | --- | --- | --- |
| **OD-SC1** | **How per-database authority reaches keepers** (refines OD-EG4; decide before S) | (a) Holder leaf over the node key, attached per stream; `Ctx.identity` stays the process, `Ctx.principal` is new; `Genesis.writer`/`reader` name holder principals.<br>(b) `Ctx.identity` := the database principal (EGL C5 literally).<br>(c) One TLS connection per `(node, database)`.<br>(d) An issuer-signed delegation instead of a leaf | **(a).** (b) collapses A-fresh and X24's activity rule onto every holder of `d`'s leaf (LKR:81, 105). (c) puts a handshake on every wake and grows keeper connections with awake databases times ensemble size. (d) adds a second credential format. Naming the holder principal, not D115's, keeps Bijection processes off the keeper path. |
| **OD-SC2** | **The issuer, and EG2** | (a) One regional issuer with a KMS-held CA key, bootstrap by `sts:GetCallerIdentity`, renewal against the feed-cached route map. Amend EG2.3 to: "while every control service is down; the issuer and its KMS key are data-plane dependencies, like the object store".<br>(b) Per-replica in-memory CAs from ACM PCA.<br>(c) ACM PCA per leaf.<br>(d) No expiry | **(a).** The CA key never leaves KMS. (b)'s keys can be exfiltrated. (c) puts an external, quota-limited call on every wake. (d) makes exposure unbounded. `leaf_ttl` is configuration and trades outage tolerance against residual exposure (TL-LEAF). |
| **OD-SC3** | **Storage credentials** (amends B3 OS-ST2's trust policies) | (a) The issuer assumes the role with a session policy over B3's `<p>`, `<F>`, `<C>`.<br>(b) The node exchanges its leaf through IAM Roles Anywhere.<br>(c) Keep B3's node-assumed roles | **(a).** (b)'s static role policy over certificate tags cannot express fork-domain lists. (c) lets a node scope itself to any database (finding §0.2 c). |
| **OD-SC4** | **Activation control streams are written only by the issuer's activation principal** | (a) Issuer only; nodes request create, fork, restore and successor.<br>(b) Every node (today).<br>(c) Per-name control streams | **(a).** Under (b), a compromised node can rebind any name in its region shard. The issuer is already the isolation root (SA1), so (a) adds no trust. Wake and move append nothing (A-MOVE), so it stays off the hot path. It also gives the activator the lineage that leaves and fork admission need. |
| **OD-SC5** | **The gateway becomes an SNI layer-4 router; per-database server identity at nodes.** Changes client addressing | (a) SNI router.<br>(b) Pass-through login and resumption tickets bound to the gateway.<br>(c) The gateway authenticates and signs channel-bound assertions | **(a).** It removes the gateway from every trust path. (b) lets a compromised gateway replay sessions it carried. (c) lets it assert any principal. No guarantee forces transparent re-homing; the cost is reconnection on moves and drains. |
| **OD-SC6** | **Park and wake is a queue of the one placer** (amends NOTE D9.2) | (a) One placer with separate rate-limited queues.<br>(b) A separate waker service | **(a).** The NOTE's reason is isolation from slow loops (SCP:116), and separate queues give it. A second deployable adds a hop and a failure domain on every cold connection. |
| **OD-SC7** | **Fair-share key** (fixes EG19.2's "tenant") | (a) An opaque share key set by Bijection, then the database.<br>(b) Database only.<br>(c) Bijection installation id | **(a).** (b) gives a tenant with many databases more. (c) makes RTDB and Logkeeper learn Bijection's model. |
| **OD-SC8** | **Scale-in mechanism** | (a) Task protection while holding, plus placer drain.<br>(b) Keep node scale-in suspended (today).<br>(c) `SIGTERM` drain only | **(a).** It gives ECS a victim that RTDB can hand off. (c) lets ECS stop a holding node and turns scale-in into failovers. |
| **OD-SC9** | **Region-scoped resources** (adds content to OD-EG6) | (a) Data bucket, issuer, router fleet, route table, activation streams and region placer per region.<br>(b) Per cell | **(a).** A cross-cell move copies nothing only with a regional bucket. Per-cell resources turn "a cell bounds failures, not scale" (NOTE:417) into a copy per move. |
| **OD-SC10** | **Read leaves go only to nodes in route `servers`** (request to Boundary 4) | (a) Route-gated.<br>(b) Any registered node in the cell, rate-limited | **(a).** Under (b), a compromised node reads every tenant in its cell (finding §0.2 d). |
| **OD-SC11** | **Recovery beyond the region and other clouds** (items 14, 22) | (a) Region-local data and archive, stated as a limit; the `ObjectStore` contract and conformance suite now; GCS and Azure as recovery targets only when needed.<br>(b) (a) plus a cross-region replica of data, archive **and vault** (OS-SC11).<br>(c) Independent exports (outside erasure, RTD U8) | **(b)** if the owner wants a region-loss recovery promise, otherwise **(a)**. A ciphertext replica without its vault recovers nothing. The GCS crate's provider paths "have not been compiled or executed" (`gcs/README.adoc:15`). |
| **OD-SC12** | **Directory TCP protocol** (amends EGL §6, EGL:588) | (a) Loopback, development only.<br>(b) Add mTLS | **(a).** OD-EG5 makes the managed table the production store, and hardening a development path keeps it alive. |
| **OD-SC13** | **RTDB Access becomes a kernel area** (EGL §4 does not list it) | (a) Lean `RTDB/Access` with Verus `access`.<br>(b) Tests only | **(a).** The decision, not the encoding, is what failed (one HMAC for every scope), and RT G19 and A-auth rest on it. Encodings stay tests only (EGL §4.6). |
| **OD-SC14** | **NOTE wording** (with OD-EG10) | — | Security rule (NOTE:415): "mTLS everywhere; per-database holder leaves certifying the node's own key, issued only to the routed node; storage sessions per database incarnation, issued by the issuer; log permissions per stream by the genesis holder principal; no shared secret." D10.2's "per epoch" goes (§0.2 f). D9.1's warm pool reads "headroom on running nodes". Cells rule: "a move is a handoff onto a node in another cell, then an extend onto its keepers; data buckets are regional". |
| (ref) **OD-EG4, OD-EG6, OD-EG8, OD-EG9** | Per-stream principal; cross-journal moves; Multi lane transfer; locality key | unchanged | Decide OD-EG4 with OD-SC1 before S. SC12–SC14 and SC18 wait on OD-EG8. OD-EG9 stays as EGL:645. |
