# Step 0: the guarantee list (converged)

2026-12-02. This merges three independent drafts:
- `drafts/00-guarantees-minimal.md` (**M**);
- `drafts/00-guarantees-consumer.md` (**C**);
- `drafts/00-guarantees-proof.md` (**P**).

> **Revision note (2026-12-02).** G6, G7, G9 and G12 are amended, and A-identity is restored, by README revision 2 (A.1, A.2, X20, X23–X25, X28).

Snapshot: Logkeeper `origin/main` `521ad12d`. RTDB `origin/main:dev/doc/rtdb-multi-writer-driven.md`
is cited as **RTDB §n**, the Logkeeper spec `verification/target-journal.md` as **TJ §n**, and
`verification/formal-inventory.md` as **FI**.

Where the drafts agreed, this list adopts their position. Where they disagreed, I decided on
the merits: the strongest guarantee, then the smallest kernel. Section 5 records each
disagreement and the reason for the choice. I re-checked every repository claim. Section 6
lists the claims that turned out wrong or stale.

---

## 0. Root needs

RTDB states its whole requirement in one line: "The journal sequences bytes, fences writers
and signs prefixes. Nothing else." (RTDB §1). Its guarantee matrix G1–G7 (RTDB §5) is the
root of every journal guarantee below. To avoid a clash with this document's G-numbers,
RTDB's are written **R-G1 … R-G7**:

| RTDB | Need |
| --- | --- |
| R-G1 | Acknowledged writes survive. Single-zone loss is lossless, and any larger loss is declared. |
| R-G2 | One writer: the journal fence plus RTDB's lease and serving permit. |
| R-G3 | Exact reads: one record per position, and a linearizable head. |
| R-G4 | A retry returns the original result. |
| R-G5 | A funded call happens at most once, and a third party can verify the settlement. |
| R-G6 | Exact recovery: every installed cut verifies against the source anchor. |
| R-G7 | Fail closed. |

The RTDB adapter calls more than the seven verbs. I re-counted the call sites in
`git grep origin/main -- rust`, outside `crates/journal-logkeeper/`:

| Call | Sites |
| --- | --- |
| `published_prefix` | 5 |
| `confirm_writer_head` | 6 |
| `retained_prefix` | 73 |
| `mark_replay` | 3 |
| `trim_with_checkpoint` | 4 |
| `verified_failure_domains` | 2 |
| `verified_ensemble` | 1 |
| `verified_writer_epoch` | 17 |
| `sample_clock` | 5 |
| `open_keyed` | 10 |
| `close_at` | 1 |
| `append_timed_original` | 7 |
| `release_finished_writer` | 1 |
| `.consistency(` | 0 |

Section 4 accounts for every one of these calls.

---

## 1. Assumptions: one fault and trust model

The list below is TJ §1 "Trust model", plus the premises in FI ("Premises stated, not
proved"), each split out so that a guarantee can name exactly the ones it uses.

| ID | Assumption | Source |
| --- | --- | --- |
| **A-crash** | Keepers follow the protocol and may crash, restart or be partitioned. Messages may be lost, duplicated or reordered. Safety makes no timing assumption. | TJ §1, §16 |
| **A-store** | The storage premises of TJ §15.1 hold (file sync, directory sync, atomic rename, CRC). Damage beyond them counts as a lost member: a lost disk is a new identity, and a damaged WAL body costs that one stream on that keeper (TJ §15.2). | TJ §15 |
| **A-loss(f)** | At most `f` members of any governing ensemble of size `n = 2f + 1` are lost before restoration (G14) completes. Today `n = 3` is hard-coded: `Ensemble = Member × 3` (TJ §4.3) and `abbrev KeeperId := Fin 3` (`lean/Logkeeper/StreamJournal.lean:10`). | TJ §1 item 8 |
| **A-domain** | Failure domains (zones) fail independently. Zone labels are operator attestations, fixed at `Enroll` (TJ §4.1). | FI "independent AZ failure" |
| **A-writers** | Writers and the repairer are authenticated (mTLS), authorized, and follow the protocol. They may crash, run concurrently and be stale. Full BFT is out of scope. | TJ §1, §10.1 |
| **A-keys** | For every ensemble that ever governs a link or a head, fewer than a majority of its history keys are stolen, counting keys taken after a member left. | TJ §1 |
| **A-crypto** | SHA-256 is collision resistant, including at the 128-bit `StreamId` truncation (D1). Ed25519 is unforgeable. | FI, TJ §17 D1 |
| **A-clock(ε)** | An attesting keeper's clock source reports true time within its stated error. G12 is the only guarantee that uses it. | FI "bounded clock error" |
| **A-sync** | Liveness only: eventually, message delay and processing time are bounded. | FI "Tokio fairness" is an implementation premise, not a kernel one |

**Rule for the proofs** (taken from P):
- G1–G9 (the kernel) use only A-crash, A-store, A-loss, A-domain and A-writers. They use
  no key, no clock and no timing.
- G10–G11 add A-keys and A-crypto.
- G12 adds A-clock.
- G13–G14 add A-sync.

---

## 2. The guarantee list (G1–G14)

### Notation

- `C(s)` is the committed entry sequence of stream `s`. An entry is a record run or a link.
- "Governing ensemble" of a position is the ensemble named by the last link at or before it
  (TJ §3.1, §4.3).
- "Majority" means `f + 1` of `n`. Every statement is generic in `n`; see OD-2.

### Kernel safety: the replicated, fenced sequence (no cryptography)

**G1. One history.**
- For each stream there is one committed entry sequence `C(s)`.
- Every keeper's committed prefix (records and links, ordered as entries) is a prefix of
  `C(s)`.
- `C(s)` only grows, and holds at most one entry per entry index. That means at most one
  record per LSN and at most one link per chain index.
- Links take no LSN, and the records of `C(s)` are contiguous from LSN 1.
- A committed position is never rewritten, rewound or reused. This holds across seals,
  reconfigurations, writer changes, crashes and partitions.
- No operation recovers a stream from a minority.

Assumptions: A-crash, A-store, A-writers. G1 holds even when a majority is lost; the
stream then stops, as G11 says.

Forcing needs:
- R-G3 ("any page's record at `x` is the committed record", RTDB §4.5 "Exactness");
- R-G6;
- RTDB I2 and I3 (§4.7);
- RTDB A1 (links take no consumer position);
- RTDB's single fail-closed regression check, `rtdb/journal-regressed` (§4.8 "Detection");
- activation's rule that the head record is the state (§4.6).

Replaces: J1 (its agreement and contiguity halves), C1, I2, I3, A1, row 3 of TJ §4.12,
and TJ §4.8 Lemma 1. J3 (the rank is prefix order) and C2 (the two-majority rule for
`Reconfigure`) become lemmas under G1.

**G2. Exclusive writer epochs (fencing).**

Suppose `seal(s, e)` by proposal `p` returns `h`. Then:
1. `h` covers every append acknowledged before the seal was invoked.
2. After it returns, nothing commits from any epoch `< e`, or from any proposal other than
   `p` at epoch `e`. "Nothing" means no record, no trim and no link.
3. A mutation commits only under an epoch its caller sealed, and only with the same
   identity and proposal.
4. A new proposer at the same epoch is fenced, including a restarted process with the same
   identity.
5. `Fenced` is definite: the refused mutation is not committed and never will be.

Assumptions: as G1.

Forcing needs:
- RTDB W1 ("Only an epoch sealed by this process's Writer appends or trims, and Logkeeper
  enforces it", §4.2);
- takeover steps 3–5 (§4.2);
- activation's "seal, require the sealed head unchanged, append at `h+1`" (§4.6);
- R-G2;
- RTDB A7 (seal identity);
- "Restarted process at the same epoch: `Fenced`" (§4.2 Failures).

Replaces: J2, C5 (as a lemma), C6, the identity half of A7, and the `seal` row of TJ §10.1.

**G3. Exact append outcome.**

`append(s, e, at, rs)` can commit only when `at = head + 1` under the caller's sealed
epoch. It has exactly one of three outcomes:
- `Ok(last)`: all of `rs` committed at `at ..= last`.
- A definite refusal (`Fenced`, `Conflict`, `TooLarge`, `Full`, `Trimmed`): none of `rs`
  committed.
- `Unavailable`: some prefix of `rs` committed, possibly none of it, possibly all.

Retry and conflict rules:
- An identical retry at the same `at` completes the batch and returns the original `last`.
- A different record at a committed position returns `Conflict`.
- An empty batch returns `Conflict`.

Assumptions: as G1.

Forcing needs:
- RTDB A3 (prefix-committed group, identical retry, `Conflict` on overlap; §2.2, §4.2);
- R-G4;
- R-G7 ("Nothing is acknowledged without the journal's acknowledgement", §4.2);
- the conditional-append serialization of activation (§4.6) and of root bindings (§3
  "Binding protocol").

Replaces: TJ §6.1 outcomes, D7, the "append is conditional" clause of TJ §10.1, and R2
(the I/O guards).

**G4. Durability across one failure domain.**

If `append` returned `Ok(last)`:
- every record through `last` is durable (synced) on a majority of its governing ensemble;
- the reply was sent only after that.

**Domain rule** (OD-3): in every verified ensemble, no failure domain holds more than `f`
members. For `n = 3` this means the zones are pairwise distinct. Keepers refuse, and
verifiers reject, a genesis or `Reconfigure` that breaks the rule.

**Admission rule:** a `Reconfigure` takes effect only after the joiner holds every entry
through the link. So every committed record keeps a majority of durable copies in each new
ensemble.

Consequence: no acknowledged record is lost through the loss of any `f` members, or of
any one domain, before restoration (G14) completes.

Assumptions: A-crash, A-store, A-loss(f), A-domain.

Forcing needs:
- R-G1, "Lossless through any single-zone loss" (RTDB §4.8 ladder);
- RTDB §4.10 ("a `Reconfigure` link admits a spare only once it holds the full history");
- RTDB's runtime check `require_protected_journal` → `verified_failure_domains`
  (`rust/crates/db/src/journal.rs:224-231`, "Replicated replay requires signed journal
  placement").

Replaces:
- J5, and J6 (which becomes a storage-refinement obligation under G4);
- C4;
- the TJ §10.1 sentence "two durable copies in different zones";
- `preserves_failure_domains` and `verified_failure_domains` (`src/stream/writer/authority.rs:382-401`).

**G5. Observation.**

`head(s, mode) -> View { head, floor, epoch, proposal }` (OD-5) comes from one
linearization point. It has two modes:

- **Linearizable:**
  - the head existed during the call and covers every append acknowledged before the call
    began;
  - views are monotone across observers;
  - if `(epoch, proposal)` equals the caller's own, the caller held its sealed epoch at the
    linearization point. This is the writer confirmation that `confirm_writer_head` gives
    today.
- **Acknowledged:**
  - the head is committed and covers every append acknowledged before the call;
  - it is not monotone across observers;
  - it does not block after the writer is lost.

**Read:** `read(s, from, max, wait)` returns a contiguous slice of committed records from
one keeper, bounded by that keeper's head.
- It never returns an accepted record that is not committed.
- It returns `Trimmed { floor }` only when `from` is below an observed floor.

Assumptions: as G1.

Forcing needs:
- R-G3 ("A linearizable read admitted by the writer confirms its sealed epoch on a fresh
  quorum", RTDB §4.5);
- §4.3 "Select" (head and floor in one view);
- the takeover read, which must not block on a dead writer. RTDB falls back to
  `published_prefix` when `head()` is `Unavailable` (`rust/crates/multi/src/application.rs:302`,
  `rust/crates/db/src/multi.rs:326`). TJ §6.2 states why the linearizable mode blocks: an
  accepted but unpublished tail stays `Unavailable` until a new seal.
- RTDB A2 (`read_through`).

Replaces:
- J4, Study 29;
- `head`, `confirm_writer_head`, `observed_head`, `published_prefix` and the
  "published recovery index" (TJ §7, §10.3);
- the `read` row of TJ §10.1.

**G6. Retention.**
- The floor never decreases.
- Only the current sealed epoch moves the floor (G2), and only up to `head + 1`.
- A trim discards records only. Links and leaves are never discarded.
- `trim` needs no space.

Assumptions: as G1.

Forcing needs:
- RTDB T0 and T1, C1 (§4.3–4.4: only the sealed writer trims, and only behind a checkpoint);
- the replay budget (§4.3);
- RTDB I4 ("signed leaves outlive trims", §4.7);
- §4.3 Failures (`Trimmed { floor }`, then the reader re-bases).

Replaces:
- the trim half of J1;
- the Verus `stream_keeper` laws `trim_cannot_cross_the_head` and
  `read_cannot_cross_the_floor`;
- TJ §3.1 "Trim discards records only".

It does **not** include the replay bookmark (OD-6).

**G7. Identity.**
- `StreamId = H(genesis)`. One ID names at most one history.
- `create(genesis)` is idempotent.
- An ID is never reused.
- The client computes the ID before any I/O.

Assumptions: G1's, plus A-crypto. Collision resistance is needed only against an
authorized creator, who controls both streams and so gains nothing from a collision
(TJ §17 D1).

Forcing needs:
- RTDB A5 and A9;
- RTDB I1;
- RTDB §3 record-then-create;
- §4.4 "Abandon" ("created and deleted, so its ID stays taken").

Replaces: D1, D13, rows 1–2 of TJ §4.12, and `StreamReconfiguration.one_genesis_per_stream`.

**G8. Termination.**
- A stream ends with one terminal `End` link, appended under the caller's sealed epoch.
  The link fixes the final size `z`.
- After `End` commits:
  - no record is committed above `z`;
  - no epoch extends the stream;
  - `create` of the same genesis returns `Ended` forever.
- Retention after the end follows G6. So "deleted" means "ended, with floor `z + 1`".
- Membership changes stay allowed until the stream is fully trimmed, so an ended stream
  that still retains records keeps G4.

This is OD-4.

Assumptions: as G1.

Forcing needs:
- RTDB §4.2 "Lossless source cut" ("certifies the final readable cut and rejects every
  later append"). It is called as `close_at` from
  `server/src/multi/activation/recovery.rs:1275`.
- RTDB W5;
- §4.4 "Abandon";
- I1.

Replaces:
- `Close` (kind 6) and `Delete` (kind 3) in TJ §4.3;
- tombstones, D12, and row 2 of TJ §4.12;
- `StreamJournal.tombstone_is_terminal`, and the Verus laws `delete_is_terminal` and
  `create_cannot_reuse_a_stream_id`.

**G9. Access.**
- Only identities in a keeper's `writers` can mutate.
- Identities in `clients` can only observe (`head`, `read`, proof reads).
- The transport supplies the identity. No mutating message carries a claimed one.
- A keeper or client follows only authority that verifies. No redirect is trusted.

Assumptions: A-writers (an authenticated transport).

Forcing needs:
- the RTDB attester "holds only reader credentials" (§4.4 step 2);
- read-only openers of the root (§3);
- the TJ §5.5 rule "A keeper cannot redirect a client".

Replaces: the authorization paragraph of TJ §10.1, and the TJ §7 sentence on client and
writer authorization.

### Authentication layer: a pure function of committed state plus keys

**G10. No fork, verifiable by any third party.**

Fix anchor `A`. Then:
1. Any two cuts of stream `s` that verify under `A` are prefix-consistent, and they agree
   on every shared link.
2. A verified inclusion proves that a record with that payload digest is committed at that
   position. The epoch of that position is derived from the verified chain's `Seal`
   intervals (TJ §3.1).
3. A verified chain proves the stream's current epoch, ensemble and terminal state.
4. Verification needs only `(A, s)` and the proof, never a key list. Proofs stay valid
   across trims, reconfiguration, writer changes, key rotation and retirement.
5. Any `f + 1` members that committed a head or link can certify it, even if its writer has
   gone (TJ §5.5, "Every committed link is certifiable").

Assumptions: G1, A-keys, A-crypto, A-writers. A-loss is not needed: parts 1 and 2 hold
even after the stream is lost.

Forcing needs:
- RTDB A6 and S1–S3 (§4.11);
- R-G5 settlement under two independent anchors (§4.9 "Settlement uses the same proof");
- R-G6 (lineage floors, portable backups, salvage archives);
- `verified_writer_epoch` in the handoff fence (`rust/crates/db/src/multi.rs:602`);
- the custody attestation with reader credentials only (§4.4).

Replaces:
- C3, I4 (together with G6), A6, D3, D8;
- TJ §4.8 as a whole;
- the authenticated rows of TJ §4.12;
- the Verus area `stream_chain`;
- `StreamReconfiguration.certificate_has_genuine_signer`.

Placement: the keeper holds one primitive, `attest`, which signs only statements that hold
of its own committed state (TJ §4.5 rule 2). Every `verify` stays pure in `history/`.

**G11. Fail closed on majority loss, with verifiable salvage.**

Suppose a majority of a stream's governing ensemble is lost. Then:
1. No operation changes the stream again, and nothing is recovered from a minority (G1).
2. Every survivor `k` serves, without a quorum:
   - its newest durably stored certified cut `S_k`;
   - its retained records and leaves through `S_k`;
   - the authority.
3. Every record at or below any verified `S_k` is in `C(s)`. So two survivors never
   disagree at or below either cut.
4. The declared loss is exactly the suffix above `max_k S_k`.

Coverage is not a theorem:
- `S_k` covers the last certificate piggybacked to `k` (D6, `certify_interval`).
- For a survivor in contact with the writer, that is within about one `certify_interval`
  plus one commit.
- A survivor that lagged may hold a much older certificate (RTDB §4.8 already says so).
- Coverage is therefore a measured bound, not a law (OD-8).

Assumptions: parts 1–4 use G1 and G10. The coverage bound needs A-sync up to the moment
of loss.

Forcing needs:
- RTDB A8;
- §4.8 R1–R5 (`survivors`, `salvage_read`, `salvage_archive`);
- R-G1 "beyond that, declared";
- R-G7 "quorum loss stops writes".

Replaces: A8, TJ §9, D6 (now a parameter), H9, and the "survivor may lag" note.

### Time: a Logkeeper service, outside the stream kernel

**G12. Quorum time attestation** (OD-1).

`stamp(challenge: [u8; 32])`, sent to a member of an ensemble, returns
`(challenge, keeper, lower, upper)`, signed with that member's attestation key from the
roster.
- **Meaning:** the keeper's true time was in `[lower, upper]` at some instant while it
  handled the request.
- **Acceptance:** a verifier accepts a time bound only from `f + 1` distinct members of a
  verified ensemble. It uses `max(upper)` and `min(lower)`, so fewer than a majority of
  stolen keys cannot move the bound.
- **No stream state:** `stamp` writes nothing and reads no stream.

Two uses:
1. **Clock sample.** The challenge is a fresh nonce. This is RTDB's lease clock agreement.
2. **Durable before a cutoff.** The challenge is the digest of a verified cut that covers
   position `p` (G10). The result proves that `p` was committed before `max(upper)`.

Assumptions: A-clock(ε) for the attesting members, plus A-keys and A-crypto.

Forcing needs:
- RTDB §4.2 "Clock agreement" (`WriterClockAgreesWithKeepers`; `sample_clock`, 5 sites);
- the activation grant expiry (§4.6);
- R-G5 and A4: settlement needs keeper-attested time for a durable effect
  (`quorum_sync_upper_micros < cutoff`, §4.9).

Replaces:
- TJ §6.3–6.4, D11, A4;
- the `Timed` entry, `StageOriginal`, the timed stage packs, and `Leaf.timing`;
- `SampleClock` and the keeper's receiver-certificate check;
- the `Reconfigure` barrier's wait for timed reservations.

The timed-original protocol becomes RTDB records (OD-1).

### Liveness

**G13. Progress without the journal choosing writers.**

Assume A-sync, and a responsive majority of every governing ensemble the operation must
reach. Then:
1. `append`, `trim` and `head(Linearizable)` by the holder of the newest epoch complete.
2. `seal` is obstruction-free: it completes when no higher seal intervenes. Preventing
   dueling seals is the consumer's lease (RTDB §4.2 `competing_seal`).
3. `head(Acknowledged)` completes even after writer loss.
4. `read` completes from any one member that holds the range, falling back without waiting
   (RTDB A2).
5. Every proposer machine reaches `Complete` within a bounded number of events, given
   replies or expirations.

The journal has **no writer-replacement timeout**.

Forcing needs:
- RTDB §4.2 ("Logkeeper has no writer-replacement timeout. Only RTDB's lease policy below
  replaces a writer");
- R-G7: fail closed, but never wedge;
- A2.

Replaces: A2, the liveness half of A7, D5's timeout clause, and D9 ("the barrier stalls
one round trip").

**G14. Redundancy restoration, with at most one fence per move.**

Assume a member of a stream's ensemble is lost, wiped, retired, re-keyed or quarantined.
Assume also that the roster has a spare that keeps the G4 domain rule. Then:
1. **Live writer.** It restores `n` members within `lane_timeout` plus the copy time, with
   no fence and no new epoch. Its own reconfiguration never fences it.
2. **Idle stream.** A majority of the ensemble reports `idle_ms ≥ idle_after`. The repairer
   restores the stream within `idle_after` plus the copy time. A copy quarantined on a
   reachable keeper counts as lost (this closes the gap recorded in TJ §18).
3. **At most one fence per move.** The repairer fences a live writer at most once per move,
   and only a writer that has been quiet for at least `idle_after`.
   - Corollary: a writer that commits at least every `idle_after` is never fenced by repair.
   - An RTDB writer with a lease appends `Lease` while idle (TJ §11.1), so only parked
     streams or stalled writers are ever fenced (from C, U3).
4. **No spare.** If no spare keeps the domain rule, the stream is reported `Degraded`. It
   is never placed against G4.

Forcing needs:
- R-G1 for parked databases ("Parked databases need none", TJ §11.1; RTDB §4.10);
- A7 "at most one fence per move";
- D10.

Replaces: the fence half of A7, D5, D10, and TJ §5.2–5.6.

Proof status: none today. FI lists no liveness property, and FI "Not covered" names
`Writer::reconfigure` and the repairer. This is the least-proved guarantee.

### Map from RTDB needs to guarantees

| RTDB | Guarantees |
| --- | --- |
| R-G1 | G4, G6, G11, G14 |
| R-G2 | G2, G5 (writer confirmation), G13, G14 |
| R-G3 | G1, G5 |
| R-G4 | G3 |
| R-G5 | G10, G12, plus RTDB records (OD-1) |
| R-G6 | G1, G2 (seal covers acks), G10, G11 |
| R-G7 | G2 and G3 (definite versus unknown), G10 (`InvalidProof`), G11 |
| A1 | G1 |
| A2 | G5, G13 |
| A3 | G3 |
| A4 | G12 + RTDB |
| A5, A9 | G7 |
| A6 | G10 |
| A7 | G2, G14 |
| A8 | G11 |
| H1–H9 | A test surface, not guarantees |

---

## 3. What the kernel then holds (pointer for step 1)

**Keeper primitives, per stream, as one total `step`:**
- `promise(e, proposal)`;
- `accept(entries at e)`;
- `publish(head, chain_head)`;
- `observe → View`;
- `trim(e, through)`;
- `attest(committed statement) → share`;
- `store(newest certificate)`.

**Link kinds:**
- `Seal`;
- `Reconfigure`, which takes one slot and needs both majorities;
- `End`.

`Enroll` and `Retire` become records of the journal stream, read by the history layer
(section 4).

**Beside the kernel:** the `stamp` time service (G12). It has no stream state, and it signs
with the attestation key.

**Clients of the kernel:**
- the `Writer`;
- the repairer;
- salvage;
- `journal-history` (all verification, pure);
- the RTDB timed and namespace layers.

**Proof layering** (from P section 5):
- Lean namespaces: `Kernel` (G1–G9) ← `Attest` (G10–G11, which import only
  `Kernel.Committed`) ← `Time` (G12).
- Liveness: G13 and G14 are TLC checks with fairness. Lean proves enabledness, and Verus
  proves a `decreases` measure on every `advance`.
- Verus-to-Lean links move from scalar predicates to the whole keeper `step` and proposer
  `advance`. They should add the batch-prefix outcome (G3) and the `Fenced` report (G2.5),
  which today are Verus-only.

---

## 4. Delete, move out, fold

Verdicts:
- **Delete:** no guarantee needs it.
- **Move out:** a consumer or layer concern; the destination is named.
- **Fold:** merged into a primitive that stays.
- **Layer:** stays, outside the kernel laws.

| # | Mechanism (where) | Why | Verdict |
| --- | --- | --- | --- |
| 1 | **Timed originals**: the `Timed` entry, `StageOriginal`, stage packs and `LKSTAGED`, `Leaf.timing`, the barrier's wait for reservations, and `timed_original_capacity`. About 1.5k lines in `src/stream/timed.rs`, `keeper/timed.rs`, `keeper/timed/pack.rs` and `writer/timed.rs` (TJ §6.3, §8) | G12 plus two RTDB records give R-G5 (OD-1). | **Move out**: the protocol goes to RTDB, the time primitive becomes G12. |
| 2 | **Receiver-certificate fields in the keeper's clock mount**: `deployment`, `cell`, `rtdb_image` and `service_scope` (`src/stream/transport/timed_original.rs:31-35`) | RTDB deployment concepts inside the keeper. This contradicts TJ's preamble, "The journal knows nothing about its consumer". | **Move out** to RTDB. It checks what the receiver certificate certifies, and binds the certificate's digest into its own evidence record. |
| 3 | `SampleClock` / `QuorumClock` bound to one stream (TJ §6.4) | It touches no stream state. | **Fold** into G12 `stamp`, with no stream binding. |
| 4 | **Keyed opening**: `open_keyed`, `namespace_genesis`, `StreamKey`, `OpeningClaim`, range freeze and split. That is `src/stream/writer/opening.rs` (575 lines), `history/src/opening.rs` and `opening/*` (880 lines), and `opening-range/RangeTransfer.tla` | It is a key→stream registry. Keepers enforce "a single opening decision for each key" (endgame §4.3). It adds a second ID derivation, `H("logkeeper/stream-key/v1" ‖ journal ‖ namespace ‖ key)`, beside `H(genesis)`. D1 removed exactly that registry, and RTDB §3 root bindings already do this job. | **Move out** (OD-7). |
| 5 | Replay bookmark: `MarkReplay`, `ReplayBookmark`, `trim_with_bookmark`, and the bookmark in `Trim`, `Sync` and `observed_head` (TJ §7, §10.3) | It is consumer metadata in keeper state, the WAL and sync rules. RTDB C2 already makes `B(F)` "a function of the committed history alone" (§4.3). | **Delete** (OD-6). |
| 6 | `head`, `observed_head`, `published_prefix`, `confirm_writer_head` | Four reads for one need. | **Fold** into `head(mode) -> View` (G5, OD-5). |
| 7 | `HeadShare` request (TJ §7, §9) | A cold reader needs shares over the published head. | **Fold**: `observe` replies carry the keeper's share over its committed head. |
| 8 | `Close` and `Delete` links, tombstone rules, and `delete` without an epoch (TJ §4.3, §10.1) | G8 needs one terminal link, and retention is G6's job. | **Fold** into `End` (OD-4). |
| 9 | `verified_failure_domains` (`writer/authority.rs:382`; RTDB `db/src/journal.rs:229` and `multi/src/main.rs:251`) | Once G4 holds, every verified stream already satisfies it. | **Delete** the API. The RTDB CLI that prints domains reads them from the authority as an ops tool. |
| 10 | `verified_ensemble` (RTDB `recovery_lag.rs:52`, 1 site) | An ops report. It also contradicts "RTDB never sees keys, ensembles or signatures" (RTDB §1). | **Move out** to ops tooling over the authority. |
| 11 | `verified_writer_epoch` (17 RTDB sites) | A derived accessor of G10.3. | **Layer**: keep it in `journal-history` as an accessor, not as a guarantee. |
| 12 | `SealPolicy` (`src/stream/writer/mod.rs:65`, `src/stream/keeper/mod.rs:70`) | "No policy ships" (TJ §10.1). RTDB has no use. | **Delete.** |
| 13 | `History::consistency` (TJ §10.2) | 0 RTDB call sites. `Cut::same_prefix` covers RTDB. | **Delete from the trait.** Keep the RFC 6962 path used inside `Cut`. |
| 14 | Portable verifier `Checkpoint` digest format (TJ §4.9, D4) | RTDB pins none: no use of a `journal_history` checkpoint in RTDB `rust/`. | **Layer**: a private verifier cache. Delete the portable format. |
| 15 | `Damaged` and `Restore` requests, and repairer step 7 (TJ §5.6, §7) | Per-record repair is an optimization. Under A-store, damage is already "that member lost that stream" (TJ §15.2), and G14 restores it. | **Delete.** Scrub stays as detection and feeds quarantine. |
| 16 | Admission *signature* in `Reconfigure` (TJ §4.3 body, §4.6) | TJ §4.8 Lemma 5: "Durability is the admission's job". The no-fork step uses the two-majority link, not the admission. Key possession is already proved once by the `Enrollment` share (TJ §7). | **Delete the signature, keep the acknowledgement.** Lean step 3 confirms this. |
| 17 | `Leaf.writer_epoch` | The epoch is a function of position and the chain's `Seal` intervals (TJ §3.1). | **Delete the field.** Verifiers derive it, and `VerifiedLeaf` still reports it. |
| 18 | Identity and proposal in the `Seal` link body | The keeper's promise needs them, and no verifier reads them from the link. | **Optional delete**, audit only. Decide in step 1. |
| 19 | `Enroll` and `Retire` as link kinds (TJ §4.1) | They change no protocol rule of the journal stream itself. | **Fold** into certified records of the journal stream. Kernel link kinds become `Seal`, `Reconfigure` and `End`. To confirm in step 1. |
| 20 | `release_finished_writer`, `with_lane_timeout`, `with_certify_interval`, `stats` | Client-local. | **Layer** (writer shell). |
| 21 | `Envelope`, coalescing, pooled connections, `Busy` (TJ §7) | Performance only. | **Implementation.** Obligation: an envelope refines its independent requests. |
| 22 | `List`, `Discard`, `keeper forget`, quarantine, scrub | Maintenance for G11 and G14. | **Layer (maintenance)**, keeping the existing discard safety law. |
| 23 | `idle_ms`, `certify_interval`, `lane_timeout`, `idle_after`, metrics | Policy parameters. | Never in a safety theorem. They are parameters of G11 and G14. |
| 24 | `StreamReplacement.lean`, the TLA `replacement` scenario, `Replace` trace rows | FI "Not covered": they model a request that no longer exists. `StreamTrace.lean` imports `StreamReplacement`. | **Delete**, and drop the import. |
| 25 | `Kernel.lean` (`Placement`, `generation`, `Authority.sealed/retired`) and the `Kernel.Step` use in `JournalRefinement.lean:133-194` | A pre-writer-driven model of consumer concepts. Its `close_permanently_refuses_delayed_admission` is not about the shipped `Close` link. | **Delete.** Keep `JournalRefinement.Majority` and generalize it to `n`. |
| 26 | Study 118, holds versus grace | Holds are RTDB records (RTDB §4.4), and the journal has no grace. | **Move out** to RTDB. |
| 27 | Per-keeper `stream_quota_bytes`, and RTDB's mirrored binding lower bound (RTDB §4.3) | `Full` is a definite G3 refusal, but the consumer has to guess a bound that varies per keeper. | OD-9. |
| 28 | `retained_bytes` in the observed view (`src/stream/writer/mod.rs:61`) | RTDB's residence budget reads it before replay (`db/src/multi.rs:321-330`). It is advisory, not a guarantee. | **Keep** as a non-normative `View` field, beside OD-9. |
| 29 | H1–H9 harness (TJ §13) | RTDB's tests. | **Test surface**, not guarantees. |

---

## 5. Disagreements between the drafts, and the choice made

| Topic | M | C | P | Chosen | Why |
| --- | --- | --- | --- | --- | --- |
| Timed originals | Move to an external notary with its own keys | Keep in the kernel (K11) | Time bound inside every round-signed head; timed layer outside | **G12 `stamp(challenge)` under the roster's attestation keys, outside stream state; protocol in RTDB** | All three agree that time is not a sequence property, so the kernel should not carry it. P's form puts a clock inside every history statement, which couples A-clock into G10. M's notary adds a second trust root, against TJ §4.11 ("no trust file for timed originals"). C keeps a second entry kind, staging, and a two-named-member clock premise. One challenge-signing primitive serves both uses with no extra anchor. |
| Clock samples | Notary | Co-hosted service | Attestation layer (G10a) | **Fold into G12** | The same primitive. All three agree it leaves the stream protocol. |
| Signatures: kernel or layer | Kernel primitive | Kernel `attest`; verify in a layer | Layer; kernel safety uses no crypto | **Both:** keeper holds `attest` physically, but G1–G9 are proved without crypto and G10 rests on one interface lemma | M and C are right that signing must happen in-protocol: survivors need certificates before the loss (G11). P is right that the laws factor (TJ §4.8: Lemma 1 is the kernel, Lemmas 2–5 use only "genuine share ⇒ committed"). |
| Head | One observation `{head, floor, promised}` | `head` plus `confirm` | `head(mode)` with two strengths | **P's two modes** | Forced. RTDB's cold-writer path falls back to `published_prefix` when `head()` is `Unavailable` (`multi/src/application.rs:302`), and TJ §6.2 shows the linearizable mode blocks after writer loss. M and C would wedge takeover. |
| Terminal links | Merge into `End{size}` | Keep both links, state one law | Merge, fix head and floor | **`End{size}` under a sealed epoch; retention by G6** | Close and Delete differ only in retention (`history/src/chain.rs:309-318`: Close only freezes the floor and forbids extension). Floor freezing protects against a writer that A-writers already trusts (W5 is RTDB's obligation). Requiring the epoch also closes C's U6: `delete` without an epoch fences a live writer (TJ §10.1). |
| Domain rule | Pairwise distinct, verified | Part of K2, else `Degraded` | Never reduce the distinct count | **No domain holds more than `f` members, verified at acceptance and verification** | It is the generic form of "survive one zone": for `n = 3` it is pairwise distinct, and for `n = 5` it allows 2-2-1. P's rule permits a non-distinct genesis, but RTDB refuses such a stream at runtime (`verified_failure_domains` returns `Unavailable`), so the need is the strict rule. |
| Failure-domain accessors | Delete | Delete | Keep as derived accessors | **Delete `verified_failure_domains`; move `verified_ensemble` to ops; keep `verified_writer_epoch`** | Once the property is an invariant, querying it is pointless. The epoch accessor has 17 real uses and is pure. |
| Bookmark | Delete; RTDB scans from the floor | Move into RTDB's record envelope | Move to RTDB; read forward from the floor | **Delete from the journal. RTDB reads forward from the floor; the envelope field is an RTDB-side option** | Replay reads `[F, …]` anyway, and RTDB T1 puts the covering `Checkpoint` there. |
| `Damaged` / `Restore` | Delete | Keep as implementation | Keep as a storage mechanism | **Delete** | One loss mechanism (quarantine, then G14) is smaller and proves nothing less. The cost is a whole-copy move per damaged stream. |
| Access (K12) | Not listed | Guarantee | In T-writers | **Guarantee G9** | Reader-only third parties (the RTDB attester) need "clients cannot mutate" as a stated property. |
| Quota | Admission policy outside the laws | Move into the chain | Part of G6 | **`Full` is a G3 refusal; where the quota lives is OD-9** | The law is the same in all three. Only the parameter's home differs. |
| `n = 5` claim | "3 of 5 with one failure to spare" | "Zone outage leaves 3 of 5, still a quorum" | 2-2-1 tolerates a zone *or* any two keepers, not both | **P is correct.** M's claim is wrong: with 3 of 5 left, one more loss leaves 2 < 3. | Arithmetic. |
| Salvage bound | "≈ one `certify_interval` for a member in contact" | Overstated; true bound is the newest survivor certificate | Not a theorem; measured | **C + P** | RTDB §4.8 concedes that "a survivor that lost contact with the writer may hold a substantially older certificate". |
| Admission signature | Delete | — | Attestation | **Delete the signature** (to be confirmed in Lean) | Re-checked: TJ §4.8 Lemma 5 uses the admission only for durability, and `Enrollment` already proves key possession. |
| `Enroll` / `Retire` | Keep as journal-stream links | — | Records of the journal stream | **Records** (to confirm in step 1) | They are interpreted only by verifiers and placement, never by the stream protocol. |
| Leaf epoch | Delete | Keep ("written by the epoch the chain assigns") | Keep in the leaf | **Delete the field, keep the derived value** | TJ §3.1: "A record's epoch comes from the chain". Nothing is lost. |

---

## 6. Repository facts that differ from the drafts or from the spec

- **Close.** The `Close` link is verified in `history/src/chain.rs:309-318`, but:
  - the TJ §4.6 verification algorithm omits it;
  - FI has no row for it;
  - the only Lean "close" theorem is in the obsolete `Kernel.lean`.

  So G8 currently has no formal coverage for `Close`.
- **Verus areas.** FI lists five Verus areas, but `verification/verus` has eight
  (`stream_append_batch`, `stream_append_wire` and `stream_wal_replay` in addition).
- **Genesis placement.** It falls back to keepers sharing a zone when there are fewer than
  three zones (`src/stream/placement.rs:8-37`), and `preserves_failure_domains` only keeps
  distinctness if it already held (`authority.rs:392`). G4's domain rule is not enforced
  today.
- **Quarantine.** The repairer does not find quarantined copies on reachable keepers
  (TJ §18). G14.2 requires closing this gap.
- **`ObservedHead`.** It carries `retained_bytes` and `replay` (`src/stream/writer/mod.rs:56-62`).
  TJ §10.3 does not document these fields.
- **Keyed stream IDs.** They do not follow `StreamId = H(genesis)` (endgame §4.3). This is
  a second identity rule, which supports moving them out.

---

## 7. Owner decisions

Each of these changes an existing product guarantee or contract. Each has options and a
recommendation.

**OD-1. Timed originals and clock samples (changes A4, D11, TJ §6.3–6.4, RTDB §4.9).**

Options:
- (a) Keep them as built.
- (b) Put a time bound inside every round-signed head statement (P).
- (c) Use an external notary with its own keys (M).
- (d) Use G12 `stamp(challenge)` under roster attestation keys, co-hosted with keepers but
  outside stream state, and make the timed protocol RTDB records.

**Recommend (d).** RTDB's flow under (d):
1. The authorization commits at `c`, and the effect commits at `c + 1` as an ordinary
   record.
2. The writer obtains a cut covering `c + 1`, then `stamp(H(cut))` from `f + 1` members.
3. It appends `Evidence` at `c + 2`, carrying the stamps and the receiver certificate
   digest.
4. It dispatches only after `c + 2` commits.
5. A successor that finds anything other than valid evidence at `c + 2` writes `Refuse` at
   `c + 2`. G3's conditional append makes `c + 2` exclusive.
6. Settlement and the receiver require verified inclusions of both `c + 1` and `c + 2`.

At most once follows from G1 at `c + 2`.

Cost:
- The cutoff is met by "committed and stamped", not by "staged durable".
- That is later by about one `certify_interval` plus one round trip, and cutoffs need that
  margin.
- A1's "timed originals at `companion + 1`" gains a second position.

Gain:
- The kernel loses its only clock premise, an entry kind, the staging storage, and the
  barrier coupling.
- The leaf becomes uniform.
- RTDB concepts leave the keeper.

This needs Bijection's agreement on the evidence premise: `f + 1` attested clocks, which is
stronger than today's two named staging members.

**OD-2. Ensemble size.**

Options:
- (a) Fixed `n = 3`, as today.
- (b) Generic `n = 2f + 1`, fixed per stream in its genesis, deploying 3 everywhere.
- (c) As (b), deploying `n = 5` for the journal stream and for the RTDB root and activation
  control streams, and 3 for application streams.

**Recommend a generic kernel now (Lean, Verus and wire), with deployment (c).**
- The `Fin 3` and `Slot::{First, Second, Third}` code is an artefact.
- Those control streams have the largest blast radius: losing their quorum stops serving
  after `HOLDER_WINDOW` (RTDB §4.6).
- `n = 5` laid out 2-2-1 tolerates one zone or any two keepers, not both. It does not
  strengthen R-G1's zone wording, but it closes the window "one keeper lost, then a second
  fails before repair".
- Whether funded-call application streams also take `n = 5` is the owner's risk call.

**OD-3. The domain rule becomes a verified invariant (strengthens G4).**

Options:
- (a) Best effort, as today (`authority.rs:392`).
- (b) Never reduce the number of distinct domains (P).
- (c) In every verified ensemble, no domain holds more than `f` members. Keepers refuse and
  verifiers reject a violation. With no valid spare, the stream stays `Degraded`.

**Recommend (c).**
- It is what RTDB already checks at runtime.
- After a whole-zone outage with `n = 3` over 3 zones, streams stay at 2 members until the
  zone returns (C, U5). RTDB should be told this.

**OD-4. One terminal link (changes the `delete` contract, `Close`, tombstones and D12).**

Options:
- (a) Keep `Close` and `Delete`.
- (b) Keep both links, stated as one law (C).
- (c) One `End { size }` link under the caller's sealed epoch, with retention by G6. The
  contract verb `delete(stream)` becomes `end(stream, epoch) -> Lsn`; deletion is `end`
  then `trim(size + 1)`. `create` of an ended genesis returns `Ended`.

**Recommend (c).**
- It drops `Close`'s floor freeze. RTDB W5 keeps that obligation, which fits A-writers.
- It removes the epoch-free `delete` path that today lets any writer identity end a live
  stream (RTDB §4.4 "Trust change", C U6).

**OD-5. One `head` with two modes (changes the `head` signature, TJ §10.1).**

`head(stream, Linearizable | Acknowledged) -> View { head, floor, epoch, proposal, retained_bytes }`
replaces `head`, `confirm_writer_head`, `observed_head` and `published_prefix`.

**Recommend yes.** The hard cutover allows it.

**OD-6. Delete the replay bookmark (changes RTDB §1 "Checkpoints", §4.3 "Install"/"Select", and `trim_with_bookmark`).**

Options:
- (a) Keep it in keeper state.
- (b) Delete it. RTDB finds `B(F)` by reading forward from `F` (P, M), or from a
  `checkpoint_at` field in its own envelope (C).

**Recommend (b), with forward reading as the default.**

**OD-7. Keyed opening leaves Logkeeper.**

Options:
- (a) Keep it.
- (b) Move it to a client crate over the contract, with no keeper code.
- (c) Fold activation addressing into RTDB's root-stream bindings (RTDB §3).

**Recommend moving it out of the keeper and `journal-history` now, preferring (c):** one
registry, one ID rule.
- Cost: addressing needs a root read rather than pure derivation. RTDB already serves with
  cached bindings when the root is unavailable (RTDB §3 Failures).
- `RangeTransfer.tla` moves with it.

**OD-8. Restate R-G1's salvage bound.**

Options:
- (a) "Declared, bounded by the newest survivor certificate."
- (b) Keep "about the last commit window", which the journal cannot guarantee for a lagging
  survivor.

**Recommend (a).** It is an RTDB wording change. Coverage stays a measured bound.

**OD-9. Where the stream quota lives.**

Options:
- (a) Per-keeper config, with an RTDB binding lower bound (today).
- (b) A per-stream quota in the genesis, enforced by every member and read verifiably by
  the writer.
- (c) A roster-level limit in the journal chain (C).

**Recommend (b).**
- `Full` becomes consistent across members.
- It removes the writer's per-lane capacity-discard rules (TJ §7) and RTDB's binding
  field.
- (c) can disagree across keepers during a roster change.

**OD-10. Attestation key.**

Options:
- (a) A separate per-member attestation key.
- (b) Sign time with the history key.

**Recommend (a) under OD-1(d).**
- The history key then signs only committed-state statements, which keeps G10's single
  interface lemma clean.
- It matches TJ §4.10 key hygiene and the "private clock service" custody of TJ §6.4.

**Not owner decisions, but recommended proof obligations:**
- Add G13 and G14 to the formal plan (TLC fairness, Lean enabledness, Verus `decreases`).
- Add Lean statements for G2.5 (`Fenced`) and the G3 batch prefix, which are Verus-only
  today.

---

## 8. Traceability: old ID → new

| Old | New |
| --- | --- |
| J1 | G1 (agreement, contiguity), G6 (trim) |
| J2 | G2 |
| J3 | Lemma under G1 |
| J4 | G5 |
| J5 | G4 |
| J6 | Storage refinement under G4 |
| C1 | G1 |
| C2 | Lemma under G1 and G4 |
| C3 | G10 |
| C4 | G4 |
| C5 | Lemma under G2 |
| C6 | G2.5 |
| R1, R2 | Evidence (R2 also G3 guards) |
| A1 | G1 |
| A2 | G5, G13 |
| A3 | G3 |
| A4 | G12 + RTDB (OD-1) |
| A5, A9 | G7 |
| A6 | G10 |
| A7 | G2, G13, G14 |
| A8 | G11 |
| RTDB I1 | G7, G8 |
| RTDB I2, I3 | G1 |
| RTDB I4 | G6, G10 |
| RTDB W1 | G2 |
| RTDB S1–S3 | G10 |
| H1–H9 | Test surface |
| TJ §4.12 rows | G7, G8, G1/G10 |
| D1, D13 | G7 |
| D3, D8 | G10 |
| D4 | Item 14 (layer) |
| D5, D10 | G13, G14 |
| D6 | Parameter of G11 |
| D7 | G3 |
| D9 | G13 |
| D11 | OD-1 |
| D12 | G8 |
| Trust model (TJ §1) | Section 1 |
| "Bounded clock error" | A-clock, G12 only |
| "Independent AZ failure" | A-domain |
| "Tokio fairness" | Implementation premise |
