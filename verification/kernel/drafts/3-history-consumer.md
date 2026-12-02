# Boundary 3: authenticated history as its own kernel (consumer-first)

2026-12-02. Designer draft, consumer-first lens. Snapshot: Logkeeper `origin/main` `521ad12d`
(read-only checkout `/Users/sachaichbiah/code/lk-kernel-design`). RTDB is cited from
`origin/main:dev/doc/rtdb-multi-writer-driven.md` as **RTDB §n**, and its code by path on
`origin/main`. **TJ** is `verification/target-journal.md`, **FI** is
`verification/formal-inventory.md`, and **GL** is the converged guarantee list
`verification/kernel/00-guarantees.md`. Guarantee and assumption IDs (G1–G14, A-*) and owner
decisions OD-1 … OD-10 are GL's. New owner decisions in this draft are **OD-H1 … OD-H8**.

Nothing here was built or run. Every repository claim below comes from reading the file cited.

---

## 0. Verdict in one page

1. **Authentication is a layer over committed state, delivered in-band.** No acceptance,
   ranking or commit rule of the stream kernel reads a signature. The keeper holds one
   primitive, `attest`, whose only precondition is "this statement holds of my committed
   state". It runs after the round's durability point. A pure verifier in `history/` checks
   everything. Delivery stays in-band (on replies, piggybacks and observe replies) because
   G11 needs certificates on survivors *before* a majority is lost. A certificate cannot be
   collected afterwards from a minority. This restates D3 (OD-H1).
2. **The verifier kernel is about 10 pure functions** over scalars and digests, with
   cryptography abstracted as two oracles (`hash`, `sig_ok`). These functions are: chain
   step, head admissibility, certificate quorum, epoch derivation, the domain rule, and the
   RFC 6962 index arithmetic and root recomputation. Every `verify` method in `history/`
   becomes decode → kernel → typed `Verified*` result. Nothing else can construct a
   `Verified*` value.
3. **One interface lemma connects this layer to the kernel:** *a genuine share implies its
   statement holds of the signer's committed prefix, which is a prefix of `C(s)` (G1).*
   Every G10 and G11 law is proved from it, from A-keys and A-crypto, and from one
   further kernel lemma: "every record follows the `Seal` link of the epoch that wrote
   it". No other kernel fact is used.
4. **Deletions in this boundary:**
   - the admission *signature*, which is the last signature checked at acceptance
     (`src/stream/keeper/chain.rs:413-433`);
   - `Statement::Admission`;
   - `Leaf.writer_epoch` and `Leaf.timing`;
   - `Close` and `Delete`, which become `End`;
   - the portable `Checkpoint` digest;
   - `History::consistency` and the `Consistency` proof type;
   - `HeadShare`;
   - opening/keyed genesis;
   - the `Ensemble = [Member; 3]` constants;
   - attestation keys inside stream ensembles (OD-H4).
5. **Consumer findings (RTDB):**
   - RTDB uses `verified_writer_epoch` (17 sites) as if it were current. It is only a
     lower bound, and that must be stated as a law.
   - `independent_of` checks only the two genesis ensembles, so settlement independence is
     under-specified (OD-H5).
   - `VerifiedLeaf.writer_epoch` carries settlement and hand-off checks, so its derivation
     needs a stability law.
   - Consistency proofs, the portable checkpoint digest, `verified_ensemble` and the Seal
     identity are provided, but RTDB never relies on them.

---

## 1. Guarantees this boundary delivers, and its assumptions

### 1.1 Delivered

| G | What this boundary owns | What it only consumes |
| --- | --- | --- |
| **G10** | All five parts: prefix-consistent cuts under one anchor; inclusion proves a digest at a position, with the epoch derived; the chain proves epoch, ensemble and terminal state; verification from `(A, s)` alone, stable across trims, reconfiguration, rotation and retirement; any `f + 1` committers certify without the writer. | G1 (one `C(s)`), G2 (epochs). |
| **G11** | Parts 2–4: the survivor's stored cut verifies; records at or below it are committed; declared loss is the suffix above `max S_k`. Coverage stays a measured bound (OD-8). | G1 for part 1 ("nothing changes after majority loss"). |
| **G7** (verifier half) | `StreamId = H(genesis)` is checked by every verifier; the genesis keys are bound to the roster at its roster link. | Idempotent `create` is the kernel's. |
| **G8** (verifier half) | A verified chain shows `End`; no verified link follows it; every verified head under it has size `= End.at`. | Keeper refusal after `End` is the kernel's. |
| **G4** (verifier half, OD-3) | Every verified ensemble satisfies "no failure domain holds more than `f` members", with zones read from the verified roster. | Keeper enforcement at acceptance and the admission ack are the kernel's. |
| **G5** (certificate half) | `observe` replies carry the keeper's share over its committed head, which replaces `HeadShare` (GL item 7). | Head semantics are the kernel's. |
| **G12** (key source only) | The verified roster is the only source of attestation keys for `stamp` verification. | The stamp protocol is boundary G12's. |

### 1.2 Assumptions (GL §1), and exactly where each is used

- **A-crash, A-store, A-writers:** consumed only through G1 and G2, never directly.
- **A-keys:** for every ensemble that ever governs a link or head, at most `f` of its `n = 2f + 1`
  history keys are stolen, counting theft after the member left. It is used in exactly one
  place: `certificate_has_genuine_signer`.
- **A-crypto:**
  - SHA-256 collision resistance is used for genesis→ID, link digests, Merkle nodes and
    leaves.
  - Ed25519 unforgeability is used for shares.
  - In Lean both are explicit theorem hypotheses, never axioms. This follows the existing
    `CollisionResistant` pattern in `verification/lean/Logkeeper/StreamReconfiguration.lean:436-438`.
- **Not used:**
  - A-loss: G10 holds after the stream is lost.
  - A-domain: G4's *verifier* half is a pure check of labels.
  - A-clock.
  - A-sync: it is needed only for G11 coverage, which is not a law.

---

## 2. Consumer-first derivation

### 2.1 What RTDB actually calls on this surface

RTDB states the whole surface in RTDB §4.11. It wraps `Anchor`, `Cut`, `Inclusion` and
`Archive`, and "RTDB never names keepers, ensembles, keys or signatures". I counted the call
sites with `git grep -c origin/main -- rust ':!rust/crates/journal-logkeeper'`:

| Call | Sites | Need it serves |
| --- | ---: | --- |
| `.cut(` | 162 | Lineage floors, hand-off fence (`db/src/multi.rs:596`), recovery source cut, custody |
| `AuthenticatedCut` | 19 | Recorded cuts (S3), lineage segments |
| `.same_prefix(` | 11 | Recovery source selection, R5 |
| `.inclusion(` | 32 | Settlement, hand-off release (`db/src/multi/handoff.rs:86`), custody attestation |
| `HistoryArchive` | 39 | Portable backup, salvage, lineage export |
| `.survivors(` / `salvage_read` / `salvage_archive` | 19 / 4 / 6 | A8 salvage, RTDB §4.8 R1–R5 |
| `independent_of` | 25 | S2 settlement independence |
| `verified_writer_epoch` | 17 | Hand-off fence and placement checks (`db/src/multi.rs:602`, `server/src/multi/activation/placement.rs:657,774`) |
| `writer_epoch` (leaf field) | 141 | Settlement (`lineage/src/signed.rs:230`), hand-off (`db/src/multi/handoff.rs:86`), backup (`db/src/multi/backup.rs:623`) |
| `.timing` | 34 | Timed Store. This moves to RTDB records under OD-1. |
| `consistency(` | **0** | — |
| `HeadShare` / `head_share` | **0** (direct) | Used indirectly by `multi-backup export` "once its certificate is readable" (RTDB §4.8) |

### 2.2 What RTDB needs that is under-specified today

1. **`verified_writer_epoch` is a lower bound, not the current epoch.**
   - The implementation (`rust/crates/journal-logkeeper/src/history.rs:414-418`) returns
     the tip of `Writer::chain_of`.
   - `chain_of` merges whatever links the reachable keepers serve, with no quorum
     (`src/stream/writer/authority.rs:263-345`).
   - RTDB's hand-off (`db/src/multi.rs:602-609`) is safe anyway. It uses the value only to
     detect a *higher* competing seal, and its own seal at `epoch` is what fences.
   - Nothing states that this is the contract, and a future caller could treat "no higher
     epoch seen" as absence. This draft makes it law **V2b**: the verified chain is a
     *prefix* of the committed chain, so a verified epoch is a lower bound and never
     evidence of absence. OD-H8 makes the doc and name match.
2. **Settlement independence is checked on the genesis ensembles only.**
   - `independent_of` requires distinct journal IDs and disjoint genesis keepers and keys.
     TJ §4.1 says: "Physical fault domains and later roster changes require separate
     checks".
   - RTDB S2 (§4.11) and `verify_settlement(&control_anchor, &application_anchor)` rely on
     the two proofs resting on disjoint trust.
   - After either journal enrolls a shared keeper or key, the anchors still compare
     "independent". Nobody runs the "separate check".
   - **OD-H5:** verification returns the set of keys that actually signed, and settlement
     requires the two sets to be disjoint. This is cheap, and it states the property RTDB
     means.
3. **Leaf epoch semantics.**
   - Settlement compares `verified.writer_epoch` with the authorization's epoch
     (`lineage/src/signed.rs:230`), and hand-off compares it with the release entry's
     epoch.
   - The epoch is derived from the chain (`history/src/proof.rs:277-283`, `Chain::epoch_of`
     at `history/src/chain.rs:395-402`).
   - Two facts are needed and nowhere stated:
     - the derived epoch is the epoch that actually wrote the record (**V5**);
     - every verified cut that covers the position derives the same epoch (**V7**).
4. **Proof stability.**
   - RTDB §4.11 "Failures" says that after a key rotation "the old signatures stay valid
     *while the anchor's chain admits them*". That wording leaves room for later links to
     invalidate stored backups and lineage cuts.
   - The verifier checks `head.size ≤ at(k+1)` against *later* links
     (`history/src/chain.rs:380-386`). So a stored cut re-verified under a longer authority
     faces a new check.
   - **V8** states and proves that this check never fails for a genuinely certified head.
     Proofs are valid forever, under A-keys.
5. **Cold certification.**
   - RTDB `multi-backup export` exports the observed head "once its certificate is
     readable" (RTDB §4.8).
   - Today this goes through `HeadShare` (`src/stream/writer/history.rs:151-170`).
   - G10.5 needs it as a law: completeness **V11**.

### 2.3 What the boundary provides that RTDB never relies on

| Mechanism | Evidence | Verdict |
| --- | --- | --- |
| `Consistency` proof type and `History::consistency` (`history/src/lib.rs:150`, `proof.rs:333-374`) | 0 RTDB sites. `same_prefix` covers R5. | **Delete** the type and the trait method. Keep `merkle::verify_consistency` *inside* `Cut` (`proof.rs:218`). |
| Portable `Checkpoint::digest` and `closed_floor` (`chain.rs:193-225`) | 0 RTDB uses (GL item 14) | **Delete** the digest. `Checkpoint` stays a private verifier cache (`Chain::resume`). |
| `Statement::Admission` and the `Reconfigure.admission` share (`share.rs:44-45`, `chain.rs:39-43`) | Not an RTDB concept. The Lean hand-off uses the joiner's durable *vote*, not a signature: `admission_transfers_prefix` takes `L.voted d vote` (`StreamReconfiguration.lean:397-400`). | **Delete the signature, keep the ack** (GL item 16). The confirmation GL asked for is the Lean statement just cited. |
| `Leaf.writer_epoch` field (`proof.rs:27-33`) | The value is used heavily. The *field* never is: it is derived (`check_epoch`). | **Delete the field**; `VerifiedLeaf.epoch` stays derived. |
| `Leaf.timing` / `Timing` (`proof.rs:13-22`) | 34 `.timing` sites, all of them Timed Store | **Move out** with OD-1. |
| `Seal { proposal, identity }` body | No verifier reads it (`chain.rs:319-324` reads only the epoch) | Kernel decision (G2: the keeper matches the promise). The verifier **ignores** it. |
| `Member.attestation` in every stream ensemble (`TJ §4.3`) | Used only by timed samples. Under G12 `stamp` is stream-free. | **Move to roster entries only** (OD-H4). This removes per-stream `Reconfigure` for attestation-key rotation (TJ §4.10 row 3). |
| `verified_ensemble`, `verified_failure_domains` | 1 and 2 sites (GL) | Ops / delete (GL items 9–10). V10 makes the property an invariant. |
| Keyed opening: `opening.rs`, `opening/*`, the `verify_opening` call inside `JournalChain::genesis` (`chain.rs:471`) | OD-7 | **Move out.** The verifier then has exactly one ID rule. |

---

## 3. Where authentication sits: settling D3 on the merits

TJ §1 item 6 and D3 ("Authentication is always on … one signature per keeper round") place
signing inside the keeper's WAL round, *before replies* (`src/stream/keeper/round.rs:1-5`).
Two signature checks still sit on the acceptance path:
- the `Reconfigure` admission share (`src/stream/keeper/chain.rs:410-433`);
- timed evidence (`src/stream/keeper/state.rs:523`, `keeper/timed.rs:616`).

The design space has three points:

| Option | Description | Verdict |
| --- | --- | --- |
| **(I) In the protocol** (today) | Signatures are made in the round before replies. Acceptance verifies the admission and the timed evidence. | It couples A-crypto into kernel acceptance, and G1–G9 then need a crypto hypothesis. Nothing requires this: the admission's durability content is the ack (Lean, above), and timed evidence leaves with OD-1. |
| **(L) Pure on-demand layer** | Keepers sign only when asked, after the fact. Nothing is piggybacked or stored. | **Fails G11.** After majority loss, no `f + 1` members can sign, so a lone survivor holds no certificate. Leaves must also outlive trims (G6, RTDB I4), so the keeper keeps the ledger regardless. |
| **(A) Layer over committed state, delivered in-band** | Acceptance and commit read no signature. `attest` is a pure selection of statements over committed state, plus one batched signature. Shares ride replies, piggybacks and `observe`. Keepers store the newest certified head opaquely. | **Recommended (OD-H1).** G1–G9 are proved with no crypto, and G10 and G11 rest on one interface lemma. G11 works: certificates reach every member during normal operation. |

Under (A), the keeper keeps:
- the leaf ledger (G6 and I4 force it);
- the newest certified head and every link certificate, stored without verification
  (unchanged, TJ §7, "Keepers store it without verifying it");
- one round signature per WAL round, a batching device.

Under (A), the keeper loses:
- every signature check on the acceptance path;
- the timed signatures;
- `HeadShare`.

**Signing off the reply path (OD-H2).**
- Signing before replies is not needed for safety. Statements concern state that is
  already durable and committed.
- Moving `sign` after reply dispatch removes one Ed25519 signature (about 20 µs, TJ §4.4
  "Cost") from every round's reply latency. The round's shares then ride the next reply,
  the next piggyback or an `observe`.
- Cost: certification lags by one more round. Cut latency is bounded by
  `certify_interval` (10 ms, D6) anyway, and salvage coverage is a measured bound (OD-8).

**Always on (D3) stays.**
- RTDB deleted every per-stream authentication probe (`supports_lineage`,
  `require_authenticated`; RTDB §1, §4.11). A per-stream mode would make S1 and R-G6
  conditional again.

---

## 4. The minimal kernel

### 4.1 State

Verifier state, a value with no I/O:

```
Roster      = Map<KeeperId, { key: Key, zone: Zone, attestation: Key }>      // OD-H4: attestation only here
Member      = { keeper: KeeperId, key: Key }                                  // no attestation field
ChainState  = { stream, index: LinkIndex, digest: Digest, ensemble: [Member; n],
                epoch: Epoch, at: Lsn, ended: bool }                          // replaces Checkpoint (chain.rs:193-204)
Chain       = Vec<ChainState>                                                 // states[0] = genesis or a trusted resume point
JournalState= { chain: Chain, rosters: Vec<Roster> }                          // as JournalChain (chain.rs:409-414)
```

Keeper attest state. This is derived committed state and holds nothing new:

```
CommittedView = { head: Lsn, chain_head: LinkIndex, root_through_head: Option<Digest>,
                  member_key_at(chain_head): Option<Key>, signed: (Lsn, LinkIndex) }
```

### 4.2 Statements (two kinds)

```
Statement = Head { stream, size: u64, root: Digest, link: LinkIndex, digest: Digest }   // "logkeeper/head\0"
          | Link { digest: Digest }                                                      // "logkeeper/link-commit\0"
Leaf      = { stream, at: Lsn, payload_sha256: Digest }                                  // "logkeeper/leaf\0" (new format)
```

`Statement::Admission` is deleted.
- The proof of key possession at enrollment becomes an ops-tool check. Its separate domain,
  `"logkeeper/possession\0"`, is never accepted by a proof verifier (OD-H7).
- Possession is not needed for soundness. A key nobody holds cannot forge, and a key an
  attacker holds is counted by A-keys.

### 4.3 Links (kernel kinds, as the verifier sees them)

```
Link n ≥ 1 = "logkeeper/link\0" ‖ stream ‖ index ‖ previous ‖ epoch ‖ at ‖ kind ‖ body
  1 Seal        body = proposal ‖ identity          (verifier ignores the body)
  2 Reconfigure body = slot ‖ Member ‖ roster_link   (no admission share; roster_link names the journal link the key/zone come from)
  3 End         body = (empty); at = final size      (replaces Delete=3 and Close=6, OD-4)
  4 Roster      body = keeper ‖ Option<{Member, zone, attestation}>   (journal stream only; None = retire; OD-H3)
```

### 4.4 Primitives: exact signatures

**Keeper side.** There is one primitive. Its pure half is in `src/stream/keeper/chain.rs`, and
its crypto half is in `history/src/share.rs`.

```rust
/// Pure: the statements this keeper may sign now. Precondition-free; output ⊆ facts of `view`.
pub(crate) fn attest(view: &CommittedView, chain: &KeeperChain, me: KeeperId) -> Vec<(Statement, Key)>;
/// Shell (crypto): one signature per key over the RFC 6962 root of the statements, one share each.
pub fn sign_round(signer: &Signer, keeper: KeeperId, statements: &[Statement]) -> Vec<Share>;   // unchanged, share.rs:166
```

**Verifier kernel.** This is the new module `history/src/kernel/`. Every function is pure and
total, and cryptography enters only as already-computed values (`sig_ok: bool`, digests):

```rust
// certificate.rs
pub fn certified(members: &[KeeperId], signers: &[KeeperId], sig_ok: &[bool], f: usize) -> bool;
//   ≥ f+1 shares, signers pairwise distinct, every signer ∈ members, every sig_ok. Generic n = 2f+1.

// chain.rs
pub fn link_step(s: &ChainState, link: &LinkFields, link_certified: bool,
                 incoming: Option<(Member, Zone)>, zones_after: &[Zone], f: usize) -> Option<ChainState>;
//   !s.ended ∧ index = s.index+1 ∧ previous = s.digest ∧ at ≥ s.at ∧ link_certified
//   ∧ Seal ⇒ epoch > s.epoch ; Reconfigure/End/Roster ⇒ epoch = s.epoch
//   ∧ Reconfigure ⇒ one slot, incoming ∈ roster(roster_link) with that key, domain_ok(zones_after, f)
//   ∧ End ⇒ ended := true
pub fn head_fits(state_k: &ChainState, next_at: Option<Lsn>, size: u64, root_is_empty: bool) -> bool;
//   size ≥ state_k.at ∧ (size = 0 ⇔ root_is_empty) ∧ (next_at = Some(a) ⇒ size ≤ a)
//   ∧ (state_k.ended ⇒ size = state_k.at)
pub fn epoch_of(ats: &[Lsn], epochs: &[Epoch], at: Lsn) -> Option<Epoch>;   // epoch of last state with state.at < at

// roster.rs
pub fn domain_ok(zones: &[Zone], f: usize) -> bool;                          // no zone occurs more than f times
pub fn roster_step(r: &Roster, keeper: KeeperId, entry: Option<Enrolled>) -> Option<Roster>;

// merkle.rs (index arithmetic and recomputation; `node`/`leaf` hashing passed in)
pub fn split(size: u64) -> u64;                                               // largest power of two < size
pub fn root_from_path(index: u64, leaf: Digest, size: u64, path: &[Digest]) -> Option<Digest>;
pub fn consistency_roots(earlier: u64, later: u64, path: &[Digest]) -> Option<(Digest, Digest)>;
```

**Typed results.** They have private constructors, so only the kernel's composition can produce
them:

```rust
pub struct VerifiedChain   { chain: Chain, signers: BTreeSet<Key> }            // OD-H5: signers
pub struct VerifiedCut     { stream, end: Lsn, root: Digest, chain: VerifiedChain }
pub struct VerifiedLeaf    { stream, at: Lsn, epoch: Epoch, payload_sha256: Digest }
pub fn verify_authority(a: &Anchor, s: StreamId, auth: &Authority) -> Result<VerifiedChain, ProofError>;
pub fn verify_cut(a: &Anchor, c: &Cut) -> Result<VerifiedCut, ProofError>;
pub fn verify_inclusion(a: &Anchor, i: &Inclusion) -> Result<VerifiedLeaf, ProofError>;
pub fn verify_archive(a: &Anchor, ar: &Archive) -> Result<VerifiedCut, ProofError>;
pub fn verify_survivor(a: &Anchor, k: KeeperRef, c: &Cut) -> Result<Survivor, ProofError>;   // = verify_cut + tag
```

The shell (`history/src/{share,proof,chain,genesis,archive,encoding}.rs`) does only three
things:
1. decode canonical bytes;
2. call `ring` for SHA-256 and Ed25519, turning each share into a `sig_ok` bit and each
   path into digests;
3. fold kernel functions over the links and leaves.

It decides nothing on its own.

### 4.5 Deleted, merged or moved by this boundary

| Item | Where today | Verdict |
| --- | --- | --- |
| Admission signature at acceptance | `keeper/chain.rs:410-433`, `history/src/chain.rs:326-348`, `share.rs:44-45` | **Delete**. The ack stays (kernel). |
| Timed evidence signature checks | `keeper/state.rs:523`, `keeper/timed.rs:616`, `proof.rs:13-22` | **Move out** (OD-1). |
| `Close`, `Delete`, `closed_floor`, `deleted` | `chain.rs:44-47,202-203,309-318,377` | **Merge** into `End`, with the verifier rule in `head_fits`. |
| `Enroll` + `Retire` | `chain.rs:48-51,355-363` | **Merge** into one `Roster` link kind (OD-H3). |
| `HeadShare` request and reply | TJ §7, `writer/history.rs:151-170` | **Fold** into `observe` replies (G5). |
| `History::consistency`, `Consistency` | `lib.rs:150`, `proof.rs:333-374` | **Delete**. |
| `Checkpoint::digest`, portable format (D4) | `chain.rs:207-225` | **Delete**. The cache stays private. |
| `CERTIFICATE_SIGNERS = 2`, `MAX_SHARES = 3`, `slot >= 3`, `[Member; 3]`, `[String; 3]` | `share.rs:24`, `share.rs:245`, `chain.rs:334`, `authority.rs:382` | **Generalize** to `f` (OD-2). |
| `verify_opening` in genesis check, `namespace_genesis`, `opening*` | `chain.rs:471`, `genesis.rs:107-162`, `opening.rs`, `opening/` | **Move out** (OD-7). |
| `Member.attestation` | `genesis.rs:21-26`, TJ §4.3 | **Move** to the roster entry (OD-H4). |
| `Leaf.writer_epoch`, `Leaf.timing`, `Leaf::valid` epoch check | `proof.rs:27-46` | **Delete** the fields. The epoch is derived by `epoch_of`. |
| `verified_failure_domains`, `preserves_failure_domains`, `distinct` | `writer/authority.rs:382-401` | **Delete**. `domain_ok` sits inside `link_step` and the genesis check. |
| `certified_statement_is_committed` (Lean) | `StreamReconfiguration.lean:188-198` | **Retire**. Its conclusion is a hypothesis; V1 replaces it with a modeled `attest`. |

---

## 5. Core laws (ready to become Lean theorems)

### 5.1 Model parameters

- `C : Stream → List Entry` is the committed entry sequence (Kernel, G1).
- `committedOn k s` is keeper `k`'s committed prefix.
- `records`, `links`, `ats`, `ensembleAt`, `rosterAt` and `writerEpoch` are functions of
  `C s`.
- `mth : List Digest → Digest` is the RFC 6962 tree hash.
- `Issued k m` means keeper `k` ran `attest` and emitted statement `m`.
- Crypto is `Signed key msg`, with `stolen : Key → Prop`.

### 5.2 Hypotheses

These are theorem parameters, never axioms:

| Name | Statement | Source |
| --- | --- | --- |
| `G1` | `∀ k s, committedOn k s <+: C s` | Kernel export |
| `E` (seal precedes) | `∀ s p, p ≤ (records (C s)).length → writerEpoch (C s) p = epochOf (ats (C s)) (epochs (C s)) p` | Kernel export (see §5.4) |
| `AttestSound` | `Issued k m → HoldsOf (committedOn k s) m` | Keeper interface lemma (Verus `stream_chain`, §6) |
| `Unforgeable` | `Signed key msg → ¬ stolen key → Issued (owner key) msg` | A-crypto |
| `AKeys f` | `∀ s j, ((ensembleAt (C s) j).map key).countP stolen ≤ f` and `(ensembleAt (C s) j).length = 2f+1` | A-keys |
| `NoCollision H X` | `H` is injective on the finite set `X` of inputs built during commitment and verification | A-crypto, same pattern as `CollisionResistant` (`StreamReconfiguration.lean:436`) |

### 5.3 Laws

`ok` means the pure verifier returned `Ok`. `s` is the stream the proof names.

- **V1 certificate soundness.**
  `certified E stmt shares = ok → AKeys f → Unforgeable → ∃ k ∈ E, Issued k stmt`.
  This generalizes `certificate_has_genuine_signer` (`StreamReconfiguration.lean:173`) from
  `Majority` over three to `f + 1` of `2f + 1`, using `JournalRefinement.Majority`
  (`JournalRefinement.lean:11`).
- **V2 authority soundness.**
  `verifyAuthority A s auth = ok ch →`
  - (a) `ch.links <+: links (C s)`;
  - (b) `∀ j ≤ ch.tip, ch.ensemble j = ensembleAt (C s) j ∧ ch.epoch j = epochAt (C s) j ∧ ch.ended j = endedAt (C s) j`.

  Corollary **V2b (lower bound):** `ch.epoch ch.tip ≤ currentEpoch (C s)`. A verified chain
  never proves that no later link exists. The proof is by induction on links, from V1 for
  each link certificate, `NoCollision` for link digests and for genesis→ID (Lemma 3:
  `one_genesis_per_stream`, `StreamReconfiguration.lean:443`), and the journal chain first
  (roster).
- **V3 head soundness.** `verifyHead ch cert = ok h →`
  - `h.size ≤ (records (C s)).length`;
  - `h.root = mth (leafHashes (C s) |>.take h.size)`;
  - `CutOK (ats (C s)) h.size h.link`.

  This follows from V1, `AttestSound` (the signer's committed `(head, chain_head)`) and G1.
  `CutOK` is the existing definition (`StreamReconfiguration.lean:147`).
- **V4 cut soundness.**
  `verifyCut A c = ok r → r.root = mth ((leafHashes (C s)).take r.end) ∧ r.end ≤ (records (C s)).length`.
  This follows from V3 and Merkle consistency soundness (V-M2).
- **V5 inclusion soundness.** `verifyInclusion A i = ok v →`
  - `sha (record (C s) v.at) = v.payload_sha256`;
  - `v.epoch = writerEpoch (C s) v.at`.

  This follows from V4, V-M1, `NoCollision` on leaves, `E`, and V2(b) for the seal intervals
  through `h.link`. It needs `epoch_of` to be defined for every `at ≤ size`. That holds
  because `at ≤ size ≤ at(k+1)` (V3), so the interval is in the chain.
- **V6 no-fork (TJ §4.8 theorem).** `verifyCut A c₁ = ok r₁ → verifyCut A c₂ = ok r₂ → c₁.stream = c₂.stream →`
  - `r₁.end ≤ r₂.end → r₁.root = mth (… take r₁.end)`, and the same for `r₂`, both over the one
    `C s`;
  - the two authorities agree on every index both hold.

  This is an immediate corollary of V4 and V2(a). Lemmas 1–5 of TJ §4.8 become:
  - Lemma 1 = G1 (imported);
  - Lemma 2 = V1;
  - Lemma 3 = V2;
  - Lemma 4 = V3;
  - Lemma 5 = V3 together with `head_under_link_is_bounded` (`StreamReconfiguration.lean:156`).
- **V7 epoch stability.** Take two verified chains `ch₁` and `ch₂` of `s`, and any `at` with
  `at ≤ size` of a verified head under each. Then `epoch_of ch₁ at = epoch_of ch₂ at`. This
  is a pure corollary of V2 and V3, and it is what settlement and hand-off need (§2.2.3).
- **V8 proof stability.**
  `verifyCut A ⟨…, auth⟩ = ok → verifyAuthority A s auth' = ok → auth.links <+: auth'.links → verifyCut A ⟨…, auth'⟩ = ok`,
  and the same for inclusion and archive. This needs V3's `CutOK` bound against the
  *committed* next link: a genuine head under `k` has `size ≤ at(k+1)`. Rotation, retirement
  and later theft (counted by A-keys) never invalidate a stored proof (§2.2.4).
- **V9 end is terminal.** If `ch.ended j`:
  - there is no `ch'` with `verifyAuthority = ok` and a link `j + 1`;
  - every verified head under `j` has `size = at j`;
  - every verified cut has `end ≤ at j`.

  The last part is pure and uses only `link_step` and `head_fits`.
- **V10 domain rule.** `verifyAuthority A s auth = ok ch → ∀ j, domain_ok (zones (ch.ensemble j)) f`.
  This is pure: the genesis check and `link_step` both enforce it.
- **V11 completeness (G10.5).** Suppose `f + 1` distinct members of `ensembleAt (C s) k` each
  `Issued (Head ⟨s, size, mth(...), k, d k⟩)` with honest round paths, and `CutOK` holds.
  Then the assembled certificate gives `verifyHead = ok`, and `verifyCut` at any
  `end ≤ size`, using paths from `merkle::path` and `consistency`, gives `ok`. This is what
  makes the writer-free observe-share assembly a guarantee rather than a hope.
- **V12 salvage (G11.2–4).**
  - Let `S = {(k, c) | verifySurvivor A k c = ok}`. Then:
    - `∀ (k, c) ∈ S, c.end ≤ (records (C s)).length`;
    - for each `p ≤ c.end`, a record `b` with `sha b = leafAt(archive k) p` *is* `record (C s) p`.
  - `declaredLoss = (records (C s)).drop (max {c.end | (_, c) ∈ S})`.

  This is a corollary of V4 and V5. A G11 coverage theorem is explicitly **not** claimed
  (OD-8).
- **V13 attest precondition.** This is the keeper's half, the source of `AttestSound`:
  - `attest view chain me` emits `Head(size, root, k, d)` only if all of these hold:
    - `(size, k) = (view.head, view.chain_head)`;
    - `me ∈ ensemble(k)` with the signing key;
    - `root = mth(own leaves 1..size)`;
    - `CutOK`.
  - It emits `Link(d n)` only if `n ≤ view.chain_head` and `me ∈ ensemble(n-1)`.

  `HoldsOf` is then immediate from the definitions.

Merkle laws (in `Attest/Merkle.lean`):
- **V-M1 inclusion soundness.**
  `verifyInclusion i leaf n root path → NoCollision node X → root = mth L → L.length = n → L[i-1] = leaf`.
- **V-M2 consistency soundness.**
  `verifyConsistency m n r₁ r₂ path → r₂ = mth L → NoCollision → r₁ = mth (L.take m)`.
- **V-M3 completeness.**
  - `verifyInclusion i (L[i-1]) n (mth L) (path L i) = true`;
  - likewise for consistency.
- **V-M4 split.** `0 < split n < n ≤ 2 * split n` for `n ≥ 2`, and `split n` is a power of
  two. This is the RFC 6962 `k`.

### 5.4 The kernel lemma this boundary imports (for the kernel boundary to prove)

**E (seal precedes).**
- Statement: in `C s`, every record at position `p` follows the `Seal` link of the epoch
  that wrote it, with no other `Seal` link in between.
- Consequence: `writerEpoch p` is the epoch of the last link with `at < p`.
- Why it holds:
  - A proposer's first entry in its epoch is its `Seal` link (TJ §4.5 rule 1: "A `Seal`
    link must match the promised epoch").
  - An adopted history is adopted with that link, because ranking is prefix order
    (`rank_is_prefix_order`, `StreamReconfiguration.lean:85`).
  - Records follow their `Seal` in entry order.
- What it replaces: this is what lets G-list item 17 delete `Leaf.writer_epoch` without
  losing V5.

### 5.5 Lean model structure

New namespace `Logkeeper.Attest`, layered as GL §3 says: `Kernel` ← `Attest` ← `Time`.

| File | Contents |
| --- | --- |
| `Logkeeper/Attest/Interface.lean` | The kernel exports as a structure of hypotheses: `C`, `committedOn`, `G1`, `E`. Today they are instantiated from `StreamReconfiguration.committed_entries_agree_across_reconfiguration` and `committed_links_agree`; later from `Kernel` once boundary 1 lands. |
| `Logkeeper/Attest/Crypto.lean` | `Signed`, `stolen`, `Unforgeable`, `AKeys f`, `NoCollision`. |
| `Logkeeper/Attest/Merkle.lean` | `mth`, `split`, `path`, `verifyInclusion`, `verifyConsistency`, V-M1…M4 (executable `def`s). |
| `Logkeeper/Attest/Chain.lean` | `ChainState`, `linkStep`, `headFits`, `epochOf`, `domainOk`, `certified`, `rosterStep`, `verifyAuthority`, `verifyCut`, `verifyInclusion`, `verifyArchive` (executable). |
| `Logkeeper/Attest/Soundness.lean` | V1–V11, V13. |
| `Logkeeper/Attest/Salvage.lean` | V12. |
| `Logkeeper/Attest/Exec.lean` | A `#eval` driver that reads proof bytes, for differential tests (§7). |

Existing Lean files:

| File | Fate |
| --- | --- |
| `StreamReconfiguration.lean` §§ entries, rank, committed agreement, hand-off, admission (`:24-135`, `:200-420`) | **Keep in Kernel.** Generalizing `majority_of_three` and `two_copies_after_change` to `n` is boundary 1's job. |
| `StreamReconfiguration.lean` `CutOK`, `head_under_link_is_bounded`, `head_past_link_commits_it` (`:145-170`) | **Move** to `Attest/Chain.lean` unchanged. They are the V3 and V8 bound. |
| `certificate_has_genuine_signer` (`:173`) | **Restate** in `Attest/Soundness.lean` over `f + 1` of `2f + 1` (V1). |
| `certified_statement_is_committed` (`:188`) | **Retire**. Replaced by V1 + V13. |
| `one_genesis_per_stream`, `fresh_nonce_gives_fresh_id` (`:443-450`) | **Move** to `Attest/Chain.lean`. |
| `mayCreate`, `deleted_id_is_never_recreated` (`:452-464`) | **Retire**. Replaced by V9 plus kernel G8 (`End`). |
| `Kernel.lean`, `StreamReplacement.lean` | **Retire** (GL items 24–25). |
| `JournalRefinement.Majority` | **Keep**. V1 uses it. |

---

## 6. Rust shape, Verus laws and the Verus-to-Lean link

### 6.1 Verified kernel versus shell

| Layer | Files | Size target | Verified by |
| --- | --- | --- | --- |
| Verifier kernel (pure, scalar or digest level) | new `history/src/kernel/{mod,certificate,chain,roster,merkle}.rs` | ~400 lines | Verus area `history_kernel` (new) |
| Verifier shell (decode, `ring`, fold) | `history/src/{share,chain,proof,genesis,archive,encoding}.rs`, `merkle.rs` paging | Shrinks: `opening*` (~1,000 lines), `Consistency`, `Timing` and `Checkpoint::digest` leave | Unit tests, differential tests (§7), fuzz of `decode`. Encoding round-trip laws are a later Verus area, like `stream_wal`. |
| Keeper attest (pure) | `src/stream/keeper/chain.rs` (`signed_size`, `may_sign_head`, `may_sign_link`, `publication_cut`) and new `attest` | Existing | Verus `stream_chain` (exists, `verification/verus/stream_chain/area.json`) |
| Keeper attest shell | `src/stream/keeper/round.rs` (statement collection, `sign`, `attach`) | Unchanged size. `admission()` leaves. | Keeper tests |
| Async history shell | `src/stream/writer/history.rs`, `writer/certify.rs`, `writer/authority.rs` | `first_verified`, `cut_under`, `survivors_of`, `salvage_*`. It loses `consistency_of`, `head_shares` (→ observe) and `verified_failure_domains`. | Writer tests, simulation |

**Structural rule for the shell** (Rust visibility, checked by review and by
`cargo doc --document-private-items` grep in CI):
- `Verified*` constructors are `pub(crate)` inside `history::kernel`.
- The `History` trait returns only `Verified*` values or wrappers around them.

So "every proof returned is verified" (TJ §10.2) becomes a type fact, not a convention.

### 6.2 Verus laws (`verification/verus/history_kernel/laws.rs`)

| Law | Function |
| --- | --- |
| `a_certificate_needs_f_plus_one_distinct_members` | `certified` |
| `an_outsider_or_duplicate_share_rejects_the_certificate` | `certified` |
| `a_link_continues_its_predecessor` (index + 1, previous digest, `at` monotone) | `link_step` |
| `a_seal_raises_the_epoch_and_nothing_else_changes_it` | `link_step` |
| `nothing_follows_an_end` | `link_step` |
| `a_reconfigure_changes_one_slot_and_keeps_the_domain_rule` | `link_step`, `domain_ok` |
| `a_head_covers_its_link_and_ends_where_the_next_begins` | `head_fits` |
| `a_head_under_an_end_is_the_final_size` | `head_fits` |
| `an_empty_root_is_exactly_size_zero` | `head_fits` |
| `a_record_belongs_to_the_last_link_strictly_before_it` | `epoch_of` |
| `no_domain_holds_more_than_f` | `domain_ok` |
| `a_retired_keeper_leaves_the_roster` / `a_keeper_id_is_never_reused` | `roster_step` (mirrors `Roster::enroll`'s reuse check, `genesis.rs:193-200`) |
| `split_is_the_largest_power_of_two_below` | `split` |
| `a_path_recomputes_the_spec_root` (with `node` as an uninterpreted `spec fn`) | `root_from_path` |
| `a_consistency_path_recomputes_both_spec_roots` | `consistency_roots` |
| `a_produced_path_verifies` (completeness) | `merkle::path` and `root_from_path` |

`stream_chain` keeps its current laws (`laws.rs:6-73`) and adds:
- `a_keeper_attests_only_its_committed_cut` (the composed `attest`);
- `a_keeper_never_zeroizes_a_key_its_chains_name` (`may_zeroize`, TJ §4.10 hygiene).

It drops `admit-short-tail`'s signature aspect: `may_admit` stays as the ack rule.

### 6.3 Verus-to-Lean equivalences (`verification/link`)

| Equivalence | Verus spec | Lean definition |
| --- | --- | --- |
| `link_certified` | `certified` | `Attest.certified` |
| `link_link_step` | `link_step` | `Attest.linkStep` |
| `link_head_fits` | `head_fits` | `Attest.headFits` |
| `link_publication_cut` | `publication_cut` (keeper) | `Attest.CutOK`. This closes the gap noted in `verus/stream_chain/README.md`: "until it lands the laws have no Lean counterpart". |
| `link_epoch_of` | `epoch_of` | `Attest.epochOf` |
| `link_domain_ok` | `domain_ok` | `Attest.domainOk` |
| `link_split`, `link_inclusion_ranges`, `link_consistency_ranges` | merkle | `Attest.Merkle.*` |
| `link_signed_size`, `link_may_sign_head`, `link_may_sign_link` | keeper `chain.rs` | `Attest.MayAttestHead/Link` (V13) |

**Risk.** `link_step` takes digests and `Member`s. The translator maps scalars, `Seq` and
`Ordering` (`verification/link/README.md` "Representations"). Two options:
- Extend `mappings.py` and `Bridge.lean` with `[u8; 32]` as `Vector UInt8 32` and a
  `Member` projection.
- Keep `link_step`'s Verus signature scalar, passing digest equality as `bool`, as
  `stream_chain` already does (`previous_matches: bool`).

**Recommend the scalar form.** It needs no bridge growth.

---

## 7. Evidence besides proofs

1. **Trace replay of attest events.**
   - The seeded simulator (`seeded_stream_journal`, `seeded_reconfiguration`,
     `seeded_keeper_loss_repair`; TJ §16) records every `Issued(k, statement)` with `k`'s
     committed view.
   - `verification/lean/run_stream_traces.py` and `StreamTrace.lean` check V13 per event,
     plus `HoldsOf (C s)` against the simulator's oracle history.
   - The simulator also records every certificate a writer forms and every stored certified
     head, and checks each against V4.
   - This closes the TJ §18 gap: "no `certified head piggybacked` or `lone survivor salvage`
     event yet".
2. **Majority-loss salvage scenario.** In simulation, kill `f + 1` members at random points.
   - Every survivor's stored cut verifies (V12).
   - `max S_k` is at most the oracle head.
   - Records served through `salvage_read` match the archive leaves.
   - Coverage (`oracle head - max S_k`) is reported as a measured distribution for OD-8.
3. **Key-theft adversary.**
   - A simulated thief holds `f` keys of each ensemble, plus every key of members after
     they leave.
   - It receives every share that is ever emitted, including shares for suffixes a later
     epoch superseded.
   - It tries every combination of stolen and genuine shares to certify a head or link that
     is not in the oracle `C(s)`.
   - The verifier must reject all of them. This makes TJ §4.4's "why sign the committed
     head" argument mechanical.
4. **Differential verifier.**
   - `Attest/Exec.lean` (an executable `verifyCut`, `verifyInclusion` and `verifyArchive`
     with SHA-256 via FFI or a test-vector table) and the Rust verifier run on the same
     corpus: honest proofs from simulation, plus mutated proofs (bit flips per field,
     dropped shares, swapped paths, links reordered).
   - The two must agree on accept/reject for every input. New file:
     `history/tests/differential.rs`.
5. **TLC.** Add a `theft` scenario to `verification/119-stream-journal/StreamJournal.tla`:
   - shares are model values;
   - a thief holds fewer than a majority;
   - invariant `NoFork` over certified heads.

   Its negative control `sign-accepted-tail` must find a fork.
6. **Negative controls.** Each is a mutation that must fail the named law (Verus, Lean or
   simulation), declared in `area.json`, `controls.json` or the trace checker:

| Control | Mutation | Must fail |
| --- | --- | --- |
| `threshold-f` | `certified` accepts `f` shares | `a_certificate_needs_f_plus_one…`, V1, theft sim |
| `duplicate-signer` | Drop the distinctness check (`share.rs:228-233`) | Same |
| `outsider-share` | Accept a signer not in `ensemble(k)` | `an_outsider…`, theft sim |
| `no-next-link-bound` | Drop `size ≤ next.at` (`chain.rs:380-386`) | `a_head_…ends_where_the_next_begins`, V8, theft sim (old-ensemble keys certify past a change) |
| `head-below-link` | Drop `size ≥ state.at` | `head_fits` law |
| `seal-not-raising` | Allow `epoch ≤ state.epoch` for `Seal` | `a_seal_raises…`, V7 |
| `link-after-end` | Drop the `ended` check | `nothing_follows_an_end`, V9 |
| `end-head-short` | Drop `size = at` under `End` | `a_head_under_an_end…` |
| `epoch-of-inclusive` | `state.at ≤ at` instead of `<` (`chain.rs:397`) | `a_record_belongs_to_the_last_link_strictly_before_it`, V5, trace replay (the record at `Seal.at` belongs to the previous epoch) |
| `domain-f-plus-one` | `domain_ok` allows `f + 1` | `no_domain_holds_more_than_f`, V10 |
| `split-off-by-one` | `split` returns `≤ n` | `split_is_the_largest…`, V-M4, differential |
| `path-swap` | Swap left and right in `root_from_path` | `a_path_recomputes…`, differential |
| `genesis-no-hash` | Skip `genesis.stream_id() == stream` (`chain.rs:468`) | Differential (a forged genesis accepted), V2 |
| `sign-accepted-tail` | Existing `stream_chain` control | Existing law, theft sim, TLC `theft` |
| `attest-outsider` | Existing `sign-head-as-outsider` | Existing law, trace replay V13 |
| `store-uncertified-head` | The keeper serves reads above its head without the root match (TJ §9) | Salvage sim: divergent suffix served |

---

## 8. Implementation steps (ordered; file ownership; acceptance gates)

Each step has one owner set of files. Steps H1 and H2 can run in parallel, and H3–H8 depend as
noted. Builds are run by the implementers, not by this draft.

| Step | Owns (exclusive) | Work | Acceptance gate |
| --- | --- | --- | --- |
| **H1. Lean Attest model** | `verification/lean/Logkeeper/Attest/*.lean` (new); the moved sections of `StreamReconfiguration.lean`; `verification/lean/Logkeeper.lean` imports; new `verification/lean/run_attest_controls.py` | §5.5. V1–V13 and V-M1…M4 with `Interface` as hypotheses. | `lake build` is clean. `#print axioms` for every V-theorem shows only `propext`, `Classical.choice`, `Quot.sound`. `run_attest_controls.py` applies each Lean-side control from §7 (mutated `def`) and sees the named theorem fail. |
| **H2. History kernel extraction and deletions** | `history/src/**` | Create `history/src/kernel/`. Route `Chain::extend_with`, `verify_head`, `verify_shares`, `epoch_of` and the merkle verify functions through it. Delete the items in §4.5 (Admission, Close/Delete→End, Enroll/Retire→Roster, opening, `Consistency`, `Checkpoint::digest`, `Timing`, `Leaf.writer_epoch`, attestation in `Member`). Generic `f`. `Verified*` typed results with signer sets. | `cargo test -p journal-history`. Every existing negative test in `history/src/tests.rs` is ported or deliberately removed, with a reason. New tests cover each §7 control as a Rust negative test. |
| **H3. Verus `history_kernel`** | `verification/verus/history_kernel/{area.json,laws.rs,proof.rs,README.md}`; `verification/verus/run.py` registration | §6.2 laws over `history/src/kernel/*.rs`. | `python3 verification/verus/run.py … history_kernel` passes `min_verified_functions`. Each control in `area.json` fails exactly at its declared law. |
| **H4. Link** (after H1, H3) | `verification/link/{specs.json,Equivalences.lean,inventory.md,controls.json}`; `mappings.py` only if the scalar form is rejected | §6.3 equivalences. | `python3 verification/link/run.py` passes. Each new equivalence has a comparison-flip control and an omitted-conjunct control that fail. |
| **H5. Keeper attest** (after H2) | `src/stream/keeper/{chain.rs,round.rs,rules.rs}`; `src/stream/{wire.rs,codec.rs}`; `verification/verus/stream_chain/*`; `verification/check_journal_wire.py` tables | Remove the admission verification at acceptance (`chain.rs:410-433`) and `round::admission`'s signature. Add `attest` (pure). The `observe`/`Check` reply carries the keeper's head share. Delete `HeadShare`. Sign after reply dispatch if OD-H2 (a) is chosen. | `stream_chain` Verus and its controls pass (including the 2 new laws). The wire-table check passes. A `grep` gate shows no `verify(` call in `src/stream/keeper/{rules,chain,state}.rs` outside `Join` and offline tools. |
| **H6. Writer history shell** (after H2, H5) | `src/stream/writer/{history.rs,certify.rs,authority.rs}` | Thin `History` over `Verified*`. Cold certification uses observe shares. Delete `consistency_of`, `head_shares`, `verified_failure_domains` and `preserves_failure_domains`. Document `verified_writer_epoch` as a lower bound (OD-H8). | `writer::tests::{certify,history}` pass. The conformance suite passes. A new test shows a stored archive and cut still verifying after rotation, retirement and `End` (V8). |
| **H7. Evidence** (after H5, H6) | `src/stream/keeper/simulation/*` (attest event hook); `verification/lean/run_stream_traces.py`, `StreamTrace.lean`; `history/tests/differential.rs`; `verification/lean/Logkeeper/Attest/Exec.lean`; `verification/119-stream-journal/{StreamJournal.tla,run.py,EXPECTED.md}` (`theft`) | §7 items 1–5. | Seeds `0..N`, with N set by CI (TJ §12.5), are clean. Every §7 control fails as declared. The differential corpus shows 0 disagreements. TLC `theft` holds, and its control produces a fork. |
| **H8. Docs** (last) | `verification/target-journal.md` §§1, 4, 9, 10.2, 16, 17 (D3, D4, D8), 18; `verification/formal-inventory.md` | Replace TJ §4.6 with the kernel algorithm, including `End`, which closes GL §6 "Close drift". Add FI rows V1–V13 and V-M1…M4 with their status. Fix FI's Verus count (8 areas, plus `history_kernel`). | The doc check (`check_journal_wire.py`) passes. Every FI row names a theorem, law or trace that exists. |
| **H9. RTDB** (RTDB-owned, after H6) | RTDB `rust/crates/journal-logkeeper/src/history.rs`, `lineage/src/signed.rs` | Drop `Timing` (with OD-1), `Consistency`, `verified_ensemble`. Use signer sets for S2 if OD-H5 is chosen. | RTDB's own gates. This draft does not touch RTDB. |

**Cross-boundary dependencies:**
- `End` and generic `n` come from the kernel boundary (G8, OD-2).
- The roster attestation key for `stamp` comes from the time boundary (G12, OD-1, OD-10).
- `E` and `G1` are Kernel exports. Until boundary 1 lands its `Kernel` namespace,
  `Attest/Interface.lean` instantiates them from `StreamReconfiguration`.

---

## 9. Owner decisions

**OD-H1. Where authentication sits (restates D3 and TJ §1 item 6).**
- (a) Keep D3 as built: signing in the round, and signatures checked at acceptance
  (admission, timed evidence).
- (b) A pure on-demand layer.
- (c) A layer over committed state, delivered in-band: no signature on any acceptance
  path, always on.

**Recommend (c).** (b) fails G11, because a minority cannot certify. (a) puts A-crypto
into kernel acceptance for no guarantee.

**OD-H2. Sign off the reply path.**
- (a) Sign after dispatching replies; shares ride the next reply, piggyback or `observe`.
- (b) Sign before replies (today, `keeper/round.rs:1-5`).

**Recommend (a).** It is safe because statements concern durable committed state. It
removes about 20 µs from each round's critical path. The cost is one more round of
certification lag, bounded by `certify_interval`. Gate: the `stream-measure` `commit` and
`head` workloads (TJ §6.2) before and after.

**OD-H3. Roster changes: links or records (GL item 19, left open there).**
- (a) Journal-stream *records*, as GL proposes.
- (b) One `Roster` link kind (Enroll and Retire merged), interpreted only by verifiers and
  placement.

**Recommend (b).**
- Under (a), every `Authority` must carry the journal *payloads* `1..p` plus an archive, so
  that the verifier can fold the roster and prove the absence of a later `Retire`. That
  adds a second verification path.
- Under (b), the roster stays in the one link walk the verifier already does.
- The kernel treats `Roster` as a same-epoch link with no protocol rule.

**OD-H4. Attestation keys leave stream ensembles.**
- (a) Keep `Member.attestation` in every stream ensemble.
- (b) Keep it only in roster entries.

**Recommend (b)**, given OD-1(d) and OD-10(a). `stamp` is stream-free, so an attestation-key
rotation no longer needs a `Reconfigure` on every stream (TJ §4.10 row 3).

**OD-H5. Settlement independence (changes RTDB S2 semantics).**
- (a) `Anchor::independent_of` only, which compares genesis ensembles (today).
- (b) Also return each verification's signer key set (`VerifiedChain.signers` plus the head
  signers). `verify_settlement` requires the application and control sets to be disjoint.

**Recommend (b).** It checks the property S2 means, at the proofs actually used, and it
survives later roster changes that (a) cannot see (TJ §4.1). RTDB owns the call-site change.

**OD-H6. Leaf retention (keeps G6 "leaves never removed" and RTDB I4).**
- (a) Keep every leaf forever: about 32 B per record per keeper, never trimmed.
- (b) Trim leaves with records and keep only the Merkle frontier at the floor. Proofs below
  the floor must then be obtained before the trim and kept by the consumer.

**Recommend (a).**
- RTDB relies on I4 explicitly (RTDB §4.7, §4.4 "Trust change").
- Portable backups archive leaves from LSN 1 (RTDB §4.8).

Record the cost in TJ §8 and revisit if a stream's lifetime record count makes the ledger
material.

**OD-H7. Proof of key possession leaves the verifier.**
- (a) Keep `Statement::Admission` in links and in `Enrollment`.
- (b) Delete it from proofs. `journal enroll` checks possession once, over a domain-separated
  `"logkeeper/possession\0"` challenge that no proof verifier accepts.

**Recommend (b).** Soundness never uses possession (V1 counts any held key under A-keys), and
the hand-off proof uses the ack, not the signature (`StreamReconfiguration.lean:397`).

**OD-H8. Say what `verified_writer_epoch` means (RTDB contract wording).**
- (a) Leave it as "the latest certified seal" (`rtdb … history.rs:413`).
- (b) Document it as "a lower bound: the epoch of the newest verified `Seal` that some
  reachable keeper served". Optionally rename it to `verified_epoch_at_least`.

**Recommend (b).** V2b is the law. Every current RTDB use is already correct under (b)
(`db/src/multi.rs:602-609` compares only for a higher competing seal). The rename prevents a
future caller from using it as proof that no newer seal exists.

GL decisions this draft depends on but does not re-decide:
- OD-1(d): timing leaves leaves.
- OD-2: generic `n`.
- OD-3(c): verifier-checked domain rule.
- OD-4(c): `End`.
- OD-7: opening out.
- OD-8: coverage is not a law.
- OD-10(a): separate attestation key.
