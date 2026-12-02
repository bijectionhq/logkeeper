# Boundary 3: authenticated history as its own kernel (minimalist draft)

2026-12-02. Snapshot: Logkeeper `origin/main` `521ad12d`. RTDB doc `origin/main:dev/doc/rtdb-multi-writer-driven.md`
is **RTDB §n**. Spec `verification/target-journal.md` is **TJ §n**. The converged guarantee list
`verification/kernel/00-guarantees.md` is **GL**. `verification/formal-inventory.md` is **FI**.

Lens: minimalist. Every mechanism below has to name the guarantee that forces it, or it goes.

---

## 0. The answer, in one page

**The question.** Should authentication sit inside the replication and acceptance protocol
(D3 today: always on, one signature per WAL round) or be a layer over committed heads?

**The answer.** It should be a layer, in what it means, with exactly two hooks into the keeper.
Its cadence stays always on. Concretely:

1. **No signature, key or certificate gates any kernel decision.** Today one does: the keeper
   verifies the joiner's admission share before it accepts a `Reconfigure`
   (TJ §4.5 rule 1, `history/src/chain.rs` `Reconfigure` arm). This draft deletes it. After
   that, G1–G9 never read cryptography, which is the proof rule GL §1 asks for.
2. **The keeper's only cryptographic act is `attest`.** It is an output-only function of
   the keeper's committed state. It signs one statement kind (section 2.2), and the signature
   is never read back by the kernel. The single interface law is *every genuine attestation
   holds of `C(s)`*. Everything in G10 and G11 rests on that law plus quorum counting.
3. **The keeper keeps two things for the layer, and the kernel never reads either.**
   - The leaf ledger: derived from committed records, and never trimmed (G6, RTDB I4).
   - An opaque register holding the newest certificate the writer piggybacked, plus link
     certificates. Keepers do not verify it, as today (TJ §4.4 "Keepers do not verify
     piggybacked certificates").
   There is one cross-layer obligation: **a trim waits until the leaf prefix is durable**
   (`src/stream/keeper/ledger.rs` header). Trimmed records cannot be re-leafed, so this is
   forced by I4.
4. **"Always on" (D3) stays, and it is forced.**
   - G11 needs certificates on survivors *before* the loss, so an on-demand-only `attest`
     cannot deliver salvage.
   - G10 after trim (RTDB I4) needs leaves kept from the moment of commit.
   - A per-stream on/off mode would add a mode and an `Unsupported` path that RTDB has
     already removed (RTDB §4.6 "Lineage is always on").

   What is **demoted from law to implementation** is "one signature per WAL round". Batching
   statements under one round signature (`history/src/share.rs` `sign_round`) is a batch
   signature scheme. Its soundness is one lemma: a Merkle path plus an Ed25519 signature
   implies the keeper signed the statement. No law mentions rounds.

**Why not a pure layer (attest on demand only)?** Three reasons:
- A survivor of majority loss could not hold a certificate it never received (G11.2).
- A cold reader would need a request just for signatures. TJ §4.4 says "no request exists
  only to obtain signatures", and GL item 7 folds `HeadShare` into `observe`.
- RTDB S3 ("a cut RTDB records is verified before recording", RTDB §4.11) would pay a
  round trip per cut.

**Why not fully inside (sign accepted state, verify at acceptance)?** TJ §4.4 already
rejects signing the tail: it is weaker under key theft and needs rollback (D8). Verifying at
acceptance buys nothing, because writers are trusted (A-writers). It also couples A-crypto
into the G1–G9 proofs.

---

## 1. Guarantees delivered and assumptions

| G | What this boundary delivers | Part owned here |
| --- | --- | --- |
| **G10** | No fork, verifiable by any third party | All of it: verifier soundness, no-fork, inclusion, epoch derivation, certifiability, stability across rotation and trim |
| **G11** | Fail closed with verifiable salvage | Parts 2–4. The verifier side of salvage: `Survivor`, max-cut selection, page-against-archive check. Part 1 (no change after majority loss) is G1 and the kernel's. |
| G4 (verifier half) | "verifiers check" the domain rule (OD-3) | The pure `domains_ok` check inside chain verification |
| G7 (verifier half) | `StreamId = H(genesis)` checked by hashing | Genesis check, under A-crypto |
| G8 (verifier half) | A verified terminal link bounds every verified head | Chain rule for `End` |
| G6 (I4 half) | Leaves outlive trims | Ledger retention, plus the trim-after-ledger-durable obligation |
| G12 | Not here | It shares only the `Member.attestation` field (see OD-H6) |

**Assumptions** (GL §1, no new ones):
- **A-crash, A-store, A-writers.** Inherited through the kernel's G1 (`C(s)` exists and is
  unique).
- **A-keys.** Fewer than a majority of every ensemble that *ever* governed a link or a head
  are stolen, including keys taken after the member left. This draft shows that the
  "after it left" clause is **load-bearing, not cosmetic** (finding F1, OD-H1).
- **A-crypto.** SHA-256 is collision resistant (128-bit truncation for `StreamId` only), and
  Ed25519 is EUF-CMA. Lean models them symbolically: hash injectivity on domain-separated
  encodings, and "a verifying signature implies the owner signed it, or the key is stolen".
- **Not used:** A-loss, A-domain, A-clock, A-sync.
  - G10 parts 1–2 hold after the stream is lost.
  - The domain rule is a syntactic check, and its fault meaning belongs to G4.
  - A-sync appears only in G11's coverage bound, which is a measured number and not a law
    (OD-8).

---

## 2. The minimal kernel

### 2.1 Verifier state

One value, folded over the authority:

```rust
// history/src/chain.rs — replaces Checkpoint's role inside Chain (the portable digest goes, OD-H4)
pub struct ChainState {
    pub stream: StreamId,
    pub index: LinkIndex,
    pub digest: Digest,          // digest(link index)
    pub ensemble: Ensemble,      // generic n = 2f+1 (OD-2); [Member; 3] until then
    pub epoch: Epoch,
    pub at: Lsn,                 // `at` of the last link
    pub end: Option<Lsn>,        // Some(z) after End (G8); replaces `deleted` + `closed_floor`
}
```

The roster is **not** state of the stream verifier. It is a pure fold over the verified
journal stream (section 2.4).

### 2.2 One statement kind

Today there are three statement kinds (`history/src/share.rs` `Statement::{Head, Link,
Admission}`). This draft keeps one:

```rust
/// "The committed entry sequence of `stream` has a cut whose records 1..=size have
///  Merkle root `root` and whose chain ends at link `link` with digest `digest`."
pub struct Cut { pub stream: StreamId, pub size: u64, pub root: Digest, pub link: LinkIndex, pub digest: Digest }
// (today's TreeHead, renamed; bytes "logkeeper/cut\0" ‖ … , replacing "logkeeper/head\0")
```

- **Link statement: folded.** Link `n` is certified by a certificate over the *canonical
  link cut* `Cut{size: at(n), root: root(at(n)), link: n, digest: digest(n)}`. That statement
  is a cut of `C(s)` (it satisfies `CutOK`; see `StreamReconfiguration.CutOK`), and every
  member of the ensemble before `n` computes the same bytes from its ledger
  (`merkle::Tree::root_at` exists). The fold is free:
  - one statement grammar and one signing rule;
  - every link certificate is also a record-prefix certificate through `at(n)`, which a
    survivor can use;
  - certificates still assemble deterministically, because the canonical cut does not
    depend on the keeper's current head.
- **Admission statement: deleted.**
  - The admission's job is durability, which is TJ §4.8 Lemma 5 ("Durability is the
    admission's job"). Durability is G4: the kernel's barrier (`may_admit` in
    `src/stream/keeper/chain.rs`, Verus `a_learner_admits_itself_only_with_the_whole_assigned_tail`)
    plus `StreamReconfiguration.two_copies_after_change`.
  - Neither of those reads the signature.
  - The no-fork step uses the two-majority `Reconfigure` commit (C2), not the admission.
  - The key-possession check at enrollment (`src/stream/journal.rs` `enrollment` /
    `enrolled`) stays as an **operator-tool** check over a domain-separated
    `"logkeeper/enroll\0" ‖ Member` message. It is not a history statement, and no verifier
    reads it.

### 2.3 Primitives (exact signatures)

**Keeper side: two hooks, both outside every kernel decision.**

```rust
// src/stream/keeper/attest.rs (new; today round.rs::statements / published_head / links)
/// Statements this keeper may sign now: its committed cut when it is a member of
/// ensemble(chain_head), and the canonical cut of each newly committed link n when it is a
/// member of ensemble(n-1). Pure; reads committed view, chain and ledger root only.
pub(super) fn attestable(keeper: KeeperId, state: &Stream, ledger_root_at: impl Fn(u64) -> Option<Digest>,
                         signed: (Lsn, LinkIndex)) -> Vec<(Cut, PublicKey)>;
/// The single crypto effect: one batch signature over all streams' statements (implementation
/// of attest; history/src/share.rs::sign_round is unchanged).
pub fn sign_round(signer: &Signer, keeper: KeeperId, statements: &[Cut]) -> Vec<Share>;
/// Opaque, unverified, monotone register (G11). Kernel never reads it.
fn store_certified(&mut self, stream: StreamId, head: Certificate, links: Vec<CertifiedLink>);
```

**Verifier side: pure, in `journal-history`, no I/O.**

```rust
pub fn verify_genesis(journal: &Roster, stream: StreamId, genesis: &Genesis) -> Result<ChainState, ProofError>;
pub fn step(state: &ChainState, link: &Link) -> Result<ChainState, ProofError>;           // no crypto: Verus target
pub fn quorum(ensemble: &Ensemble, signers: &[KeeperId]) -> bool;                          // ≥ f+1 distinct members: Verus target
pub fn verify_certificate(ensemble: &Ensemble, cert: &Certificate) -> Result<(), ProofError>; // quorum + share checks
pub fn head_fits(state: &ChainState, head: &Cut) -> bool;                                  // no crypto: Verus target
pub fn epoch_of(chain: &[ChainState], at: Lsn) -> Option<Epoch>;                           // Verus target
pub fn domains_ok(zones: &[&str], f: usize) -> bool;                                       // OD-3: Verus target
// RFC 6962 (history/src/merkle.rs, unchanged): Verus targets
pub fn root_from_path(at: u64, leaf: Digest, size: u64, path: &[Digest]) -> Result<Digest, ProofError>;
pub fn verify_consistency(m: u64, n: u64, r_m: Digest, r_n: Digest, path: &[Digest]) -> Result<(), ProofError>;
// Composites (thin; each is genesis → fold(step + verify_certificate) → head_fits + certificate → Merkle):
impl Authority { pub fn verify(&self, anchor: &Anchor, stream: StreamId) -> Result<Chain, ProofError>; }
impl Cut      { pub fn verify(&self, anchor: &Anchor) -> Result<(), ProofError>; }     // RTDB AuthenticatedCut
impl Inclusion{ pub fn verify(&self, anchor: &Anchor) -> Result<VerifiedLeaf, ProofError>; } // RTDB HistoryInclusion
impl Archive  { pub fn verify(&self, anchor: &Anchor) -> Result<(), ProofError>; }     // RTDB HistoryArchive
impl Anchor   { pub fn independent_of(&self, other: &Self) -> bool; }                 // RTDB S2
pub fn best_survivor(survivors: &[Survivor]) -> Option<&Survivor>;                    // G11.4: max verified end
```

The proof object is named `Cut` today (`history/src/proof.rs`), and the statement is
`TreeHead`. To avoid two things called `Cut`, the statement could keep the name `TreeHead`;
only the grammar changes. This draft says "cut statement" below.

**Leaf.** `Leaf = { payload_sha256 }`. Its hash is `H(0x00 ‖ "logkeeper/leaf\0" ‖ payload_sha256)`.
- **`stream` and `at`.** The tree position binds `at`, and the certified cut binds `stream`.
- **`writer_epoch`.** Derived by `epoch_of` (GL item 17).
- **`timing`.** Moves out with OD-1.
- **What RTDB keeps.** RTDB reads `leaf.stream`, `leaf.at`, `leaf.writer_epoch` and
  `leaf.payload_sha256` (`rust/crates/db/src/journal.rs:96-101,382`,
  `multi/backup.rs:623`, `multi/handoff.rs:82-92`). It keeps all four through
  `VerifiedLeaf { stream, at, writer_epoch, payload_sha256 }`, whose fields are derived by
  the verifier. Only `timing` disappears (OD-1).
- **Saving.** The ledger shrinks from 81 bytes per record (`proof.rs` `Leaf::bytes`) to 32.

### 2.4 Link kinds the verifier knows

`Seal`, `Reconfigure`, `End`. That is three, down from six (`chain.rs` `LinkKind`).

| Kind | `step` rule (no crypto) |
| --- | --- |
| `Seal { proposal, identity }` | `epoch > state.epoch`. Allowed after `End` only with `at = z` (repair of an ended, retained stream; see the G8 note). |
| `Reconfigure { slot, member, roster_at: Lsn }` | Requires all of: `epoch = state.epoch`; `slot < n`; exactly one slot changes; the result has distinct nonzero keepers and keys; `member = roster(roster_at)[member.keeper]`; and `domains_ok(zones(next ensemble), f)`. The **admission share is deleted**. `roster_at` is new and replaces it: the joiner's key is bound to the roster, which today's verifier never checks for `Reconfigure` (`chain.rs` checks only `valid_ensemble` and the self-signed admission). |
| `End` | `epoch = state.epoch`, `end = None`. Sets `end = Some(at)`. Replaces `Close` (kind 6) and `Delete` (kind 3). |
| *(all kinds)* | `index = state.index + 1`, `previous = state.digest`, `at ≥ state.at`, and if `end = Some(z)` then `at = z` and the kind is not `End`. |

**Enroll and Retire become journal-stream records** (GL item 19; OD-H3). The roster at
journal position `r` is `fold(apply, genesis_roster, journal_records[1..=r])`. Today it is
built through link `k` by `JournalChain::extend` with `Roster::{enroll, retire}`.

The authority's journal part becomes `JournalProof { cut: Cut /* journal stream, end = r */,
records: Vec<Bytes> /* 1..=r */ }`, which is verified as an archive. This:
- deletes the `extend_with(roster: Option<&mut Roster>)` branch and the journal-only kind
  rules (TJ §4.5 rule 1, "Journal-only kinds");
- makes the journal stream use the same three link kinds as every stream.

The price is one rule: **the journal stream is never trimmed**. The journal writer is the
operator CLI, which trims nothing today. Its records are fleet events.

### 2.5 Deleted, merged, moved out

| Item (where) | Forced by? | Verdict |
| --- | --- | --- |
| `Statement::Admission`, `Reconfigure.admission: Share`, the keeper's verification of it at acceptance, `writer/reconfigure.rs:798` | No guarantee: Lemma 5 uses only the barrier | **Delete.** It is replaced by `roster_at` (stronger: it binds to the enrolled key). |
| `Statement::Link`, the `"logkeeper/link-commit\0"` domain, `may_sign_link` | G10 needs link certificates, not a second statement kind | **Merge** into the canonical link cut |
| `LinkKind::{Close, Delete}`, `Checkpoint.{deleted, closed_floor}` | G8 needs one terminal link | **Merge** into `End` (OD-4) |
| `LinkKind::{Enroll, Retire}`, `JournalChain::extend_with` roster branch | Verifier and placement only | **Move** to journal-stream records (OD-H3) |
| `Leaf.{stream, at, writer_epoch, timing}`, `Timing`, `Leaf::valid`'s timing clause | Derivable, or OD-1 | **Delete the fields.** `VerifiedLeaf` reports derived values. |
| `Checkpoint::digest`, the `"logkeeper/checkpoint\0"` domain, D4's portable format | RTDB pins none (GL item 14) | **Delete** the portable format. `ChainState` stays a private cache. (OD-H4) |
| `History::consistency`, the `Consistency` type | 0 RTDB call sites (GL §0, re-grepped: no `Consistency` in RTDB `rust/` outside `journal-logkeeper`) | **Delete.** `merkle::verify_consistency` stays inside `Cut::verify`. |
| `opening.rs`, `opening/*`, `verify_opening` call in `JournalChain::genesis`, `namespace_genesis`, `StreamGenesis::is_namespace`, `StreamKey` re-export | Second ID rule (GL item 4) | **Move out** (OD-7) |
| `verified_failure_domains` (`writer/authority.rs:382`) | G4 makes it an invariant | **Delete** (GL item 9). The check moves *into* `step`/`verify_genesis` as `domains_ok`. |
| `HeadShare` request (`codec.rs`, `transport.rs:324`) | G5 cold reader | **Fold** into `observe` replies carrying the share over the canonical committed cut (GL item 7) |
| The `verify_head` bound "`size ≤ at(k+1)` if the authority holds `k+1`" (`chain.rs` `verify_head`) | Not load-bearing (F1) | **Keep as a defensive check, not a law.** Specs and FI stop citing it as the revocation mechanism. |
| `CERTIFICATE_SIGNERS = 2`, `MAX_SHARES = 3`, `slot >= 3` | n = 3 hard-coded | **Generalize** to `f+1`, `n` (OD-2) |
| `History` trait (`lib.rs`), `survivors`/`salvage_*` I/O | Shell | **Layer:** stays as the async client interface. Only `Survivor::verified`, `best_survivor` and the page check are kernel. |
| `sign_round` round tree | Cost (one signature per round for all streams) | **Keep** as the implementation of `attest` |
| Key rotation (`Enroll` with new key, then per-stream `Reconfigure` with same keeper and new key), zeroization of unreferenced keys (`keeper/round.rs` `History::signers`) | A-keys hygiene | **Keep.** Zeroization is an operational obligation that makes A-keys credible. No theorem uses it. |

**Net.** The verifier kernel goes from 6 link kinds, 3 statement kinds, 2 leaf variants, a
roster branch and a self-signed admission, to 3 link kinds, 1 statement and 1 leaf shape,
over the RFC 6962 functions.

---

## 3. Core laws (Lean-ready) and the Lean model

### 3.1 Model

New namespace `Logkeeper.Attest`. Per GL §3, it imports only the kernel's committed-sequence
interface.

```
Attest/Committed.lean   -- interface from the kernel (G1): C : StreamId → List Entry,
                        --   Entry := rec (d : Digest) | lnk (l : Link); records, links, atOf, CutOK
                        --   (moved from StreamReconfiguration: atOf, CutOK, head_under_link_is_bounded)
Attest/Crypto.lean      -- symbolic A-crypto: H with Injective on tagged inputs; leafTag ≠ nodeTag;
                        --   SigOk k m σ → Signed k m ∨ Stolen k ; Stolen bounded per ensemble (A-keys)
Attest/Merkle.lean      -- RFC 6962 over List Digest exactly as merkle.rs (split = largest pow2 < n):
                        --   mroot, rootFromPath, consistencyRoots, path, consistencyPath
Attest/Statement.lean   -- Cut statement, Holds C s c, canonical link cut, round batch (rootFromPath+Sig)
Attest/Chain.lean       -- ChainState, step, headFits, epochOf, domainsOk, quorum (executable defs;
                        --   these are the link targets of the Verus specs)
Attest/Verify.lean      -- verifyGenesis, verifyAuthority, verifyCut, verifyInclusion, verifyArchive,
                        --   roster fold over journal records
Attest/NoFork.lean      -- theorems T5–T16
Attest/Salvage.lean     -- T17–T18
```

Decisions about existing Lean files:
- **Keep and move into `Attest`:**
  - `StreamReconfiguration.certificate_has_genuine_signer` and
    `certified_statement_is_committed` (generalize the "ensemble" to `List K` and reuse
    `JournalRefinement.Majority`, already generic);
  - `atOf`, `CutOK`, `cut_bounds_later_links`, `head_under_link_is_bounded`,
    `head_past_link_commits_it`;
  - `CollisionResistant`, `one_genesis_per_stream`, `fresh_nonce_gives_fresh_id`.
- **Keep in the kernel, not here:**
  - `committed_entries_agree_across_reconfiguration`, `committed_links_agree`,
    `rank_is_prefix_order`. These are G1's.
  - `two_copies_after_change` and `admission_transfers_prefix`. These are G4's. The name
    "admission" now means the acknowledgement only.
- **Retire:**
  - `deleted_id_is_never_recreated` and `mayCreate` are restated by G8 for `End`.
  - `Kernel.lean` and `StreamReplacement.lean` (GL items 24–25).

The premise of the whole layer is one hypothesis, supplied by the kernel boundary and by the
Verus `stream_chain` signing laws:

> **(H-attest)** `Attests k c → ¬ Stolen k → Holds (C c.stream) c`, where
> `Holds C s c := CutOK (ats C) c.size c.link ∧ c.root = mroot (map leafHash (take c.size (records C))) ∧ c.digest = chainDigest C c.link`.

### 3.2 Theorems

The notation follows section 3.1. `f`, `n = 2f+1` and `E(k)` is the ensemble after link `k`
in `C`.

**Merkle (pure, no keys).**
- **T1 `rootFromPath_sound`.** If `rootFromPath i lh n p = some r`, `r = mroot hs`,
  `hs.length = n` and `Injective H`, then `hs[i-1] = lh`.
- **T2 `consistency_sound`.** If `verifyConsistency m n r₁ r₂ p`, `r₂ = mroot hs` and
  `Injective H`, then `r₁ = mroot (hs.take m)`.
- **T3 `merkle_complete`.** `rootFromPath i (hs[i-1]) n (path hs i) = some (mroot hs)`, and
  likewise for consistency. This is completeness, which certifiability (T13) needs.
- **T4 `path_exact`.** A verifying path has exactly the canonical length, so proofs are not
  malleable. The `path.next().is_some()` checks in `merkle.rs` enforce this.

**Certificates.**
- **T5 `share_sound`.** If `shareOk key c share` (the round root is recomputed from `c` by
  T1, then `SigOk`), then `Attests share.keeper c ∨ Stolen share.keeper`.
- **T6 `certificate_genuine`.** If `verifyCertificate E cert` and `¬ Majority E Stolen`,
  then `∃ m ∈ E, ¬ Stolen m ∧ Attests m cert.statement`. This generalizes the existing
  `certificate_has_genuine_signer`, and now uses the real dedup and membership logic of
  `quorum`.
- **T7 `certified_holds`.** T6 plus (H-attest) give `Holds (C s) cert.statement`.

**Chain.**
- **T8 `authority_sound`.** If `verifyAuthority A auth s = some st`, and A-keys holds for
  every `E(k)` with `k ≤ st.index` of `C(s)` and of `C(journal)`, then:
  - `auth.links = take st.index (links (C s))`;
  - `st` equals the fold of `step` over those committed links.

  The proof is by induction. The certificate of link `n` is checked against the state's
  ensemble, which by the hypothesis is `E(n-1)` of `C`. Its canonical cut `Holds` (T7), so
  `digest(n) = chainDigest C n`. By hash injectivity, the link equals the committed link.
- **T9 `genesis_unique`.** `verifyGenesis` succeeds for `(s, g)` and `(s, g')` only if
  `g = g'` (existing `one_genesis_per_stream`, under `CollisionResistant` at 128 bits).
- **T10 `roster_sound`.** The roster a verifier folds at journal position `r` equals the
  fold over `take r (records (C journal))`. This is the archive case of T12, applied to the
  journal stream.

**No fork (G10.1–10.3).**
- **T11 `cut_sound`.** If `verifyCut A x`, then
  `x.root = mroot (map leafHash (take x.end (records (C x.stream))))`. Use T7 on the head,
  then T2 for `end < size`.
- **T11′ `no_fork`** (the TJ §4.8 theorem, as a corollary of T11). If `verifyCut A x` and
  `verifyCut A y` for the same stream with `x.end ≤ y.end`, then:
  - the leaves of `x` are a prefix of those of `y`;
  - the two authorities agree on every shared link index (T8).
- **T12 `inclusion_sound` / `archive_sound`.** If `verifyInclusion A i = some v`, then:
  - `(records (C v.stream))[v.at-1] = v.payload_sha256`;
  - `v.writer_epoch = epochOf (links (C v.stream)) v.at`.

  The archive case is the same for every leaf.
- **T13 `certifiable`** (G10.5, completeness). If `f+1` distinct non-stolen members of
  `E(k)` attest the same `Holds` cut, then the certificate built from their shares verifies.
  This needs no writer: T3 plus the definition of `quorum`.
- **T14 `stable`** (G10.4). Verification is a function of `(A, s, proof)` only. If
  `verifyCut A x` and `auth'` extends `x.authority` with committed certified links, then
  `verifyCut A {x with authority := auth'}`. This covers trims (no record bytes are read),
  rotation (old keys stay in the chain) and reconfiguration.
- **T15 `terminal`** (G8, verifier half). If `st.end = some z`, then every verified head
  under any link of `st` at or after the `End` has `size = z`, and no record above `z` is
  included.
- **T16 `domains`** (OD-3, verifier half). If `verifyAuthority A auth s = some st`, then
  every ensemble along `st` satisfies `domainsOk f` over roster zones.

**Salvage (G11.2–11.4).**
- **T17 `survivors_agree`.** For verified survivor cuts `S_j` and `S_k`, the records at or
  below `min(S_j.end, S_k.end)` agree. This is a corollary of T11′.
- **T18 `salvage_exact`.** Let `best = argmax end` over verified survivors. Then every page
  record that matches its archive leaf is `C(s)` at that position. The declared loss is,
  by definition, `drop best.end (records C)`.

**Explicit non-theorem (F1).** The verifier's "`size ≤ at(k+1)`" check is *not* needed for
any theorem above, and does not by itself stop a retired ensemble's stolen majority. A
negative TLC/Lean witness records this (section 5).

---

## 4. Rust shape

**Verified kernel (pure, `history/src`):**
- `merkle.rs`: `split`, `inclusion_root`, `root_from_path`, `verify_inclusion`,
  `consistency_roots`, `verify_consistency`, `root`, `path`.
  - Hashing stays `external_body` behind spec functions `spec_leaf(d)` and
    `spec_parent(l, r)`.
- `chain.rs`: extract `step(&ChainState, &Link) -> Result<ChainState>` from `extend_with`,
  with no crypto and no roster mutation. Also `head_fits`, `epoch_of`, `domains_ok`.
  - `extend` becomes `step` plus `verify_certificate(state.ensemble, link_cert)`.
- `share.rs`: extract `quorum(ensemble, &[KeeperId]) -> bool` (distinct, members, `≥ f+1`)
  from `verify_shares`. `Share::verify` is the only `external_body` (Ed25519).
- `encoding.rs` and the `bytes`/`decode` pairs of `Link`, `Cut`, `Leaf`, `Share`: verified
  round trip and canonical decoding.
- `genesis.rs`: `valid_ensemble`, `Anchor::independent_of`.

**Async shell:** `src/stream/writer/{history,certify,authority}.rs`, the `History` trait and
the keeper's proof reads (`keeper/ledger/proof.rs`).
- It fetches bytes, calls the kernel, and returns only verified objects (TJ §10.2 "Every
  proof is verified before it is returned").
- It makes no decision of its own except *which keeper to ask*.
- Target: no `if` in the shell that changes acceptance.

**Keeper hook (kernel-adjacent, Verus area `stream_chain`, extended):**
- `attestable` with `may_sign_cut`. It merges `may_sign_head` and `may_sign_link`. The
  committed-cut and canonical-link-cut rules make it a decision over `CutOK`.
- `signed_size`.
- `trim_after_ledger(floor, ledger_durable)`.

**New Verus area `history_verify`** (laws file):

| Law | Statement |
| --- | --- |
| `a_path_rebuilds_exactly_one_root` | `root_from_path` = spec `mroot` on the canonical tree, and path length exact (T1/T4 structure) |
| `consistency_is_prefix_root` | `verify_consistency` ok ⇒ spec `consistency_roots` relation (T2 structure) |
| `split_is_largest_power_below` | `1 << ilog2(n-1)` is the RFC 6962 split for `n ≥ 2` |
| `a_quorum_is_f_plus_one_distinct_members` | `quorum` ⇔ `\|distinct members ∩ signers\| ≥ f+1` and no outsider |
| `a_link_continues_the_verified_chain` | `step` ok ⇒ index+1, previous, monotone `at` |
| `seal_raises_reconfigure_and_end_keep_the_epoch` | per kind |
| `reconfigure_changes_one_slot_to_an_enrolled_member` | one slot, `roster_at` binding, distinctness |
| `nothing_extends_past_end` | `end = Some(z)` ⇒ `at = z` and not `End` |
| `a_head_fits_its_link` | `head_fits` ⇔ `at(k) ≤ size`, `(size=0) ⇔ empty root`, end ⇒ `size = z` |
| `a_record_belongs_to_the_last_link_before_it` | `epoch_of` uses strict `<` |
| `domains_hold_at_most_f` | `domains_ok` ⇔ ∀ zone, count ≤ f |
| `history_bytes_round_trip` | decode(encode x) = x and decode is injective on accepted input |

**Verus-to-Lean link** (`verification/link/specs.json`, `Equivalences.lean`). The
equivalences are `link_step`, `link_head_fits`, `link_epoch_of`, `link_quorum`,
`link_domains_ok`, `link_split`, `link_root_from_path`, `link_consistency_roots` and
`link_may_sign_cut`, each against `Attest.Chain` and `Attest.Merkle`.

**New bridge need.** Digests must cross as an opaque type, with `spec_leaf`/`spec_parent`
mapped to Lean constants `H.leaf`/`H.node` in `Bridge.lean` and `mappings.py`. Today the
bridge maps only ints, bools, `Seq` and `Ordering` (`verification/link/README.md`
"Representations"). This is the one genuinely new bridge piece, and it is step 1's risk.

---

## 5. Evidence besides proofs

**Trace replay of (H-attest).**
- Extend `lean/run_stream_traces.py`: every keeper `Attest` effect in the seeded simulation
  (`seeded_stream_journal`, `seeded_reconfiguration`, `seeded_keeper_loss_repair`) is
  replayed.
- Lean's executable `Holds` checks each one against the simulator's oracle `C(s)`.
- This turns the one interface premise into a checked runtime property on every trace.

**Differential verifier.**
- Lean's executable `verifyCut`, `verifyInclusion` and `verifyArchive` (with `#eval` over
  serialized bytes and a symbolic signature oracle fed by the Rust check) run over:
  - a corpus of every proof the simulation produced;
  - 1-field mutants of each proof.
- Rust and Lean must agree on accept and reject for every input.

**Forgery harness (A-keys tightness).** This is a test in `history/src/tests.rs` that holds
stolen keys:
- with `f` stolen keys of one ensemble: every forged certificate is rejected;
- with `f+1` stolen keys: a forged fork is accepted. That shows A-keys is tight, and it is
  the expected outcome.
- **The F1 witness:** with `f+1` stolen keys of a *retired* ensemble and an authority
  truncated at the retirement link, a forged head beyond `at(k+1)` is accepted. This
  documents that revocation is not protection (OD-H1).

**Negative controls** (production mutations; each must fail a named law):

| Control | Mutation | Must fail |
| --- | --- | --- |
| `quorum-counts-duplicates` | dedup removed in `quorum` | `a_quorum_is_f_plus_one_distinct_members`, forgery harness |
| `quorum-f` | threshold `f` | same |
| `quorum-outsider` | membership check removed | same |
| `step-skips-previous` | `previous == state.digest` dropped | `a_link_continues_the_verified_chain`, T8 replay |
| `seal-not-higher` | `>` → `>=` | `seal_raises…` |
| `reconfigure-two-slots` | one-slot rule dropped | `reconfigure_changes_one_slot…` |
| `reconfigure-unenrolled` | `roster_at` binding dropped | `reconfigure_changes_one_slot_to_an_enrolled_member` |
| `link-after-end` | `end` guard dropped | `nothing_extends_past_end` |
| `head-past-end` | `size = z` dropped | `a_head_fits_its_link` |
| `epoch-at-seal` | `<` → `<=` in `epoch_of` | `a_record_belongs…`, archive differential |
| `path-trailing` | trailing path element accepted | `a_path_rebuilds_exactly_one_root` |
| `consistency-empty` | `earlier_size == 0` root check dropped | `consistency_is_prefix_root` |
| `no-domain-separation` | leaf prefix `0` → none | Lean T1 hypothesis (`leafTag ≠ nodeTag`), Verus spec mismatch |
| `domains-unchecked` | `domains_ok` → `true` | `domains_hold_at_most_f`, T16 |
| `decode-trailing` | `finish()` dropped | `history_bytes_round_trip` |
| `sign-accepted-tail` (exists) and `sign-link-before-commit` (new) | keeper signing rule | `stream_chain` laws, H-attest trace replay |
| `trim-before-ledger` | trim gate dropped | `trim_after_ledger`, salvage replay (archive misses leaves) |

---

## 6. Implementation steps (ordered, with file ownership and gates)

Steps 1–3 change no behavior. Each later step is one hard-cutover commit (GL: no
compatibility needed).

1. **Merkle formal pass.**
   - Owns: `verification/verus/history_verify/{area.json,laws.rs,proof.rs}`,
     `verification/lean/Logkeeper/Attest/{Crypto,Merkle}.lean`, `verification/link/{specs.json,mappings.py,Bridge.lean,Equivalences.lean}`.
   - Touches `history/src/merkle.rs` only for `verus_spec` attributes.
   - **Gate:**
     - `verus/run.py` verifies the merkle laws with the 4 Merkle controls failing;
     - Lean T1–T4 build with axioms audited (`propext`, `Classical.choice`, `Quot.sound`);
     - `link/run.py` proves `link_split`, `link_root_from_path` and `link_consistency_roots`.
2. **Extract the pure verifier.**
   - Owns: `history/src/{chain.rs,share.rs}`. Split `step`, `head_fits`, `epoch_of` and
     `quorum` out of `extend_with`, `verify_head` and `verify_shares`.
   - Adds `Attest/Chain.lean` and laws for the *current* six kinds.
   - **Gate:** `cargo test -p journal-history` is unchanged green (run on the qualification
     host, not this disk), the Verus chain laws hold, and the link equivalences are proved.
3. **Lean no-fork.**
   - Owns: `Attest/{Committed,Statement,Verify,NoFork,Salvage}.lean`. Moves the lemmas listed
     in section 3.1 out of `StreamReconfiguration.lean`, which keeps re-exports until step 9.
   - **Gate:** T5–T18 build with no `sorry`, and the axiom audit is clean.
4. **One statement; admission signature removed** (OD-H2).
   - Owns:
     - `history/src/share.rs` (`Statement` → the cut statement);
     - `history/src/chain.rs` (`Reconfigure { slot, member, roster_at }`);
     - `src/stream/keeper/{round.rs → attest.rs, chain.rs}` (`may_sign_cut`, admission is
       acknowledgement-only);
     - `src/stream/writer/{certify.rs,reconfigure.rs,history.rs}`;
     - `src/stream/journal.rs` (an enroll message for the operator tool);
     - `src/stream/codec.rs`, `verification/check_journal_wire.py`;
     - `verification/verus/stream_chain/*`.
   - **Gate:**
     - all Verus areas and controls pass, including the new `sign-link-before-commit`;
     - the three seeded simulations pass;
     - the H-attest trace replay is green;
     - the differential verifier corpus is green.
5. **Leaf slimming** (depends on OD-1 in the time boundary).
   - Owns: `history/src/proof.rs` (`Leaf`, `VerifiedLeaf`; `Timing` deleted),
     `src/stream/keeper/ledger.rs` and `ledger/proof.rs` (32-byte leaves, `trim_after_ledger`).
   - **Gate:** the archive differential passes, salvage replay passes, and the ledger
     storage measurement in `verification/measure` is recorded.
6. **`End`** (depends on OD-4, boundary G8).
   - Owns: `history/src/chain.rs` (`ChainState.end`), plus the keeper's link-accept rule
     (owned by the kernel boundary). This boundary owns only the verifier.
   - **Gate:** T15 and the `link-after-end` and `head-past-end` controls.
7. **Roster as journal records** (OD-H3).
   - Owns: `history/src/{genesis.rs,chain.rs,proof.rs}` (`JournalProof`, roster fold,
     `roster_at` as an LSN), `src/stream/writer/authority.rs`, `src/stream/journal.rs`
     (`journal enroll | retire` append records), and the operator CLI.
   - **Gate:** T10, plus an end-to-end `journal init → enroll → rotate key → reconfigure → verify old cut` test.
8. **Generic `n` and domain rule** (OD-2, OD-3).
   - Owns: `history/src/genesis.rs` (`Ensemble` with `n` in the genesis), `share.rs`
     (`f+1`), `chain.rs` (`domains_ok`).
   - **Gate:** T16, the `domains-unchecked` and `quorum-*` controls, and a forgery harness
     at `n = 5`.
9. **Deletions.**
   - `history/src/opening.rs` and `opening/*` (OD-7);
   - `History::consistency` and `Consistency`;
   - `Checkpoint::digest` (OD-H4);
   - `namespace_genesis`;
   - `StreamReconfiguration` re-exports.
   - **Gate:** `git grep` shows zero references, and RTDB's adapter compiles against the
     new surface at a pinned `main` SHA. The RTDB change is owned by the RTDB boundary:
     `VerifiedLeaf` loses `timing`, and RTDB stops using `verified_failure_domains` and
     `verified_ensemble`.
10. **Docs.**
    - TJ §4.3–4.10 and §10.2: one statement, three link kinds, F1 wording on revocation.
    - FI: new rows G10/G11 → T-ids, `history_verify` in the Verus table (FI already
      undercounts the areas; GL §6).
    - **Gate:** `check_journal_wire.py` passes, and the FI inventory script (if present)
      matches `verification/verus/*/area.json`.

---

## 7. Findings (drift, grounded)

- **F1. Revocation is overclaimed.**
  - TJ §4.10: "Revoke a key … Lemma 5's bound stops it from certifying anything after its
    removal." But `Chain::verify_head` applies the `size ≤ at(k+1)` bound only when the
    presented authority *contains* link `k+1` (`chain.rs` `verify_head`). The writer itself
    builds authorities that end at the head's link (`writer/history.rs:101-111`
    `authority_through` uses `take_while(index <= link)`), and an attacker chooses the
    authority anyway.
  - So a majority of a *retired* ensemble's keys can certify an arbitrary head under an
    authority truncated at `k`. Safety then rests entirely on A-keys' "counting keys taken
    after a member left" (TJ §1), and so on zeroization.
  - The theorem holds under A-keys as written, but the TJ §4.10 sentence is false. See OD-H1.
- **F2. The `Reconfigure` member is never bound to the roster by verifiers** (`chain.rs`
  `Reconfigure` arm checks `valid_ensemble` and a self-signed admission only). A
  verifier therefore cannot check zones (OD-3) or key enrollment for any post-genesis
  member. `roster_at` fixes this.
- **F3. The admission share is the only signature the kernel reads at acceptance** (TJ §4.5
  rule 1). It contradicts GL §1's rule that G1–G9 use no keys. Deleting it is enough to
  make the layering exact.
- **F4. G10.3 says "current".** A verified chain proves the epoch, ensemble and terminal
  state *as of its last link*, not the current ones. Freshness comes only from G5
  (`head(Linearizable)`), or from `End`, which is final. RTDB's 17 `verified_writer_epoch`
  sites should be checked for any that assume freshness. This draft restates G10.3 as
  "as of the authority's last link".
- **F5. G8's wording conflicts with G14.** "No epoch extends the stream" after `End`
  (GL G8) conflicts with "membership changes stay allowed until the stream is fully
  trimmed". Repairing an ended stream needs a `Seal` by the repairer. This draft's `step`
  allows `Seal` and `Reconfigure` after `End` with `at = z`, and no records. The G8 owner
  should confirm.
- **F6. No history code is verified today.** FI's `stream_chain` row is the keeper's
  signing rules (`keeper/chain.rs`). `history/src/{merkle,chain,share,proof}.rs` have no
  Verus area and no Lean model of the verifier itself. The Lean side has only the abstract
  `certificate_has_genuine_signer` and `CutOK`. G10 is the most-cited and least
  mechanically checked guarantee in the repository.

---

## 8. Owner decisions

**OD-H1. Revocation semantics** (changes TJ §4.10's product claim).
- (a) Keep A-keys as "forever minority, including after retirement". Make zeroization
  mandatory and measured (an unreferenced key is zeroized within a bound, with an alert),
  and fix the TJ §4.10 text.
- (b) Add verifier freshness: verifiers keep a monotone `ChainState` per stream and reject
  authorities shorter than one they have seen. This helps returning verifiers only, not
  fresh third parties.
- (c) Forward-secure or epoch-bound keys, so that a key cannot sign for a link index after
  its retirement. This is a new crypto primitive.

**Recommend (a), with (b) as an optional private cache.** (c) is the strongest guarantee,
but it adds a primitive that no consumer need forces, and A-keys already has to cover the
window before revocation.

**OD-H2. One statement kind, the admission signature deleted** (changes the TJ §4.3/4.4
formats and D8's table).
- (a) Keep the 3 kinds.
- (b) Cut statement only. Links are certified by the canonical link cut, the admission is
  acknowledgement-only, and `Reconfigure` gains `roster_at`.

**Recommend (b).** It is strictly stronger: it binds the joiner to its enrolled key and
makes every link certificate a prefix certificate, with less code.

**OD-H3. Roster changes as journal records** (GL item 19, confirming it).
- (a) Keep `Enroll`/`Retire` links.
- (b) Make them records, with the journal stream never trimmed.

**Recommend (b).** The price, "never trim the journal stream", is one operator rule.

**OD-H4. Delete portable checkpoints** (changes D4). Keep `ChainState` as a private verifier
cache, and delete `Checkpoint::digest` and its domain. RTDB pins none.

**Recommend delete.**

**OD-H5. Leaf shape** (changes the TJ §4.3 leaf and the archive format; RTDB loses only
`timing`). `Leaf = payload_sha256` under a domain tag, with stream, position and epoch
derived.

**Recommend yes.** It cuts the per-record ledger cost by more than half, and the binding is
unchanged (position via the tree, stream via the signed cut).

**OD-H6. `Member.attestation`.**
- Under OD-1(d) and OD-10(a), it stays in `Member` for G12.
- Under any other OD-1 outcome, it is deleted from `Member`, the genesis and the anchor
  (`independent_of` then compares history keys only).

**Recommend following OD-1.**

**Confirmed, not changed:** D3 (always on), D6 (`certify_interval` as a parameter of G11
only), D8 (sign committed state).
