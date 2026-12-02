# Step 0: the guarantee list, derived from the consumer

Draft, consumer-first lens. 2026-12-02. Snapshot: Logkeeper `origin/main` 521ad12d
(`/Users/sachaichbiah/code/lk-kernel-design`), RTDB `origin/main`
`dev/doc/rtdb-multi-writer-driven.md` (cited as **RTDB §x / line n**; the line numbers are
from `git show origin/main:dev/doc/rtdb-multi-writer-driven.md`).

Method: list what RTDB Multi needs, with the spec text or code that needs it. Then state
the fewest journal guarantees that cover those needs. Anything else the journal
provides has no forcing consumer need, so I propose to delete it or move it out.

---

## 0. What the consumer says it needs

RTDB sums up its whole requirement in one line: *"The journal sequences bytes, fences
writers and signs prefixes. Nothing else."* (RTDB §1, line 24). Its own guarantee matrix
G1–G7 (RTDB §5, line 1587) is the root of every journal guarantee below:

| RTDB | Need |
| --- | --- |
| G1 | Acknowledged writes survive: single-zone loss is lossless, and any larger loss is *declared* |
| G2 | One writer: the journal fence, combined with RTDB's lease and serving permit |
| G3 | Exact reads: one record per position, plus a linearizable head bound |
| G4 | A retry returns the original result: an identical append retry, idempotent operator calls |
| G5 | A funded call happens at most once: the timed effect at `c + 1`, `Refuse` after takeover, and a settlement proof |
| G6 | Exact recovery: every installed cut verifies against the source anchor |
| G7 | Fail closed: `Fenced`, `Unavailable` or `InvalidProof` withdraws or refuses |

### 0.1 What RTDB actually calls

The table counts call sites in `git grep` over `rust/` on RTDB `origin/main`, outside the
adapter crate `rust/crates/journal-logkeeper`. The adapter surface is
`journal-logkeeper/src/lib.rs` and `src/history.rs`.

| Surface | Sites | Need it serves |
| --- | ---: | --- |
| `create/seal/append/read/head/trim/delete` | many | G1–G4, G7 |
| `retained_prefix` (= `Writer::observed_head`: floor, head and bookmark) | 73 | G3, checkpoint selection (RTDB §4.3 "Select") |
| `trim_with_checkpoint` (= `trim_with_bookmark`), `mark_replay` | 4, 3 | checkpoint base location (RTDB §4.3) |
| `confirm_writer_head` | 6 | linearizable read admitted by the writer (RTDB §4.5, line 777) |
| `published_prefix` | 5 | cold-writer recovery head |
| `verified_writer_epoch` | 17 | handoff fence checked against the *authenticated* chain (`db/src/multi.rs:602`) |
| `cut`, `inclusion`, `archive`, `same_prefix`, `agrees_with`, `independent_of` | 16–36 each | G5, G6 (RTDB §4.11 S1–S3) |
| `survivors`, `salvage_read`, `salvage_archive` | 131, 4, 6 | G1 (declared loss), G6 (RTDB §4.8) |
| `append_timed_original`, `prove_timed_original`, `timed_original_capacity` | 7, 2, 11 | G5 (RTDB §4.9) |
| `sample_clock` | 5 | lease clock agreement (RTDB §4.2, line 511) and the activation grant expiry (`server/src/multi/activation/clock.rs`) |
| `close`, `close_at` | 1 for `close_at` (`server/src/multi/activation/recovery.rs:1275`) | lossless source cut "permanently closes the predecessor" (RTDB line 503) |
| `open_keyed`, `namespace_genesis`, `StreamKey` | 10, 17, 23 | activation shard addressing (RTDB §4.6 "Bootstrap") |
| `verified_failure_domains` | 1 (`db/src/journal.rs:229`) | "replicated replay requires signed journal placement" |
| `verified_ensemble` | 1 (`server/.../recovery_lag.rs:52`) | a recovery-lag report |
| `release_finished_writer` | 1 (`db/src/multi.rs:1708`) | client resource cleanup after `WriterRelease` |
| `History::consistency` | **0** | none |
| `SealPolicy`, `with_seal_policy` | **0** | none |
| Verifier `Checkpoint` (pinned mid-chain digest, spec §4.9 / D4) | **0** | none |

---

## 1. The unified list: K1–K12

Unless a guarantee says otherwise, it assumes the trust model of
`target-journal.md` §1:
- keepers are crash-fault;
- writers and the repairer are authenticated clients that follow the protocol;
- an attacker steals fewer than a majority of the keys of any ensemble that governs a
  link or head;
- the network is asynchronous for safety and partially synchronous for liveness.

I write `n = 2f + 1` for the ensemble size, which is 3 today (`Ensemble = Member × 3`,
spec §4.3). Section 5.4 covers the size decision.

### Safety: the replicated sequence

**K1. One immutable sequence per stream.** (safety)
- For each stream, every keeper's committed record sequence is a prefix of one sequence.
- That sequence is contiguous from LSN 1.
- A committed position is never rewritten, reused or rewound, including across
  reconfigurations, writer changes, keeper crashes and any number of partitions.
- Authority links (genesis, seal, reconfigure, close, delete) form a second sequence
  inside the same total order. Links take no LSN.

Assumptions: crash-fault keepers, with any number of crashes. K1 holds even when every
keeper of a majority is lost; the stream then stops, as K9 says.

- *Forced by:* G3 (RTDB §4.5 "Exactness", line 773: "any page's record at `x` is the committed record"); I2/I3 (RTDB §4.7); A1 (RTDB §2.2) for links without an LSN; and RTDB's single regression check, `rtdb/journal-regressed` (RTDB §4.8 "Detection", line 1019).
- *Replaces:* J1, C1, I2, I3, the "positions never reused" row of spec §4.12, and Lemma 1 of the no-fork theorem.

**K2. An acknowledgement means quorum durability in distinct failure domains.** (safety)
- If `append` returns `Ok(last)`, every record `≤ last` is committed (K1).
- Every such record is already durable (fsync'd) on a majority of its governing ensemble.
- Those majority members sit in pairwise distinct failure domains.
- An admitted joiner holds the full history before its `Reconfigure` link takes effect,
  so the record keeps a majority of durable copies across every membership change.

Consequences:
- Losing any minority of keepers, or any single zone, loses no acknowledged record.
- A reply is durable before it is sent.

Premises: filesystem sync semantics qualified per deployment (spec §15.1), and zone
labels that tell the truth (operator-attested, set at `Enroll`, spec §4.1).

- *Forced by:* G1 (RTDB §4.8 failure ladder, line 933: "Lossless through any single-zone loss"); the RTDB code that today *asks* for this (`require_protected_journal` → `verified_failure_domains`, `db/src/journal.rs:229`).
- *Replaces:* J5, C4, the "two durable copies in different zones" sentence of spec §10.1 (line 1240), `preserves_failure_domains`, and the consumer-side `verified_failure_domains` check (see §3).

**K3. Exclusive writer epochs (fencing).** (safety)
- Suppose `seal(s, e)` returns `h` to proposer `p`. Then:
  - `h` is at least every LSN acknowledged before the call;
  - after the call, no epoch `< e`, and no proposer other than `p` at `e`, commits a
    record, a trim or a link on `s`.
- `Fenced { current }` is a *definite* outcome: the refused append is not committed and
  never will be.

- *Forced by:* G2 and G6 (RTDB §4.2 W1, the takeover steps 3–5 at line 490; the activation change "seal, require sealed head unchanged, append at `h+1`", RTDB §4.6); A7 (seal identity).
- *Replaces:* J2, J3 (an internal lemma of K3), C5, C6, D10's safety half.

**K4. Conditional prefix append with idempotent retry.** (safety)
- `append(s, e, at, rs)` can commit only if `at = head + 1` under the sealed epoch `e`.
- Every outcome is one of:
  - `Ok`: all of `rs` committed;
  - a **definite refusal** (`Fenced`, `Conflict`, `TooLarge`, `Full`, `Trimmed`): none of
    `rs` committed;
  - `Unavailable`: some prefix of `rs`, possibly empty or all of it, committed.
- An identical retry at the same `at` completes the batch and returns the original
  `last`.
- A different payload at a committed position returns `Conflict`.

- *Forced by:* A3 (RTDB §2.2 and §4.2: one `append` per group, prefix on `Unavailable`); G4; the conditional-append serialization of activation (A1'/A2', RTDB line 890) and of root bindings (RTDB §3 "Binding protocol").
- *Replaces:* spec §6.1 outcomes, D7, the "append is conditional" clause of §10.1.

**K5. A linearizable view and confirmed writer authority.** (safety)
- `head(s)` returns a value that existed during the call and that covers every
  acknowledgement completed before the call. The view it returns also carries the
  retained floor (see §3, item 7).
- `confirm(s, e)` succeeds only if `e` was the sealed epoch of the calling proposer at
  some instant during the call. This is today's `confirm_writer_head`.

- *Forced by:* G3 (RTDB §4.5: "A linearizable read admitted by the writer confirms its sealed epoch on a fresh quorum", line 777); activation reads the head record as the state (RTDB §4.6).
- *Replaces:* J4, Study 29, `observed_head`, `published_prefix` and `confirm_writer_head`, which become two calls.

**K6. Writer-only, monotone retention.** (safety)
- Only the sealed writer can advance the floor, through `trim(s, e, t)`, with
  `t ≤ head`.
- The floor never decreases.
- A record at or above the floor stays readable until delete.
- Leaves and links are never trimmed, so K8 proofs outlive every trim.

- *Forced by:* RTDB T0 (only the sealed writer trims, §4.4); C1 and T1 (trim only behind a durable checkpoint); G1 ("held never trimmed" is RTDB's T2, which is enforced in RTDB and relies only on K6's writer-only rule); I4 (signed leaves outlive trims).
- *Replaces:* the trim parts of J1, R2, and the retention scenario of Study 119.

**K7. Identity lifecycle: create once, close, delete.** (safety)
- `StreamId = H(genesis)`.
- `create(genesis)` is idempotent.
- A stream that has a terminal link refuses every record and floor change after that
  link:
  - `Close(head, floor)`: records and proofs stay readable;
  - `Delete(at)`: records are reclaimed, and the chain is kept as a tombstone.
- `create` of a deleted genesis returns `Deleted` forever.

Premise: SHA-256 collision resistance at 128 bits (D1).

- *Forced by:* A5 and A9 (RTDB §2.2); I1 (RTDB §4.7); abandon-by-create-and-delete "so its ID stays taken" (RTDB §4.4 "Abandon"); the lossless source cut "permanently closes the predecessor stream … rejects every later append" (RTDB line 503).
- *Replaces:* the identity rows of spec §4.12, D1, D12, D13, and `Close` semantics now stated only in prose in spec §4.3.

### Safety: authentication

**K8. Third-party-verifiable, fork-free history.** (safety, adversarial)
- Under the key-theft bound, any two cuts of stream `s` that verify under anchor `A`
  are prefix-consistent.
- A verified inclusion proves that the payload digest is the committed record at `at`,
  written by the epoch the chain assigns to `at`.
- A verified chain proves the stream's current sealed epoch and ensemble.
- Verification needs only `(A, s)`, never a value the proof itself carries.
- Proofs stay valid across trims, reconfigurations, writer changes and key rotation.

- *Forced by:* A6 and RTDB §4.11 S1–S3; G5 (settlement verifies the funded authorization under two independent anchors, RTDB §4.9 "Settlement uses the same proof"); G6 (lineage floors, portable backups, salvage archives); RTDB-side checks (`verified_writer_epoch` in the handoff fence, `db/src/multi.rs:602`); binding proofs (RTDB §3 "Application root bootstrap"); custody hold attestation (RTDB §4.4 step 2).
- *Replaces:* C3, the no-fork theorem (spec §4.8 as a whole), the authenticated rows of spec §4.12, D3, D8, and the "independent anchors" clause of A6.

### Loss beyond a quorum

**K9. Fail closed on majority loss, with verifiable salvage.** (safety, plus a bounded-loss statement)
- If a majority of a stream's governing ensemble is lost, then:
  - no operation changes the stream again;
  - there is no minority recovery (K1 holds).
- Every survivor can serve, with no quorum, all of the following:
  - its newest durably stored certified cut `S_k`;
  - its records in `[floor_k, S_k]`;
  - an archive through `S_k` that verifies offline under K8.
- The declared loss is exactly the suffix above `max_k S_k`.

The honest bound:
- `S_k` covers every commit before the last certificate that reached keeper `k`
  (spec §4.4 "Piggyback", D6).
- It is **not** bounded by `certify_interval` when the survivor lagged behind the writer.
  The current text overstates this; see §4, item U1.

- *Forced by:* A8; G1 ("the loss is always declared"); G6 (RTDB §4.8 R1–R5).
- *Replaces:* A8, spec §9, D6 (as a parameter of K9), H9.

### Liveness

**K10. Progress with a live majority, and repair without fencing.** (liveness, under partial synchrony)

Assume the governing ensemble has a majority that is correct and reachable from a correct
client. This includes every ensemble named by an uncommitted link the client must
adopt. Then:
- (a) `seal` by a client that faces no contention terminates. So do `append`, `head`,
  `trim` and `read` (with A2 fallback) by the sealed writer.
- (b) A live writer that loses a member restores `n` members within
  `lane_timeout + catch-up`, if the roster has a spare in a domain that keeps K2's
  distinctness. Otherwise it reports `Degraded`.
- (c) A live writer's own reconfiguration never fences it (A7).
- (d) A stream whose majority reports it idle for `idle_after` is repaired by the
  repairer. The repairer fences the writer at most once per move (D10).

The journal has **no writer-replacement timeout**. Who writes next is the consumer's
lease rule.

- *Forced by:* G7 depends on G2 being live: RTDB re-takes after one `Fenced` (RTDB §4.2 Failures and §4.10); the Logkeeper side of RTDB's failure ladder (RTDB §4.8).
- *Replaces:* A2, A7, D5, D9, D10.
- *Status:* **no liveness statement is proved anywhere today.** `formal-inventory.md` lists only safety properties, and "Not covered" names the `Writer::reconfigure` and repairer control flow.

### Time

**K11. Deadline durability attestation (timed originals).** (safety, under a clock premise)
- A timed record at position `p` with cutoff `T` becomes committed only if its
  evidence shows that the record was durable on its staging quorum strictly before `T`.
- The evidence uses the attested clocks of the staging members.
- The record's leaf binds `quorum_sync_upper < T` and the evidence digest, so K8's
  inclusion proves it.
- A staged original never becomes visible without timely evidence.

Premise: each attesting staging member's clock error is within its declared bound.
Today both staging members must be correct (spec §6.3: the evidence names two staging
members), not merely a majority. This is under-specified; see §4, item U4.

- *Forced by:* A4 and G5 (RTDB §4.9: "staged at exactly `c + 1` with keeper-signed durability bounds before the cutoff", and settlement by a third party).
- *Replaces:* spec §6.3, D11.
- This is the only guarantee about time inside the journal. Section 5.2 explains why it
  stays and why `sample_clock` leaves.

### Access

**K12. Authenticated principals.** (safety)
- Only identities in a keeper's `writers` can mutate.
- Identities in `clients` can only read, check the head or obtain proofs.
- No mutating message carries a claimed identity; the transport supplies it.
- A keeper never redirects a client to unverified authority.

- *Forced by:* the RTDB attester "holds only reader credentials" (RTDB §4.4 step 2); read-only openers of the root (RTDB §3); RTDB §4.4 "Trust change", which explicitly accepts that every writer identity may also `delete`.
- *Replaces:* the authorization paragraph of spec §10.1 and §7 "Check and the proof reads need client authorization".
- Delete authority is an OWNER DECISION (O5).

### 1.1 Where each RTDB need lands

| RTDB | K |
| --- | --- |
| G1 | K2, K6, K9 |
| G2 | K3, K5 (confirm), K10 (c, d) |
| G3 | K1, K5 |
| G4 | K4 |
| G5 | K8, K11 |
| G6 | K1, K3 (`h` covers acks), K8, K9 |
| G7 | K3/K4 definite-versus-unknown outcomes, K8 (`InvalidProof`), K9 |
| A1–A9 | A1→K1; A2→K10; A3→K4; A4→K11; A5, A9→K7; A6→K8; A7→K3, K10; A8→K9 |
| H1–H9 | Test harness, not guarantees. Each harness item is tooling to *exercise* a K (H3→K10, H4→K11, H5→K8, H9→K9). |

### 1.2 Crosswalk from existing IDs

| Existing | Goes to |
| --- | --- |
| J1 | K1 (sequence), K6 (trim) |
| J2 | K3 |
| J3 | Internal lemma of K3 (the ranking is prefix order). Not a consumer guarantee. |
| J4 | K5 |
| J5 | K2 |
| J6 (byte round trip) | Implementation obligation under K2. It is a storage refinement, not a guarantee. |
| C1 | K1 |
| C2 (two-majority `Reconfigure`) | Internal lemma of K1 and K2 |
| C3 | K8 |
| C4 | K2 |
| C5, C6 | K3 |
| R1, R2 | Evidence, not guarantees |
| Spec §1 trust model | The assumptions block above |
| Spec §4.12 table | K1, K7, K8 |
| RTDB A1–A8, H1–H9 | §1.1 |
| RTDB I1–I4 | I1→K7, I2/I3→K1, I4→K6 + K8 |

Twelve guarantees remain. Four of them (K1, K2, K3, K8) carry the weight. K4–K7 are
narrow operation laws over the same sequence. K9 and K10 cover the failure envelope, K11
covers time and K12 covers access.

---

## 2. The kernel these imply (a pointer for step 1)

Every K above is a law about **one replicated, fenced entry sequence** together with
**signatures over its committed prefix**:
- agreement on entries, where an entry is a run of records, a timed record or a link
  (K1, K3, K4);
- a commit rule with durability and distinct domains (K2), and membership change by a
  link with admission (K2, K10);
- terminal links (K7) and a monotone floor (K6);
- a keeper rule to sign only committed statements, which makes K8 follow from K1 plus
  the key-theft bound;
- a deadline predicate on one entry kind (K11).

Everything else in §3 is either a client library over these primitives or a consumer
concern.

---

## 3. Mechanisms with no forcing consumer need

Each item gives the evidence, then the proposal.

1. **`History::consistency`.**
   - RTDB has **0** call sites. RTDB compares cuts with the pure `same_prefix` and
     `agrees_with`.
   - Proposal: **delete** the trait method and its keeper/writer path. Keep the pure
     RFC 6962 consistency verifier only if `same_prefix` uses it.
2. **`SealPolicy` (writer and keeper traits, `src/stream/writer/mod.rs:65`,
   `src/stream/keeper/mod.rs:70`).**
   - "No policy ships" (spec §10.1). RTDB has 0 uses.
   - RTDB owns takeover policy (RTDB §4.2).
   - Proposal: **delete**.
3. **Pinned verifier checkpoints as a consumer artifact (spec §4.9, D4).**
   - RTDB pins none.
   - Proposal: keep the verifier's cache as an internal optimization. **Delete** the
     portable checkpoint digest format and its domain string from the contract surface.
4. **`StreamReplacement.lean`, the TLA `replacement` scenario and the trace checker's
   `Replace` rows.**
   - `formal-inventory.md` "Not covered" says they model a request the shipped journal
     no longer has.
   - Proposal: **delete**. K2/K10 are modeled by `StreamReconfiguration` and the
     `reconfigure`/`takeover` scenarios.
5. **Opening namespaces: `open_keyed`, `namespace_genesis`, `StreamKey`,
   `split_opening_namespace`, and the `Opening*` types in `journal-history`
   (`src/stream/writer/opening.rs`).**
   - This is a name-to-stream directory with freeze and split. It is a consumer
     concern: RTDB already has a second directory for the same need, root-stream
     record-then-create bindings (RTDB §3).
   - It composes only K4 (conditional append), K7 (idempotent `create`) and K8
     (inclusion as the genesis witness).
   - Proposal: **move out** to a client-side `journal-directory` crate with no keeper
     code, or into RTDB activation itself.
   - Keepers treat a keyed genesis as opaque bytes.
   - OWNER DECISION O6 decides whether RTDB should unify both directories.
6. **Checkpoint bookmark: `trim_with_bookmark`, `mark_replay`, and the `bookmark` field
   of `observed_head`.**
   - This is consumer metadata stored with the floor: "Consumers decide what the record
     means" (spec §10.3).
   - RTDB needs to find its newest checkpoint announcement in O(1) (RTDB §4.3 "Select").
   - RTDB can do that itself: every record envelope carries `checkpoint_at`, so reading
     the head record locates the base. The selection rule C2 stays a pure function of
     committed history.
   - Proposal: **move out** to RTDB's record envelope. Delete the bookmark from the
     keeper state, the WAL and the `Sync` rules.
   - OWNER DECISION O4.
7. **Five head-like reads: `head`, `observed_head`, `published_prefix`,
   `confirm_writer_head`, and `Page.head`.**
   - Proposal: **collapse** them to K5's two calls. `head(s) -> View { floor, head }`
     is linearizable, and `confirm(s, e)` checks writer authority.
   - `published_prefix`'s "cold-writer recovery" use is `head` followed by `seal`.
8. **Receiver-certificate fields in the keeper's `clock` mount: `cell`, `rtdb_image`,
   `service_scope`, `deployment`, `source` (`src/stream/transport/timed_original.rs:25–38`,
   `timed_original/clock.rs:93–96`).**
   - These are RTDB deployment concepts inside the keeper, which contradicts spec
     line 21 ("the journal knows nothing about its consumer").
   - Proposal: **move out** to RTDB. The keeper binds an opaque
     `receiver_certificate_sha256` into the leaf (it already does, in `ledger.rs:827`),
     and RTDB checks what that digest certifies.
9. **`sample_clock` / `QuorumClock` (spec §6.4).**
   - It writes nothing and touches no stream state. It is a time oracle signed by
     ensemble members' attestation keys.
   - RTDB uses it for its *own* lease and grant rules (RTDB §4.2 "Clock agreement"; the
     activation `GrantExpiry` in `activation/clock.rs`).
   - Proposal: **move out of the kernel** into a co-hosted *attested clock* service.
     It can be the same binary, but it would be a separate module with its own spec and
     proof obligations, and it reuses the roster's attestation keys.
   - OWNER DECISION O3.
10. **`verified_failure_domains` / `verified_ensemble` on the consumer surface.**
    - With K2 as a journal invariant, RTDB has nothing to check.
    - `verified_ensemble` also contradicts "RTDB never names keepers" (RTDB §4.11,
      line 1160).
    - Proposal: **delete** both from the consumer API. A non-distinct placement becomes
      a reported `Degraded` state, which RTDB can observe as a K10 status if it ever
      needs to.
11. **Per-keeper `stream_quota_bytes`, and RTDB's mirrored
    `binding.stream_quota_bytes` "lower bound across all keepers eligible to serve it"
    (RTDB §4.3, line 563).**
    - The quota itself is legitimate resource protection, and `Full` is a definite K4
      refusal.
    - The current design forces the consumer to guess a bound that differs per keeper.
    - Proposal: **move** the quota into the journal chain as a roster-level limit, so
      the writer reads it verifiably. Delete the RTDB binding field.
    - The quota is not a guarantee. It is a parameter of K4's `Full`.
12. **`release_finished_writer`.** It is client-local hygiene and no guarantee. Keep it as
    a client detail outside the kernel spec.
13. **`timed_original_capacity`.** It is a probe derived from the roster and chain. Keep
    it as a client helper and outside the kernel.
14. **Operations: `keeper forget`, `Discard`/departed, scrub and `Restore` of damaged
    frames (spec §5.6 step 7, §15.2).**
    - These implement K2 or reclaim space. They are not guarantees.
    - Keep them as implementation, specified under K2's refinement and outside the kernel
      law list.
15. **The `Close`/`Delete` split.**
    - Keep both links, but state them as **one** kernel law, "terminal link" (K7).
    - `Delete` differs only in permitting reclamation.
    - Today `Close` exists only in prose and in `writer.close/close_at`, with no row in
      `formal-inventory.md`. Proposal: add it to the model rather than delete it, because
      RTDB line 503 forces it.

No mechanism found here is something the journal should keep *against* RTDB's needs.
Everything RTDB calls maps to a K, a client helper, or a move-out above.

---

## 4. RTDB needs that are under-specified

- **U1. The salvage loss bound is overstated.**
  - RTDB G1 (line 1023) and spec §9 say salvage loses "at most the uncertified tail
    (about the last commit window)".
  - The journal only guarantees `S_k` up to the last certificate that reached survivor
    `k`. RTDB itself notes this at line 949: a survivor "may hold a substantially older
    certificate".
  - With `n = 3`, the lone survivor can be the member the writer was committing
    *without*.
  - K9 states the true bound. RTDB's G1 wording should change to "declared, bounded by
    the newest survivor certificate".
  - Strengthening the bound needs a commit rule that keeps the certificate on every
    member. That costs latency, because the writer waits for the slow member. I do not
    recommend it.
- **U2. No liveness guarantee exists for takeover.**
  - RTDB's lease (a 3 s grant, a 2 s Directory lease, RTDB §4.2 Failures) assumes
    `seal` terminates promptly.
  - Nothing states, models or proves K10(a). TLC and Lean prove only safety
    (`formal-inventory.md`).
  - K10 must become a stated property with at least a bounded TLC liveness check under
    fairness.
- **U3. The repairer fence (D10) is nearly vacuous for RTDB, and that should be stated.**
  - An RTDB writer appends `Lease` while idle (spec §11.1, line 1365; RTDB §4.1
    `Lease`).
  - Keeper `idle_ms` counts mutations (spec §5.6 step 3).
  - So with a renewal period far below `idle_after = 60 s`, the repairer never fences a
    lease-holding RTDB writer. Only a parked stream or a writer whose renewals have
    stalled can be fenced.
  - Make this a stated corollary: "a writer that commits at least every `idle_after` is
    never fenced by repair".
- **U4. The timing premise is unstated for third parties.**
  - K11's evidence comes from **two named staging members** (spec §6.3, line 889).
    Settlement soundness therefore needs *both* of their clocks within bound, not a
    majority.
  - `formal-inventory.md` lists only "bounded clock error for timed originals".
  - Decide whether this premise is acceptable. Bijection relies on it.
- **U5. Domain diversity after a zone outage.**
  - With `n = 3` across 3 zones, if a whole zone is lost, every repair must place the
    spare in a zone a survivor already uses (spec §5.3 step 1).
  - `preserves_failure_domains` refuses that today (`writer/authority.rs:390`), so the
    stream stays degraded at 2 copies until the zone returns.
  - That is the correct K2 behaviour, but RTDB is never told how long it lasts. It
    feeds O1.
- **U6. Delete authority.**
  - `delete(stream)` takes no epoch: "A writer without an epoch first seals at
    `promised + 1`" (spec §10.1).
  - So any writer identity can tombstone any stream, a live database included. RTDB
    accepts this (RTDB §4.4 "Trust change"), but it is the single widest blast radius in
    K12. See O5.
- **U7. Quota visibility** (§3, item 11).

---

## 5. Focus topics

### 5.1 Is authentication kernel, or a layer over committed state?

**Logically it is a layer, but it is physically inside the keeper, and that placement is
forced.**
- Every signed statement is a pure function of committed state: heads, links and
  admissions (spec §4.4, rule 4.5.2 "sign only committed facts").
- K8 then follows from K1, the signing rule and the key-theft bound (Lemmas 2–5 of
  spec §4.8). Verification is a pure crate (`history/`) with no I/O.
- So the kernel *model* needs only one extra primitive: `attest(keeper, statement)` is
  enabled only when `statement` holds in that keeper's committed state.

Why the signing cannot move to an external notary that reads committed state:
- **K9 forces signatures during normal operation.** A lone survivor must already hold a
  certificate for the prefix when the quorum dies. Nobody can sign afterwards, because
  no quorum is left to attest a commit. RTDB depends on this (A8, R1–R5).
- **Link certificates are how a client follows reconfiguration safely** (spec §5.5
  "Locate"). The chain is how a keeper refuses unverified redirects.

So the recommendation is:
- the kernel holds `attest`;
- `history/` holds every `verify`, and it is already pure;
- piggyback cadence (D6) is a K9 parameter, not a law.

### 5.2 Timed originals and clocks

- **Timed originals stay (K11).**
  - The fact "durable on a quorum before `T`" describes a commit event. Only the
    keepers witnessed that event, and only their attestation keys can make it
    third-party verifiable.
  - RTDB's writer clock is untrusted to Bijection, so G5 needs the evidence.
  - The minimal form is one entry kind with a deadline predicate on acceptance.
- **`sample_clock` leaves the kernel** (§3, item 9).
  - It concerns RTDB's lease, which is a consumer concern (spec §11.1 "Writer takeover"
    lists leases as consumer-owned).
  - It mutates nothing and needs no agreement.
  - Keeping it inside the journal's guarantee set would put a time oracle in the proof
    obligations of a sequencing kernel.
  - It can stay co-hosted for deployment convenience.
- **Receiver certificates leave the keeper** (§3, item 8).

### 5.3 Failure domains

Domain distinctness is part of **K2**: it is what "acknowledged" means. It is not a
query.
- Zones live in the roster (`Enroll { member, zone }`, spec §4.1) and are trusted as
  operator attestations.
- Genesis placement (spec §4.2 "Placement") and reconfiguration (§5.3) must preserve
  distinctness, or report `Degraded`.
- The consumer API needs no failure-domain call (§3, item 10).

### 5.4 Ensemble size: 3 or 5

The facts:
- A stream that loses a majority is lost (spec §1 item 8).
- With `n = 3`:
  - two keeper failures inside one repair window lose the stream;
  - after a full zone outage, every 3-member stream stays at 2 copies until the zone
    returns (U5);
  - certificates need 2 signers, so stealing 2 keys forges history.
- With `n = 5` over 3 zones, laid out 2-2-1:
  - any 2 keeper failures are survivable;
  - a zone outage leaves 3 of 5, which is still a quorum;
  - certificates need 3 signers.
- The costs of `n = 5`: one more copy on the commit path, a write quorum of 3, more
  bytes, and a larger seal fan-out.

What RTDB requires is only G1 "single-zone loss is lossless, beyond that declared", and
`n = 3` meets the letter of that.

The streams differ in blast radius, though:
- the journal stream governs the roster for *all* streams;
- the RTDB root and activation control streams are never trimmed, and losing their
  quorum stops serving for every database after `HOLDER_WINDOW` (RTDB §4.6 Failures).

Recommendation: make the kernel **generic in `n = 2f + 1`** (O1). The Lean and Verus laws
are then stated over majorities, not over 3. Deploy `n = 5` for the journal stream and
the RTDB root and control streams, and `n = 3` for application streams.

### 5.5 Liveness of takeover: the writer, the repairer and the RTDB lease

There are three actors, and their rules are disjoint:
- **The RTDB lease** decides *who* should write next. It is consumer-owned (RTDB §4.2
  S07).
- **The live writer** repairs its own streams without fencing (K10 b, c).
- **The repairer** repairs only streams a majority reports idle, and fences at most once
  per move (K10 d).

The journal's only takeover duty is K10(a): an uncontended `seal` terminates with a live
majority. With U3 as a stated corollary, the repairer and the lease never race in
practice. A dueling-seal livelock between two RTDB candidates is excluded by RTDB's
`competing_seal` rule (RTDB §4.2: "stays a follower until that competitor's lease
lapses"), not by the journal. The kernel must not take on a lease, as D10 says.

---

## 6. Owner decisions

- **O1. Ensemble size.**
  - Options:
    - (a) fixed 3, as today;
    - (b) fixed 5;
    - (c) generic `n = 2f + 1` per genesis: 5 for the journal stream and the RTDB
      root/control streams, 3 for application streams.
  - **Recommend (c).** It gives the strongest guarantee where the blast radius is
    largest, and it states the kernel laws over majorities.
  - It changes a product guarantee: K2 and K8's thresholds become `f + 1`.
- **O2. Restate RTDB G1's salvage bound (U1).**
  - Options:
    - (a) restate it as "declared, bounded by the newest survivor certificate";
    - (b) strengthen the journal so every member holds the newest certificate, at the
      cost of commit latency.
  - **Recommend (a).**
- **O3. `sample_clock` out of the kernel.**
  - Options:
    - (a) keep it in the journal's guarantee set;
    - (b) move it to a co-hosted attested-clock service with its own spec.
  - **Recommend (b).** K11 stays in the kernel.
- **O4. The checkpoint bookmark.**
  - Options:
    - (a) keep it as keeper state;
    - (b) move it to RTDB's record envelope (`checkpoint_at` in each record).
  - **Recommend (b).** It removes consumer metadata from the keeper's WAL and `Sync`
    rules.
  - It changes the RTDB contract row `trim_with_bookmark` (RTDB §2.1).
- **O5. Delete authority (U6).**
  - Options:
    - (a) any writer identity, as today;
    - (b) `delete(s, e)` requires the sealed epoch, like `trim`;
    - (c) per-stream deleters named in the genesis.
  - **Recommend (b)** as the minimal sharpening. It does not stop a hostile writer,
    which the trust model excludes, but it removes the epoch-free path. (c) would add
    principals, which RTDB §0 excludes.
- **O6. One directory mechanism.**
  - Move opening namespaces out of Logkeeper (§3, item 5), and have RTDB either keep
    them as a client crate or fold activation addressing into root-stream bindings.
  - **Recommend:** move out now. RTDB decides whether to merge.
- **O7. K11 premise (U4).** Accept "both staging members' clocks are within bound" as the
  stated premise, or require evidence from a majority. **Recommend:** state the premise
  now. Revisit only if Bijection's threat model requires more.
- **O8. Add K10 (liveness) to the proof obligations.** **Recommend yes.** It is the one
  consumer-forced guarantee with no model today.
