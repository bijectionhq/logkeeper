# Step 0: the guarantee list (minimalist lens)

2026-12-02. Draft by the minimalist designer. Snapshot: `origin/main` `521ad12d`.

This draft has one job: replace the overlapping lists with **one** list of guarantees. Each
guarantee must be forced by a consumer need. Every mechanism that no guarantee forces is
then marked for deletion or for moving out.

Sources read:
- `verification/target-journal.md` (sections 1–11, 15.2, 16–18);
- `verification/writer-driven-endgame.md` (section 1, keyed opening in 4.3);
- `verification/formal-inventory.md` (J1–J6, C1–C6, R1–R2, premises);
- `contract/src/lib.rs`;
- `src/stream/writer/authority.rs` (`verified_failure_domains`);
- RTDB `origin/main:dev/doc/rtdb-multi-writer-driven.md` (sections 0–4.11, 4.14, 5), cited below as **RTDB §x**;
- RTDB call sites `rust/crates/db/src/journal.rs:224-231` and `rust/crates/journal-logkeeper/src/history.rs:369-377`.

Sources are cited as paths and section numbers.

---

## 0. What the existing lists are, and why they collapse

| List | Kind | Problem |
| --- | --- | --- |
| J1–J6, C1–C6 (`formal-inventory.md`) | Proof targets | They mix consumer guarantees (J1, J2, J4) with implementation obligations (J5 "reply durable before sent", J6 WAL bytes) and proof lemmas (J3 rank order, C2 two-majority rule, C5 stale seal, C6 `Fenced` report). Only some of them are guarantees. |
| RTDB A1–A9 (RTDB §2.2) | Consumer requirements | Some are API shape, not guarantees: A1 "links take no LSN" and A9 "client-computable IDs" are contract properties. A4 (timed originals) is a consumer feature built into the journal. |
| RTDB G1–G7 (RTDB §5) | RTDB's own guarantees | They are the end goals. Each journal guarantee below must trace to one of them. |
| RTDB I1–I4 (RTDB §4.7), W1–W5 (§4.2), S1–S3 (§4.11) | RTDB invariants over journal facts | They restate J1, J2 and the no-fork theorem from the consumer's side. |
| H1–H9 (spec §13) | Test harness API | These are a testing surface, not guarantees. They stay outside the kernel. |
| Trust model (spec §1) | Assumptions | It is sound, but it also carries clock and attestation premises that exist only for timed originals (`formal-inventory.md`, "Premises"). |

The consumer's end goals are RTDB G1–G7: acknowledged writes survive, one writer, exact
reads, retry returns the original, funded call at most once, exact recovery, fail closed.
Every guarantee below states which of them forces it.

---

## 1. Unified assumptions (one fault and trust model)

- **F1. Keepers are crash-fault.** They follow the protocol and may crash, restart or lose
  their disk. A lost disk means a new identity. Storage meets the qualified sync premises
  (spec §15.1). A damaged WAL body costs one stream on one keeper (§15.2), and this counts as
  that member crashing for that stream.
- **F2. Writers and the repairer are authenticated clients that follow the protocol.** The
  transport authenticates identity (mTLS). They may crash at any point, run concurrently,
  and be stale.
- **F3. Key theft is bounded.** An adversary may steal keys. For every ensemble that governs a
  link or a head, it holds fewer than a majority of that ensemble's history keys, counting
  keys taken after a member left. It can tamper with transport, archives and storage.
- **F4. Cryptography.** SHA-256 is collision-resistant, including at the 128-bit truncation
  used for `StreamId` (spec §17 D1). Ed25519 is unforgeable.
- **F5. Failure domains.** The members of an ensemble sit in distinct, independently failing
  domains (zones).
- **F6. Liveness only:** partial synchrony, meaning messages between live parties eventually
  arrive within a bound.

**Removed from the kernel's assumptions:** bounded clock error, attestation keys, receiver
certificates, and Tokio fairness. Section 4 moves the clock premise out with timed
originals. Tokio fairness is a premise of the implementation, not of the kernel.

---

## 2. The guarantee list (12)

In this section:
- "Governing ensemble" means the ensemble named by the last link at or before a position
  (spec §3.1, §4.3).
- "Majority" means a majority of an ensemble of size N, where N is odd. The laws do not
  depend on N; section 5, OD-2, discusses the choice of N.

### Safety

**K1. One history.**
For each stream:
- the committed entry sequence (records and authority links) has at most one entry at each
  position;
- committed records are contiguous from the floor and never change;
- a committed position is never rewound or reused;
- no operation recovers a stream from a minority.

- Holds under: F1 and F2, with any number of crashes, any message loss or reordering, and any
  concurrency of proposers.
- Forced by: RTDB G3 and G6. RTDB I2 and I3 (§4.7): "positions are never rewound". RTDB's
  single fail-closed check, `rtdb/journal-regressed` (§4.8). Activation's "the head record is
  the state" (§4.6, A1'–A3').
- Replaces: J1, C1, I2, I3, and contract "committed records are contiguous and immutable"
  (spec §10.1). J3 (rank is prefix order) becomes a lemma under K1.

**K2. Fencing.**
- Sealing epoch `e` returns a head `h` that covers every append acknowledged before the seal
  began.
- After the seal returns, no append under an epoch below `e` commits.
- No append under epoch `e` by any proposal other than the sealing one commits.
- An append or trim commits only under an epoch sealed by its caller.

- Holds under: F1 and F2.
- Forced by: RTDB G2 and G1, in particular W1, takeover steps 4–5 (§4.2) and the activation
  compare-and-append (`seal` then `append(h+1)`, §4.6 A2'). Also "restarted process at the
  same epoch: `Fenced`" (§4.2 failures, A7).
- Replaces: J2, C5, the identity half of A7, and contract `seal` (spec §10.1).

**K3. Exact append outcome.**
`append(at, records)` has exactly one of three outcomes:
1. `Ok(last)`: all n records are committed at `at..at+n-1`.
2. A definite error: none of them is committed. `Fenced` is reported only when no keeper can
   hold the append.
3. `Unavailable`: some prefix, possibly empty and possibly the whole batch, is committed.

An identical retry at the same `at` completes the batch. A different record at an
overlapping committed position returns `Conflict`.

- Holds under: F1 and F2.
- Forced by: RTDB G4 and G7, group commit and `begin_write_recovery` (§4.2), and "nothing
  acknowledged without the journal's acknowledgement" (§4.2, G7).
- Replaces: A3, C6, J2's "seals cover acknowledged appends" half, and spec §6.1.

**K4. Linearizable observation.**
- `head()` returns a committed head that existed during the call and covers every append
  acknowledged before the call began.
- In the same quorum round it reports the retained floor and the highest promised epoch.
  A writer can therefore confirm in one call that it still holds its epoch, which is a read
  index without leases.

- Holds under: F1 and F2.
- Forced by: RTDB G3 (§4.5 "linearizable read admitted by the writer confirms its sealed
  epoch on a fresh quorum", and activation read §4.6), and the takeover read in §4.2 step 2.
- Replaces: J4, `head`, `Writer::confirm_writer_head`, `Writer::observed_head` (spec §10.3),
  and the "published recovery index" in spec §7. These become one observation that returns
  `{head, floor, promised}`.

**K5. Durability across a single failure domain.**
- An acknowledged record is durable on a majority of its governing ensemble, and those
  members are in distinct failure domains.
- It survives the loss of any minority of that ensemble, including a whole domain.
- A reconfiguration admits a member only after that member holds every committed entry through
  the change. Every committed record therefore keeps at least a majority of copies in the new
  ensemble.
- Distinct domains are a property of the verified authority. Both the genesis and every
  `Reconfigure` must name members whose roster zones are pairwise distinct. A keeper refuses,
  and a verifier rejects, a link that breaks this rule.

- Holds under: F1 and F5. "Loss" here means the loss of fewer than a majority of the members
  of any governing ensemble before a reconfiguration completes.
- Forced by: RTDB G1, "lossless through any single-zone loss" (§4.8 G1, §10.1 contract
  note). RTDB `require_protected_journal` asks for exactly this
  (`rust/crates/db/src/journal.rs:224-231`, "Replicated replay requires signed journal
  placement").
- Replaces: C2 and C4, J5 and J6 as implementation obligations under K5, and the
  `verified_failure_domains` API (`src/stream/writer/authority.rs`). See section 3.

**K6. Retention.**
- The floor never decreases.
- Only the sealed writer moves the floor (K2).
- The floor never passes `head + 1`.
- A read below a floor it observed returns `Trimmed`.
- Trimming never removes authentication data: the authority links and the record leaves
  (digests) outlive the records they cover.

- Holds under: F1 and F2.
- Forced by: RTDB §4.3 (checkpoint replay budget, `through == floor - 1`), §4.4 (trim rules
  T0–T3, "Released?" is decided by reading the floor alone), and RTDB I4 (§4.7: "every
  committed record has a signed leaf that outlives trims").
- Replaces: contract `trim`, the retention part of R2, and spec §3.1 "Trim discards records
  only".

**K7. Termination.**
- A stream can be ended by a terminal link that fixes its final size `s`.
- After an `End` link commits, no record is ever committed above `s` and no epoch can extend
  the stream.
- `create` with the same genesis returns `Ended` forever.
- Retention after the end follows K6, so "deleted" means ended with floor `s + 1`.

- Holds under: F1 and F2.
- Forced by: RTDB W5 and the independent-custody move ("source quorum certifies the final
  readable cut and rejects every later append", §4.2; history.rs `close`, which is called).
  Also abandoned candidates: "created and deleted, so its ID stays taken (I1) and a
  straggling installer cannot revive it" (§4.4 Abandon).
- Replaces: `Close`, `Delete`, tombstones, D12, and "A deleted ID is never recreated" (spec
  §4.12). See OD-4.

**K8. Unique identity.**
- `StreamId = H(genesis)` names at most one history.
- `create(genesis)` is idempotent.
- An ID is never reused.
- A client computes the ID before any I/O.

- Holds under: F4. Uniqueness holds against an authorized creator, who controls both streams
  and so gains nothing from a collision (D1).
- Forced by: RTDB I1 and A5 (§3 "record then create"), and A9 (no orphans, no reclamation
  timer).
- Replaces: A5, A9, I1, D1, D13, and spec §4.2 and §4.12 rows 1–2.

**K9. No fork, verifiable by anyone holding the anchor.**
- Any two cuts of stream S that verify under anchor A are prefix-consistent.
- A verified inclusion proves that the record with that digest is committed at that
  position.
- A verified cut under link `k` cannot exceed the size at which link `k`'s ensemble lost
  authority.
- A verifier needs only the anchor and the stream ID.

- Holds under: F1, F3 and F4. This is the one guarantee that survives tampering with
  archives, transport and storage.
- Forced by: RTDB A6 and S1–S3 (§4.11), settlement across independent anchors (G5,
  `verify_settlement`), lineage cuts, portable backups and attestation (§4.4, §4.8), and G6
  "every installed cut verifies against the source anchor".
- Replaces: C3, the verifier side of C1, A6, I4, the no-fork theorem (spec §4.8), and spec
  §4.12 row 3.

**K10. Survivor salvage.**
- After the loss of a majority, each surviving member serves, with no quorum:
  - a verifiable cut;
  - its retained records and leaves through that cut;
  - the authority.
- The cut covers every record whose head certificate reached that member. For a member in
  contact with the writer, that is every commit up to about one `certify_interval` plus one
  commit before the loss.
- Nothing above a certified size is ever served as committed.

- Holds under: F1, F3 and F4 for the cut. The coverage bound needs F6 up to the moment of
  loss.
- Forced by: RTDB A8 and §4.8 (`LossPolicy::AcceptUnknownTail`, R1–R5, `survivors`,
  `salvage_read`, `salvage_archive`), and G1 "beyond that, declared".
- Replaces: A8, H9, D6, and spec §9.

### Liveness

**K11. Progress without the journal choosing writers.**
- With a reachable majority of the governing ensemble and one active proposer, `seal`,
  `append`, `head` and `trim` complete.
- `read` completes from any one member that holds the range, with fallback (A2).
- The journal has **no writer-replacement timer**. Who writes, and when a takeover happens,
  belongs to the consumer.

- Holds under: F6 and K5's loss bound.
- Forced by: RTDB A2 (§4.5 `read_through`), G7 "quorum loss stops writes", and "Logkeeper has
  no writer-replacement timeout. RTDB's lease policy alone owns takeover" (§4.2, A7).
- Replaces: A2, the liveness half of A7, and D5's "a writer-replacement timeout is RTDB's
  policy".

**K12. Redundancy restoration, with at most one fence per move.**
- Suppose a member is lost and the roster has a spare in a domain that keeps K5. Then:
  - a live writer restores a full ensemble within `lane_timeout` plus copy time, with no
    fence and no new epoch;
  - an idle stream, judged idle by a majority for at least `idle_after`, is restored by the
    repairer within `idle_after` plus copy time.
- The repairer fences a live writer at most once per move, and only a writer that was quiet
  for at least `idle_after`.

- Holds under: F6, with one repairer.
- Forced by: RTDB G1 for parked databases, which have no writer and no lease ("Parked
  databases need none", spec §11.1 and RTDB §4.10 "Moves"). Also A7 "at most one fence per
  move" and D10.
- Replaces: the fence part of A7, D5, D9, D10, and spec §5.2–5.6. Status today: no Verus
  proof of `Writer::reconfigure` or the repairer (`formal-inventory.md`, "Not covered").
  This is the least-proved guarantee.

---

## 3. Mechanisms that no guarantee forces: delete or move out

The verdicts are: **Delete** (no forcing need), **Move out** (a consumer concern or a layer,
with its destination), **Fold** (merged into an existing primitive), and **Keep (layer)**
(stays, but as a pure function outside the kernel).

| Mechanism (where) | Forcing need? | Verdict |
| --- | --- | --- |
| **Timed originals**: `Timed` entry, `StageOriginal`, timed packs and `LKSTAGED` (spec §6.3, §8), `Leaf.timing`, the Reconfigure barrier waiting on timed reservations, keeper-side receiver certificate checks (§6.4). About 1.9k lines in `src/stream/{timed.rs, keeper/timed*, writer/timed.rs}`. | RTDB needs "the effect's bytes were quorum-durable before the cutoff, provably, and an effect without timely evidence never takes effect" (§4.9 G5). That is a statement about **time and a committed cut**, which a layer can make (section 4). The receiver certificate binds stream, cell and engine image, which is RTDB authorization policy that keepers enforce today. | **Move out** (OD-1) to a notary layer over certified cuts. |
| **Quorum clock samples**: `SampleClock`, the `clock` mount and `QuorumClock` (spec §6.4). | RTDB's lease clock agreement (§4.2 "Clock agreement") and activation grant deadlines (§4.6) need signed time bounds from a quorum. Neither is a statement about any stream. | **Move out** (OD-1) to the same notary service. Its key is separate from the history key, as it already is. |
| **Attestation key** in `Member` (spec §4.3) | Exists only for timed originals and clock samples. | **Delete** from the kernel's `Member`. It goes with OD-1. |
| **Keyed opening**: `StreamKey`, `OpeningClaim`, namespace streams, keeper-enforced "single opening decision per key", range freeze and adoption (endgame §4.3; `history/src/opening*`, `writer/opening.rs`, about 1.5k lines; `opening-range/RangeTransfer.tla`) | RTDB needs a stable key mapped to one stream (§4.6 bootstrap, `open_keyed`). That is a registry: the consumer concern D1 deliberately removed from the journal. Keepers validating index paths is consumer logic inside the keeper. RTDB already does the same job with root-stream bindings (§3 "record then create"). | **Move out** (OD-3) to an RTDB library: a namespace is an ordinary stream of claim records written under its seal, and the opening proof is a K9 inclusion of the claim. |
| `verified_failure_domains` (`writer/authority.rs`; used once in RTDB `db/src/journal.rs:229`) | The need is K5, a placement invariant. A query API puts the check on the consumer. | **Delete the API.** K5 makes domain distinctness part of the verified authority, enforced on acceptance and in verification. RTDB drops `require_protected_journal`, because every verified stream has the property. |
| `trim_with_bookmark`, `MarkReplay`, `ReplayBookmark`, the bookmark in `observed_head` (spec §7, §10.3) | RTDB uses it to find its checkpoint announcement above the floor (RTDB §1 "Checkpoints"). RTDB can find the announcement itself by reading forward from the floor, bounded by its replay budget (§4.3). For a reader without keys, the floor alone decides release (§4.4 "Released?"). | **Delete** (OD-5). The consumer locates its own checkpoint record. |
| `HeadShare` request (spec §7, §9) | K10 and K9 need a cold reader to get shares over the published head. | **Fold.** Every observing reply (`Check`) carries the keeper's share over its committed head. |
| `confirm_writer_head`, `observed_head` (spec §10.3) | K4. | **Fold** into one `head` observation returning `{head, floor, promised}`. |
| `Close` link and `Delete` link, tombstone rules, D12 (spec §4.3, §10.1) | K7 needs one terminal link. Close and Delete differ only in retention, which K6 already governs. | **Fold** into one `End { size }` link (OD-4). `delete` becomes End followed by trim to `size + 1`. |
| `Damaged` and `Restore` requests, and the repairer's step 7 (spec §5.6, §7) | Per-record repair from a peer is an optimization. K5 is already met by treating local damage like §15.2: quarantine the stream on that keeper, answer `NotFound`, and let K12 replace the copy. | **Delete.** Scrub stays as detection only and feeds quarantine. |
| Admission share in `Reconfigure` (spec §4.3, §5.3) | K5 needs the joiner to hold the history before the link. Under F2 the writer's check of the joiner's reply establishes this. Key possession is already proved once at `Enroll`. K9 needs no admission: the link certificate from a majority of the old ensemble already contains a genuine share (spec §4.8 Lemma 2). | **Delete** the signature and keep the acknowledgement (OD-6, to be confirmed in the Lean step). |
| `Leaf.writer_epoch` and the archive check "one writer at a time" (spec §4.7) | The epoch of a position comes from the chain's `Seal` intervals (spec §3.1). RTDB carries the epoch in its own encrypted envelope (RTDB §4 preamble, W2). | **Delete** from the leaf: `Leaf = H(stream, at, payload)`. A verifier that wants the epoch derives it from the authority. |
| Identity and proposal in the `Seal` link body | K2 needs the proposal in the keeper's *promise*. Nothing reads it from the link. | **Delete** from the link. Keep it in the promise. (Low stakes: audit only.) |
| `SealPolicy` hook (spec §10.1: "no policy ships") | None. | **Delete.** |
| Verifier `Checkpoint` (spec §4.9), `independent_of`, `Cut`, `Inclusion`, `Consistency`, `Archive` | K9 and K10 consume them. They are pure functions over committed authority. | **Keep (layer)** in `journal-history`. They are not kernel primitives. |
| Per-stream quota and `Full` (spec §7, §12.1) | Isolation of tenants on shared cell keepers (RTDB §1 "Each tenant deployment is one stream on the cell's keepers"). This is resource policy. The kernel law it relies on is only that "a refusal commits nothing", which is K3. | **Keep, as admission policy outside the kernel laws.** |
| `Envelope`, coalescing, `Busy`, pooled connections (spec §7) | No guarantee. They are performance only. | **Keep as implementation.** They are not modeled and carry no guarantee. |
| `logkeeper keeper forget`, quarantine, and `inspect` | Operations. | **Keep (operations)**, outside the kernel. |
| H1–H9 harness (spec §13) | RTDB's tests (RTDB §4.14). | **Keep (testing surface).** It is not a guarantee. |
| `StreamReplacement.lean`, the TLA `replacement` scenario, and the `Replace` trace rows | None. `formal-inventory.md` says they model a request that no longer exists. | **Delete.** |
| `Kernel.lean` (a `Placement`/`Authority` model with `sealed`/`retired`) | Unclear that it matches the shipped chain model. | **Audit in step 3.** Replace it with the new kernel model, or delete it. |

What stays in the kernel after these cuts, for the next steps:
- **Keeper primitives:** `promise(e)`, `accept(entries at e)`, `publish(cut)`,
  `attest(committed head) → share`, and `store(newest certificate)`.
- **Link kinds:** `Seal` (the no-op commit of a new epoch), `Reconfigure` (one slot, two
  majorities), and `End`. The journal stream adds `Enroll` and `Retire` for the anchor's
  roster.
- **Everything else** is a client of these: the Writer, the repairer and `journal-history`.

---

## 4. The four questions the brief asks

**Authentication and signatures: kernel or layer?** They split cleanly.
- **One kernel primitive:** a keeper signs only its own **committed** head, with its history
  key, and keeps the newest certificate it is handed.
- Why it must be in the kernel:
  1. Only the keeper knows what it has committed.
  2. K10 needs certificates to exist on survivors *before* the quorum is lost, so signing
    cannot be added after the fact.
  3. Third parties need keys independent of the writer. Settlement verifies across
    independent anchors (RTDB §4.11 S2).
- **Everything else is a layer:** certificates, cuts, inclusion, consistency, archives,
  checkpoints, independence and the verification walk. All of it is already pure in
  `history/`.
- Keeping signing unconditional (D3) is right. A mode would double the kernel, and RTDB has
  no unauthenticated stream (RTDB §4.7).

**Timed originals and clocks.**
- Time is not a property of a sequence. The journal guarantees order, fencing and
  durability. "Before cutoff T" is a statement relating a committed cut to an external clock.
- A **notary** makes that statement over a K9 cut. Here is the flow at the RTDB layer:
  1. The writer commits the effect at `c + 1`.
  2. It obtains a cut covering `c + 1`.
  3. It asks a quorum of notaries to sign `(cut root, upper bound)`.
  4. It appends the notary evidence as an ordinary record.
  5. It dispatches the effect only after that evidence record commits.
- Crash outcomes:
  - A crash before step 4 leaves an effect with no evidence in-stream. The successor
    writes `Refuse` (RTDB §4.9 G5, unchanged rule).
  - A crash after step 4 leaves evidence that the successor can read.
- The cost is one extra notary round and one extra append on the timed path, and a cutoff
  that is more conservative by the cut latency.
- The gain:
  - the kernel loses its only clock premise, the attestation key, the staging area and a
    special entry kind;
  - every leaf becomes uniform;
  - the Reconfigure barrier no longer waits on timed reservations.
- RTDB's lease clock check becomes the notary's challenge sample, the same call against a
  different service.
- This is OD-1 because A4 is a current product guarantee.

**Failure domains.**
- Domain distinctness is a *durability* fact (K5, single-zone loss). It belongs to the
  verified authority, not to a query.
- Today it is only best-effort:
  - placement "has no role in safety" (spec §4.2);
  - `preserves_failure_domains` only keeps distinctness if it held before
    (`authority.rs`: `!distinct(current) || distinct(proposed)`).
- RTDB compensates with a runtime check. The minimal design makes it an acceptance and
  verification rule, and deletes the API.

**Ensemble size, given that losing a majority loses the stream.**
- With N = 3, the stream survives one domain loss (RTDB G1 as written). After that, any
  second loss before K12 completes loses it.
- The exposure window is `lane_timeout` (5 s) plus copy time for live streams, and
  `idle_after` (60 s) plus copy time for idle ones.
- With N = 5 over 3 domains (2/2/1), a domain loss leaves 3 of 5, which is still a quorum
  with one failure to spare. The cost is that every commit needs 3 acknowledgements instead
  of 2, and storage grows by 5/3.
- The kernel laws do not depend on N, because K1 and K9 rest only on majority intersection.
  The guarantees therefore stay N-generic, and N is fixed per stream in the genesis. See
  OD-2.

**Liveness of takeover.**
- **Writer:** the journal guarantees only K11. A seal with a reachable majority completes
  if proposers do not duel. RTDB's lease, with its notary clock check, prevents dueling.
- **Repairer:** K12. It is bounded by `idle_after`, and fences at most once per move.
- **RTDB lease:** entirely consumer-side (RTDB §4.2 S07).
- **Unproved:** K12 has no Verus or Lean coverage today (`formal-inventory.md`, "Not
  covered"). It should get a Lean liveness statement under F6 in step 3, at least for the
  live-writer path.

---

## 5. Owner decisions

**OD-1. Timed originals (A4) and quorum clock samples leave the kernel.**
- Options:
  - (a) Keep them as built.
  - (b) Put a clock bound inside every signed head statement ("timed heads"). This is one
    uniform mechanism, but it brings the clock premise into the kernel.
  - (c) Move both to a notary service over K9 cuts, with RTDB recording the evidence as a
    record (section 4).
- **Recommend (c).**
- RTDB changes:
  - §4.9 step 2 becomes "commit, notarize the cut, record the evidence, then dispatch";
  - `Timing` leaves `VerifiedLeaf`;
  - `sample_clock` targets the notary.

**OD-2. Ensemble size.**
- Options:
  - (a) Fixed N = 3.
  - (b) Fixed N = 5.
  - (c) N fixed per stream in the genesis, from {3, 5}.
- **Recommend (c):**
  - the default is 3, which meets RTDB G1 as written;
  - use 5 for root and activation control streams. They are never trimmed and small, and
    RTDB treats their loss as out of scope ("restored by the authority operator from its own
    backup", RTDB §4.6). That is the strongest argument for zone-plus-one there.
- The kernel model and proofs are written N-generic either way.

**OD-3. Keyed opening moves to RTDB.**
- Options:
  - (a) Keep it in Logkeeper.
  - (b) Move it to an RTDB namespace library over the 7 verbs and K9 inclusion proofs.
- **Recommend (b).**
- Range splitting (`RangeTransfer.tla`) moves with it.

**OD-4. One terminal link.**
- Options:
  - (a) Keep `Close` and `Delete` separate.
  - (b) Use one `End { size }` link, with retention under K6.
- **Recommend (b).**
- One semantic change: `Close` today also freezes the floor. Under (b) the consumer keeps
  that obligation (RTDB W5: "preserves the exact prefix for replay until retirement"), which
  matches F2.

**OD-5. Delete the replay bookmark.**
- Options:
  - (a) Keep `trim_with_bookmark` and `MarkReplay`.
  - (b) Delete them. RTDB scans from the floor, within its replay budget, for its own
    `Checkpoint` record.
- **Recommend (b).**

**OD-6. Delete the admission signature from `Reconfigure`.**
- **Recommend deleting it**, subject to confirmation that Lemma 5 (spec §4.8) uses the
  admission only for durability and never for unforgeability. Step 3 (Lean) checks this.

**OD-7. Make domain distinctness a verified invariant (K5).**
- This is a strengthening. Today the build falls back silently.
- Options:
  - (a) Best-effort, as today.
  - (b) Keepers refuse, and verifiers reject, a genesis or `Reconfigure` whose members
    share a zone. A stream with no valid spare stays degraded rather than becoming
    co-located.
- **Recommend (b).** It is what RTDB already checks at runtime.

---

## 6. Traceability: old ID → new guarantee

| Old ID | New guarantee |
| --- | --- |
| J1 | K1 |
| J2 | K2, K3 |
| J3 | Lemma under K1 |
| J4 | K4 |
| J5, J6 | Implementation obligations under K5 |
| C1 | K1, K9 |
| C2 | Lemma under K1 and K5 |
| C3 | K9 |
| C4 | K5 |
| C5 | Lemma under K2 |
| C6 | K3 |
| R1, R2 | Evidence for K1 and K6 |
| A1 | Contract shape: links take no LSN (an API law under K1) |
| A2 | K11 |
| A3 | K3 |
| A4 | Moved out (OD-1) |
| A5, A9 | K8 |
| A6 | K9 |
| A7 | K2, K11, K12 |
| A8 | K10 |
| I1 | K8, K7 |
| I2, I3 | K1 |
| I4 | K6, K9 |
| W1 | K2 |
| S1–S3 | K9 |
| H1–H9 | Testing surface |
| Trust model (spec §1) | F1–F6 |
| Premise "bounded clock error" | Moved out (OD-1) |
| Premise "independent AZ failure" | F5 |
