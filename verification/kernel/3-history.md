# Boundary 3: authenticated history as its own kernel (converged)

2026-12-02. This merges three independent drafts:
- `drafts/3-history-minimal.md` (**M**);
- `drafts/3-history-consumer.md` (**C**);
- `drafts/3-history-proof.md` (**P**).

> **Revision note (2026-12-02).** Superseded in part by README revision 2: the certificate slot moves beside the kernel `Accept` into the store image (X26); `verify_authority` is public API that replaces `verified_failure_domains`/`verified_ensemble` for RTDB (CM-7); the `stamp` verifier returns per-member bounds (U2b). The §6 ownership column is superseded by README G.2/G.2b.

Snapshot: Logkeeper `origin/main` `521ad12d`. **GL** is `verification/kernel/00-guarantees.md`
(GL §n, GL item #n for its delete table), **TJ** is `verification/target-journal.md`, **FI** is
`verification/formal-inventory.md`, and **RTDB §n** is
`origin/main:dev/doc/rtdb-multi-writer-driven.md` in the RTDB repository. Nothing was built or
run. I re-read every repository fact cited below; Appendix B lists the draft claims that turned
out wrong or imprecise. Appendix A records each disagreement between the drafts and the choice
made. New owner decisions are **OD-H1 … OD-H11**; GL's are OD-1 … OD-10.

---

## Verdict in one page

1. **Authentication is a layer over committed state, mandatory and delivered in-band.** All
   three drafts agree.
   - No accept, rank, commit or publish rule of the stream kernel reads a signature, key or
     certificate. Today exactly one does: the keeper verifies the `Reconfigure` admission share
     before accepting the link (`src/stream/keeper/chain.rs:412-433`,
     `history/src/chain.rs` `Reconfigure` arm). It is deleted.
   - The keeper's only cryptographic act is `attest`: an output-only function of its committed
     state, batched as one Ed25519 signature per WAL round (`history/src/share.rs`
     `sign_round`, unchanged). Certificates that writers piggyback are stored in an opaque slot
     the kernel never interprets (TJ §4.4: "Keepers do not verify piggybacked certificates").
   - It stays **always on** (D3). G11 needs certificates on survivors *before* a majority is
     lost, and G10 after trim needs leaves kept from commit (G6, RTDB I4). An on-demand
     certifier fails both.
2. **One interface law joins the layers:** *a statement an honest keeper signed holds of
   `C(s)`.* Every G10 and G11 theorem is proved from that law, G1, one further kernel lemma
   ("a record belongs to the epoch of the last link before it"), A-keys and A-crypto. G1–G9 are
   proved with no cryptography.
3. **The verifier kernel is small and pure:** RFC 6962 recomputation, a quorum count, a chain
   step, a head-fits rule, epoch derivation, the domain rule, a roster step and two salvage
   rules. Every RTDB-facing `verify` is decode → kernel → a typed `Verified*` value that only
   the kernel can construct.
4. **Format cut-over (hard, no compatibility):**
   - one statement kind (`Committed`), replacing `Head`, `Link` and `Admission`;
   - three link kinds (`Seal`, `Reconfigure { slot, member, roster_at }`, `End`), replacing six;
   - roster changes become records of the journal stream;
   - a leaf is the payload digest only;
   - attestation keys leave stream ensembles;
   - `HeadShare`, `History::consistency`, the portable `Checkpoint` digest, `Timing` and keyed
     opening leave.
5. **Two product claims are corrected:** revocation is not protection (A-keys must be kept
   forever, so keys must be destroyed: OD-H6), and `verified_writer_epoch` is a lower bound,
   not the current epoch (OD-H11).
6. **Coverage today is nil.** No Lean file, Verus area or link spec mentions Merkle trees,
   `verify_shares` or the chain walk (`grep -ril merkle verification/{lean,verus,link}` is
   empty; `verification/link/specs.json` holds only `stream_keeper`, `stream_writer`,
   `stream_proposer`, `stream_wal`). G10 is the most-cited and least-checked guarantee.

---

## 1. Guarantees delivered and assumptions

### 1.1 Delivered

| G | Owned here | Consumed from elsewhere |
| --- | --- | --- |
| **G10** (all five parts) | Verifier soundness and completeness; no-fork; inclusion with the derived epoch; chain facts as of the last verified link; verification from `(A, s)` only and stable across trim, reconfiguration, rotation, retirement and `End`; certification by any `f+1` committers without the writer | G1 (one `C(s)`), the epoch lemma `E` (§3.1), G6 (leaves never trimmed) |
| **G11** parts 2–4 | Survivor cut semantics, survivor choice, page-against-leaf check (OD-H7), declared loss | Part 1 (nothing changes after majority loss) is G1's. Coverage is measured, not proved (OD-8). |
| **G7** verifier half | `StreamId = H(genesis)[0..16]` checked by every verifier; one genesis per ID under A-crypto | Idempotent `create` (kernel) |
| **G8** verifier half | After a verified `End`, no verified record and no verified head beyond its size (OD-H5) | Keeper refusal after `End` (kernel) |
| **G4** verifier half (OD-3) | Every verified ensemble satisfies "no zone holds more than `f` members", with zones from the verified roster (OD-H4) | Keeper refusal at acceptance; the admission acknowledgement (kernel, durability boundary) |
| **G5** certificate half | `observe` replies carry the keeper's share over its committed head; `HeadShare` is folded (GL #7) | The `View` itself |
| **G12** key source only | The verified roster is the only source of attestation keys (OD-H9) | The `stamp` protocol (time boundary). No history statement contains time. |

**Restated G10.3** (from M F4 and C §2.2.1; OD-H11): *a verified chain proves the stream's
epoch, ensemble and terminal state as of its last verified link.* It is a lower bound on the
current state. Freshness comes only from `head(Linearizable)` (G5) or from `End`, which is final.

### 1.2 Assumptions (GL §1; the exact form the proofs use)

- **A-crash, A-store, A-writers:** used only through G1, `E` and G6. This layer adds nothing.
- **A-keys(f):** for every ensemble `E` that `C(s)` or `C(journal)` assigns to some link index,
  `|E| = 2f+1` and at most `f` of its history keys are ever stolen, **counting theft after the
  member left, forever**. The proofs instantiate it only at ensembles the verified chain prefix
  has already shown to be committed (induction in HV1), so a forged chain cannot introduce an
  ensemble to which A-keys does not apply. The "after it left" clause is load-bearing (HX1,
  OD-H6).
- **A-crypto**, split into three hypotheses so each theorem names what it uses:
  - `HInj`: SHA-256 is injective on the messages the system builds. Encodings carry
    pairwise prefix-free domain tags, and Merkle leaves and nodes use `0x00`/`0x01`.
  - `TruncInj`: the 128-bit `StreamId` truncation is injective on built geneses (D1). Of all
    premises, a violation of this one alone breaks G10.1, which is why it is separate.
  - `EUF`: a valid Ed25519 signature under an unstolen key was produced by its holder.
- **A-anchor:** the verifier's anchor is configured, never taken from a proof (RTDB S1).
- **Not used:** A-loss, A-domain, A-clock, A-sync. G10.1–10.2 and G11.3 hold after the stream
  is lost. The domain rule is a syntactic check here; its fault meaning is G4's. A-sync appears
  only in G11 coverage, which is not a law.

---

## 2. The minimal kernel

### 2.1 Where authentication sits (OD-H1)

| Shape | Verdict |
| --- | --- |
| (i) **Inside acceptance** (today): sign in the round, verify the admission share at acceptance | Rejected. It couples `EUF` into G1–G9 for no guarantee. The admission's content is durability (TJ §4.8 Lemma 5: "Durability is the admission's job"), and the Lean hand-off uses the joiner's durable *vote*, not a signature: `admission_transfers_prefix` takes `L.voted d vote` (`StreamReconfiguration.lean:397-400`). |
| (ii) **Detached or on-demand certifier** | Rejected. After majority loss no `f+1` members can sign, so a lone survivor holds nothing (fails G11.2). A cold reader would need a signatures-only request, which TJ §4.4 excludes. |
| (iii) **Layer over committed state, mandatory, co-located** | **Adopted.** |

What (iii) means precisely:
1. The kernel `step` never reads a signature, key or certificate. `store(certificate)` writes
   an opaque slot and is a stuttering step for `C(s)` (HK3).
2. `attest` emits a statement only when it is true of the keeper's committed view (HK1). That
   is the single law crossing the boundary.
3. Signing stays once per WAL round, after sync and before replies (`src/stream/keeper/round.rs:1-5`).
   Moving it after replies (C) is a latency knob, not a law, and is not adopted (Appendix A).
4. The joiner's "I hold everything through the link" acknowledgement stays a kernel message
   (`may_admit`, Verus `stream_chain`), with no signature.

### 2.2 State

The verifier holds no mutable global state. It folds four values:

```text
Zone        = String (1..=255 bytes)
Member      = { keeper: KeeperId, key: Ed25519 }                   // no attestation field (OD-H9)
ChainState  = { stream, index: LinkIndex, digest: Digest, epoch: Epoch, at: Lsn,
                f: u8, ensemble: Vec<(Member, Zone)>,              // |ensemble| = 2f+1, n from genesis (OD-2)
                end: Option<Lsn> }                                 // replaces Checkpoint.{deleted, closed_floor}
Roster      = Map<KeeperId, { member: Member, zone: Zone, attestation: Option<Ed25519> }>
                                                                   // pure fold over journal roster records (OD-H3)
```

Zones are tracked per slot: a member's zone is fixed when it enters (genesis or its
`Reconfigure`), so a later retirement of a *staying* member never invalidates a repair link
(Appendix A, "zone source").

`Chain = Vec<ChainState>` from the genesis or from a trusted resume point. The resume point is a
private verifier cache (`Chain::resume`); its portable digest is deleted (GL #14).

Keeper-side attest state is existing committed kernel state, read-only:

```text
CommittedView = { stream, head: Lsn, chain_head: LinkIndex, ats: [Lsn], link_digests: [Digest],
                  root_at: Lsn -> Option<Digest>,                  // from the ledger; leaves never trimmed (G6)
                  signed: (Lsn, LinkIndex) }                       // last statements this keeper signed
```

### 2.3 Formats after the cut-over

```text
Leaf       = "logkeeper/leaf\0" ‖ payload_sha256:[32]                                 (OD-H8)
Committed  = "logkeeper/committed\0" ‖ stream:u128 ‖ size:u64 ‖ root:[32] ‖ link:u64 ‖ digest:[32]
             // the ONLY statement kind; replaces Head, Link, Admission (OD-H2)
Round msg  = "logkeeper/round\0" ‖ keeper:u128 ‖ round_size:u32 ‖ round_root:[32]     // unchanged
Link n≥1   = "logkeeper/link\0" ‖ stream ‖ index ‖ previous ‖ epoch ‖ at ‖ kind ‖ body
  1 Seal         proposal:u128 ‖ identity           // kernel data (G2); the verifier ignores the body
  2 Reconfigure  slot:u8 ‖ Member ‖ roster_at:u64   // no admission share; roster_at is a journal LSN (OD-H4)
  3 End          (empty); at = final size            // replaces Delete(3) and Close(6) (OD-4)
Genesis    = "logkeeper/genesis\0" ‖ journal ‖ creator ‖ nonce ‖ roster_at:u64 ‖ n:u8 ‖ Member×n
Journal    = "logkeeper/journal\0" ‖ journal ‖ n:u8 ‖ (Member ‖ zone ‖ attestation?)×n   // the anchor
Roster rec = "logkeeper/roster\0" ‖ (1 ‖ Member ‖ zone ‖ attestation? | 2 ‖ keeper)    // a journal-stream RECORD (OD-H3)
Possession = "logkeeper/possession\0" ‖ Member      // operator-tool check only; no proof verifier accepts it
```

**Meaning of the one statement.** `Committed{s, size, root, link, digest}` holds iff some entry
prefix `P ⊑ C(s)` has `|records P| = size`, `mth(map leafHash (records P)) = root`, and its last
link is `link` with digest `digest`. A pair `(size, link)` names an entry prefix exactly when
`at(link) ≤ size ≤ at(link+1)`: TJ §3.1's publication cut, Lean's `CutOK`
(`StreamReconfiguration.lean:147`), Verus's `publication_cut` (`src/stream/keeper/chain.rs`).

Two roles, one statement (eligibility is a verifier rule):
- **Head under link `k`:** a `Committed` with `link = k`, certified by `f+1` distinct members of
  `ensemble(k)`.
- **Certificate of link `n`:** the canonical `Committed{s, at(n), root_at(at(n)), n, digest(n)}`,
  certified by `f+1` distinct members of `ensemble(n-1)`. Every member of `ensemble(n-1)` that
  committed link `n` computes the same bytes from its ledger (`merkle::Tree::root_at`,
  `history/src/merkle.rs:264`), because leaves are never trimmed (G6). Each link certificate is
  therefore also a record-prefix certificate through `at(n)`, usable in salvage. The cost is the
  32-byte root per certified link; the other fields are derived from the link.

### 2.4 Primitives (exact signatures)

**Keeper side** (pure half in `src/stream/keeper/chain.rs`, Verus `stream_chain`; crypto half in
`history/src/share.rs`):

```rust
/// Statements this keeper signs in this round: its committed head if it moved, and the canonical
/// cut of each link committed since `view.signed`, each with the key the governing ensemble names
/// for this keeper. Membership chooses the key; it is not the safety rule.
pub(crate) fn statements(view: &CommittedView, keys: &KeeperKeys) -> Vec<(Committed, KeyRef)>;
/// The attest law (HK1): true iff `stmt` names an entry prefix of `view`.
pub(crate) fn true_of(view: &CommittedView, stmt: &Committed) -> bool;
/// Crypto shell (trusted, ring): one signature over the round tree. Unchanged.
pub fn sign_round(signer: &Signer, keeper: KeeperId, stmts: &[Committed]) -> Vec<Share>;
/// Opaque, unverified, monotone slot (G11). The kernel never reads it (HK3).
fn store_certified(&mut self, stream: StreamId, head: Certificate, links: Vec<CertifiedLink>);
```

**Verifier rules** (new `history/src/verify/rules.rs`, pure, scalar; digest equality and
signature validity enter as `bool`, as `stream_chain` already does with `previous_matches`):

```rust
pub fn quorum(members: &[KeeperId], signers: &[KeeperId], sig_ok: &[bool], f: usize) -> bool;
//   signers pairwise distinct ∧ every signer ∈ members ∧ every sig_ok ∧ |signers| ≥ f+1
pub fn step_rule(s: &ChainState, l: &LinkFields, certified: bool,
                 incoming: Option<RosterEntryMatch>) -> Option<ChainState>;
//   index = s.index+1 ∧ previous = s.digest ∧ at ≥ s.at ∧ certified (by quorum over s.ensemble)
//   ∧ Seal ⇒ epoch > s.epoch            ∧ Reconfigure, End ⇒ epoch = s.epoch
//   ∧ Reconfigure ⇒ exactly one slot changes ∧ distinct nonzero keepers and keys
//                   ∧ incoming = roster(roster_at)[keeper] with that key ∧ roster_at ≤ journal size verified
//                   ∧ domain_ok(zones after, f)
//   ∧ s.end = Some(z) ⇒ at = z ∧ kind ∈ {Seal, Reconfigure}       (OD-H5)
//   ∧ End ⇒ s.end = None; end := Some(at)
pub fn head_fits(k: &ChainState, next_at: Option<Lsn>, size: u64, root_is_empty: bool) -> bool;
//   size ≥ k.at ∧ (size = 0 ⇔ root_is_empty) ∧ (next_at = Some(a) ⇒ size ≤ a) ∧ (k.end = Some(z) ⇒ size = z)
pub fn epoch_of(ats: &[Lsn], epochs: &[Epoch], at: Lsn) -> Option<Epoch>;   // last state with state.at < at
pub fn domain_ok(zones: &[&str], f: usize) -> bool;                          // no zone occurs more than f times
pub fn genesis_ok(id_matches: bool, journal_matches: bool, members_enrolled: &[bool],
                  zones: &[&str], n: usize) -> bool;                         // n odd, ≥ 3, domain_ok
pub fn roster_step(r: &Roster, rec: &RosterRecord) -> Option<Roster>;       // no keeper id reused, as Roster::enroll
pub fn pick_survivor(ends: &[Lsn]) -> Option<usize>;                         // greatest end
pub fn page_positions_ok(from: Lsn, n: u64, floor: Lsn, end: Lsn) -> bool;   // contiguous, within [floor, end]
```

**Merkle** (`history/src/merkle.rs`, generic over `H: Hasher`, Verus with `leaf`/`parent` as
uninterpreted spec functions):

```rust
fn split(size: u64) -> u64;                                                   // largest power of two < size
pub fn root_from_path<H: Hasher>(at: u64, leaf: Digest, size: u64, path: &[Digest]) -> Result<Digest>;
pub fn consistency_roots<H: Hasher>(m: u64, n: u64, first: Digest, path: &[Digest]) -> Result<(Digest, Digest)>;
pub fn path(hashes: &[Digest], index: usize) -> Vec<Digest>;                 // completeness counterpart
```

**Composition** (`history/src/{chain,proof,share}.rs`; straight-line; the RTDB-facing surface):

```rust
pub fn verify_authority(a: &Anchor, s: StreamId, auth: &Authority) -> Result<VerifiedChain, ProofError>;
pub fn verify_cut(a: &Anchor, c: &Cut) -> Result<VerifiedCut, ProofError>;            // RTDB AuthenticatedCut
pub fn verify_inclusion(a: &Anchor, i: &Inclusion) -> Result<VerifiedLeaf, ProofError>; // RTDB HistoryInclusion
pub fn verify_archive(a: &Anchor, ar: &Archive) -> Result<VerifiedArchive, ProofError>; // RTDB HistoryArchive
pub fn page_matches(ar: &VerifiedArchive, page: &Page) -> Result<VerifiedPage, ProofError>; // OD-H7
impl Anchor { pub fn independent_of(&self, other: &Self) -> bool; }                  // precheck, unchanged
impl VerifiedChain { pub fn trust_base(&self) -> &BTreeSet<[u8; 32]>; }             // OD-H10
```

- `Authority = { journal_links, journal_cut, roster_records, genesis, links }`.
  `roster_records` are the journal's records `1..=max roster_at` the proof uses; their leaves
  are recomputed and checked against `journal_cut`, so the roster is a fold over a **verified
  archive prefix** of the journal stream (HV2 reuses HV6).
- `VerifiedChain`, `VerifiedCut`, `VerifiedLeaf { stream, at, writer_epoch, payload_sha256 }`,
  `VerifiedArchive`, `VerifiedPage` have `pub(crate)` constructors inside `history::verify`.
  The `History` trait returns only these. TJ §10.2's "every proof is verified before it is
  returned" becomes a type fact.
- `VerifiedLeaf` keeps all four fields RTDB reads (`stream`, `at`, `writer_epoch`,
  `payload_sha256`; RTDB §4.11), each now *derived* by the verifier. Only `timing` disappears
  (OD-1).

**Async shell** (`src/stream/writer/{history,certify,authority}.rs`, the `History` trait):
fetch bytes, call one `verify_*`, return. Its only decision is which keeper to ask and in which
order.

### 2.5 Deleted, merged, moved out (this boundary)

| Item (where) | Forced by? | Verdict |
| --- | --- | --- |
| Admission signature: `Reconfigure.admission: Share`, `Statement::Admission`, `valid_reconfigure`'s `admission.verify` (`src/stream/keeper/chain.rs:412-433`), `history/src/chain.rs` `Reconfigure` arm, `src/stream/writer/reconfigure.rs:798`, `round::admission` | Nothing: Lemma 5 uses the barrier; the Lean hand-off uses the vote | **Delete.** The acknowledgement (`may_admit`) stays. `roster_at` replaces the binding and is stronger: it binds the joiner to its *enrolled* key and zone. |
| Enrollment proof of possession (`src/stream/journal.rs:21-27` reuses `Statement::Admission` with `previous = [0;32]`) | Operator safety only: a key nobody holds cannot forge, and a stolen key is counted by A-keys | **Move** to the `journal enroll` tool over `"logkeeper/possession\0"`. No proof verifier accepts that domain. |
| `Statement::Link`, `"logkeeper/link-commit\0"`, `may_sign_link` | G10 needs link certificates, not a second grammar | **Merge** into the canonical link cut. |
| `may_sign_head`/`may_sign_link` membership gates (`keeper/chain.rs:64-91`) as *safety* rules | Membership chooses the key; truth is the safety rule | **Replace** by `true_of` + key selection. |
| `LinkKind::{Close, Delete}`, `Checkpoint.{deleted, closed_floor}` (`history/src/chain.rs`) | G8 needs one terminal link | **Merge** into `End` (OD-4, OD-H5). |
| `LinkKind::{Enroll, Retire}`, `extend_with(.., roster: Option<&mut Roster>)`, `JournalChain::extend` roster branch | Verifier and placement only | **Move** to journal-stream records (OD-H3). |
| `Leaf.{stream, at, writer_epoch, timing}`, `Timing`, `Leaf::valid`'s timing clause, `check_epoch` (`history/src/proof.rs`) | Position and stream are bound by the tree and the signed statement; epoch derived; timing is OD-1 | **Delete the fields** (OD-H8). |
| `Member.attestation` in stream ensembles (`history/src/genesis.rs:25`) | Only G12 uses it, and `stamp` is stream-free | **Move** to roster entries (OD-H9). |
| `Checkpoint::digest`, `"logkeeper/checkpoint\0"` (D4) | RTDB pins none (GL #14) | **Delete.** `Chain::resume` stays private. |
| `History::consistency`, `Consistency` (`history/src/lib.rs`, `proof.rs:335-374`) | 0 RTDB sites (GL §0) | **Delete.** `consistency_roots` stays inside `verify_cut`. |
| `HeadShare` request and reply (`src/stream/wire.rs:163`, `writer/history.rs:151-170`) | G5 cold reader | **Fold** into `observe`/`Check` replies carrying the keeper's own share. |
| `verify_opening` in `JournalChain::genesis`, `namespace_genesis`, `opening.rs`, `opening/` | Second ID rule | **Move out** (OD-7). |
| `verified_failure_domains`, `preserves_failure_domains` (`writer/authority.rs:382-401`) | G4 makes it an invariant | **Delete** (GL #9). `domain_ok` sits in `step_rule` and `genesis_ok`. |
| `CERTIFICATE_SIGNERS = 2`, `MAX_SHARES = 3`, `slot >= 3`, `Ensemble = [Member; 3]` | `n = 3` artefact | **Generalize** to `f+1`, `n` from the genesis (OD-2). |
| `certified_statement_is_committed` (Lean, `StreamReconfiguration.lean:190`) | Its conclusion is a hypothesis | **Retire.** HC2 replaces it with content. |
| `verified_writer_epoch` | 17 RTDB sites | **Keep** as an accessor over `epoch_of`, documented as a lower bound (OD-H11). |
| The verifier's `size ≤ at(k+1)` check (`Chain::verify_head`) | Not load-bearing under A-keys (HX1) | **Keep as a defensive check**, with the law that it never rejects a genuine head (HV10). Specs stop citing it as revocation. |

**Net:** 6 link kinds → 3, 3 statement kinds → 1, a leaf of 5 fields → 1, no roster mode in the
chain walk, no signature on any acceptance path.

---

## 3. Core laws and the Lean model

Notation: `C s : List Entry` is the committed entry sequence; `records`, `links`, `ats` as in
`StreamReconfiguration.lean:24-56`; `mth` is the RFC 6962 tree hash; `E(k)` is the ensemble `C s`
assigns after link `k`; `Honest k := k ∉ Stolen`; `ok` means the pure verifier returned `Ok`.

### 3.1 Hypotheses (theorem parameters, never axioms)

Imported from the kernel (`Attest/Interface.lean`; instantiated from `StreamReconfiguration`
until the kernel boundary lands its `Kernel` namespace):
- **I-G1:** `∀ k s t, committedOn k s t <+: C s`.
- **I-E (seal precedes):** every record at `p` follows the `Seal` of the epoch that wrote it with
  no other `Seal` between, so `writerEpoch (C s) p = epochOf (ats (C s)) (epochs (C s)) p`. The
  kernel proves it from TJ §4.5 rule 1 ("A `Seal` link must match the promised epoch") and
  `rank_is_prefix_order` (`StreamReconfiguration.lean:85`). It lets G-list item 17 delete
  `Leaf.writer_epoch` without losing HV5.
- **I-Leaves (G6):** a keeper's ledger holds `leafHash` of every committed record `1..head`;
  leaves are never trimmed, and a trim waits until the leaf prefix is durable
  (`src/stream/keeper/ledger.rs` header).
- **I-Cut:** `CutOK`, `atOf`, `head_under_link_is_bounded`, `head_past_link_commits_it` move to
  `Kernel` (a cut is a kernel notion: publication). This boundary imports them.

Crypto (`Attest/Crypto.lean`):

```lean
structure CryptoModel where
  H        : List UInt8 → Digest
  HInj     : Function.Injective H
  trunc    : Digest → StreamId
  TruncInj : ∀ g g', Built g → Built g' → trunc (H g) = trunc (H g') → g = g'
  Valid    : Key → Msg → Sig → Bool
  Signed   : Key → Msg → Prop
  EUF      : ∀ k m σ, Valid k m σ → k ∉ Stolen → Signed k m
def AKeys (f : Nat) (C : Stream → List Entry) : Prop :=
  ∀ s j, (E C s j).length = 2*f+1 ∧ ((E C s j).map key).countP Stolen ≤ f
```

### 3.2 Merkle (`Attest/Merkle.lean`)

- **HM1 `mth_injective`:** `HInj → mth xs = mth ys → xs = ys` (needs the `0x00`/`0x01` tags;
  implies equal length).
- **HM2 `inclusion_sound`:** `rootFromPath at leaf size path = some (mth ys) → ys.length = size → ys[at-1] = leaf`.
- **HM3 `consistency_sound`:** `consRoots m n r₁ path = some (r₁, mth ys) → ys.length = n → m ≤ n → r₁ = mth (ys.take m)`.
- **HM4 `complete`:** `rootFromPath i ys[i-1] n (path ys i) = some (mth ys)`, and likewise for
  consistency. Completeness is what certifiability (HV11) and salvage need.
- **HM5 `split_spec`:** for `n ≥ 2`, `split n` is a power of two and `split n < n ≤ 2 * split n`.
- **HM6 `path_exact`:** a verifying path has exactly the canonical length (no malleability; the
  `path.next().is_some()` checks in `merkle.rs`).

### 3.3 The interface (`Attest/Keeper.lean`)

- **HK1 `attest_truthful`:** `Honest k → Signed (key k) (roundMsg k r) → stmt ∈ round r → ∃ t, TrueOf (committedView k s t) stmt`.
  Discharged by Verus (`true_of`, `statements`) plus trace replay (§5.1).
- **HK2 `true_of_holds`:** `TrueOf (committedView k s t) stmt → Holds (C s) stmt`. Uses I-G1 and
  I-Leaves only.
- **HK3 `store_stutters`:** `step st (Store cert) = st' → C' s = C s`.
- **HK4 `acceptance_crypto_free`** (meta-law): `Kernel/*.lean` does not import `Attest.Crypto`;
  the build checks the import graph.

### 3.4 Certificates (`Attest/Certificate.lean`)

- **HC1 `quorum_has_honest`:** `|E| = 2f+1 → countP Stolen E ≤ f → quorum E signers → ∃ k ∈ signers, Honest k`.
  This is `certificate_has_genuine_signer` (`StreamReconfiguration.lean:173`) over
  `JournalRefinement.Majority`, generalized to `n`. Its proof is reusable.
- **HC2 `certified_holds`:** `verifyCertificate cert E = ok → AKeys → Holds (C s) cert.stmt`, from
  HC1, `EUF`, HM2 over the round tree, `HInj` on encodings, HK1 and HK2.

### 3.5 Chain, cut, inclusion, archive (G10, G7, G8, G4)

- **HV1 `authority_sound`:** `verifyAuthority A s auth = ok ch →`
  (a) `ch.links <+: links (C s)`;
  (b) for every `j ≤ ch.tip`: `ch.ensemble j = E(j)` (members and zones), `ch.epoch j` and
  `ch.end j` equal those of `C s` at `j`.
  Induction on links: link `n`'s certificate is checked against `ch.ensemble (n-1)`, which the
  hypothesis already shows committed, so AKeys applies; HC2 gives `Holds` for the canonical cut,
  so `digest n = chainDigest (C s) n`, and `HInj` identifies the link bytes. Base: HV14 and the
  journal chain from the anchor.
- **HV2 `roster_sound`:** the roster folded at journal LSN `r` equals the fold of `roster_step`
  over `take r (records (C journal))`. Corollary of HV6 on the journal stream.
- **HV3 `head_sound`:** `verifyHead ch cert = ok h → h.size ≤ |records (C s)| ∧ h.root = mth (take h.size leaves) ∧ CutOK (ats (C s)) h.size h.link`.
- **HV4 `cut_sound`:** `verifyCut A c = ok v → v.end ≤ |records (C s)| ∧ v.root = mth (take v.end leaves (C s))`. HV3 + HM3.
- **HV5 `inclusion_sound`:** `verifyInclusion A i = ok v → sha (record (C s) v.at) = v.payload_sha256 ∧ v.writer_epoch = writerEpoch (C s) v.at`.
  HV4 + HM2 + I-E + HV1(b); `epoch_of` is defined because `at ≤ size ≤ at(k+1)` (HV3).
- **HV6 `archive_sound`:** `verifyArchive A a = ok v → a.leaves = take v.end (leaves (C s))`.
- **HV7 `no_fork`** (the TJ §4.8 theorem): two cuts of one stream verified under `A` are
  prefix-consistent, and their authorities agree on every shared index. Corollary of HV4 twice,
  HM1 and HV1(a). TJ's Lemmas map as: 1 = I-G1, 2 = HC2, 3 = HV1 + HV14, 4 = HV3,
  5 = HV3 with `head_under_link_is_bounded`.
- **HV8 `epoch_stable`:** two verified chains derive the same epoch for any `at` covered by a
  verified head under each. Settlement (`lineage/src/signed.rs`) and hand-off compare it.
- **HV9 `lower_bound`:** `ch.epoch ch.tip ≤ currentEpoch (C s)`, and nothing in a verified chain
  proves the absence of a later link (OD-H11).
- **HV10 `stable_under_extension`:** if `verifyCut A ⟨…, auth⟩ = ok` and `auth'` is a verified
  authority extending `auth`, then `verifyCut A ⟨…, auth'⟩ = ok`; the same for inclusion and
  archive. In particular the defensive `size ≤ at(k+1)` check never rejects a genuinely
  certified head. Rotation, retirement and `End` never invalidate a stored proof.
- **HV11 `certifiable`** (G10.5): if `f+1` distinct honest members of `E(k)` sign the same true
  `Committed` statement with `link = k` (heads) or the canonical cut of `k+1` with members of
  `E(k)` (links), the assembled certificate verifies. HM4 plus the definition of `quorum`. No
  writer is needed.
- **HV12 `end_terminal`** (G8): if `ch.end j = some z`, every later verified link has `at = z`
  and kind `Seal` or `Reconfigure`, every verified head under `k ≥ j` has `size = z`, and no
  inclusion verifies above `z`.
- **HV13 `domains_verified`** (G4, OD-3): `verifyAuthority = ok ch → ∀ j, domainOk f (zones (ch.ensemble j))`.
- **HV14 `genesis_unique`** (G7): `verifyGenesis` succeeds for `(s, g)` and `(s, g')` only if
  `g = g'`. Restates `one_genesis_per_stream` (`StreamReconfiguration.lean:443`) under `TruncInj`.

### 3.6 Salvage (`Attest/Salvage.lean`, G11)

- **HS1 `survivors_agree`:** verified survivor cuts agree at or below the smaller end (HV7);
  every record at or below a verified `S_k` is in `C(s)`.
- **HS2 `page_sound`:** `page_matches (verifyArchive ..) page = ok → ∀ r ∈ page, r = record (C s) r.at`.
- **HS3 `declared_loss`:** `pick_survivor` returns a greatest verified end; the salvaged history
  is `take end (records (C s))` restricted to `[F, end]`; nothing above is claimed. Coverage is
  not a theorem (OD-8).

### 3.7 Stated non-theorem

- **HX1 (revocation is not protection).** With `f+1` keys of a *retired* ensemble `E(k)`, an
  attacker certifies a head under `k` with any root at `size ≤ at(k+1)`, and by presenting an
  authority truncated at `k` (as `writer/history.rs:101-111` `authority_through` itself builds,
  `take_while(index <= link)`) also beyond `at(k+1)`. So TJ §4.10's "Lemma 5's bound stops it
  from certifying anything after its removal" is false as a protection claim; safety rests on
  A-keys' "forever" clause. Recorded as a negative test witness (§5.3), and as OD-H6.

### 3.8 Lean module structure and fate of existing Lean

```text
Logkeeper/Kernel/…                  (kernel boundary) exports C, committedOn, CutOK, epochOf, I-E, I-Leaves
Logkeeper/Attest/Interface.lean     the imported facts as a structure of hypotheses
Logkeeper/Attest/Crypto.lean        CryptoModel, AKeys
Logkeeper/Attest/Merkle.lean        mth, split, rootFromPath, consRoots, path; HM1–HM6
Logkeeper/Attest/Statement.lean     Committed, Holds, encodings and their injectivity
Logkeeper/Attest/Keeper.lean        TrueOf, statements; HK1–HK4
Logkeeper/Attest/Certificate.lean   quorum (over JournalRefinement.Majority, generic n); HC1–HC2
Logkeeper/Attest/Chain.lean         ChainState, stepRule, headFits, epochOf, domainOk, rosterStep,
                                    verifyGenesis, verifyAuthority; HV1, HV2, HV9, HV12–HV14
Logkeeper/Attest/Cut.lean           verifyCut, verifyInclusion, verifyArchive; HV3–HV8, HV10, HV11
Logkeeper/Attest/Salvage.lean       pick, pagePositions, pageMatches; HS1–HS3
Logkeeper/Attest/Exec.lean          #eval driver over serialized proofs (differential, §5.2)
```

| Existing | Fate |
| --- | --- |
| `StreamReconfiguration`: `Entry`, `records`, `links`, `rank_is_prefix_order`, `committed_*_agree`, `committed_entries_agree_across_reconfiguration`, `two_copies_after_change`, `admission_transfers_prefix` | Keep; kernel boundary (G1, G4). |
| `atOf`, `CutOK`, `cut_bounds_later_links`, `head_under_link_is_bounded`, `head_past_link_commits_it` (l.145–170) | Move to `Kernel` (shared step with the kernel boundary). |
| `certificate_has_genuine_signer` (l.173) | Restate as HC1. |
| `certified_statement_is_committed` (l.190) | Retire. |
| `Genesis`, `CollisionResistant`, `one_genesis_per_stream`, `fresh_nonce_gives_fresh_id` (l.428–451) | Restate under `TruncInj` as HV14. |
| `mayCreate`, `deleted_id_is_never_recreated` (l.453–465) | Retire in favour of G8 `End` (kernel) and HV12. |
| `JournalRefinement.Majority` | Keep; used by `quorum`. |
| `Kernel.lean`, `StreamReplacement.lean` | Retire (GL #24, #25). |

Axiom audit: every H-theorem's `#print axioms` shows only `propext`, `Classical.choice`,
`Quot.sound`.

---

## 4. Rust shape, Verus laws and the Verus-to-Lean link

### 4.1 Verified kernel versus shell

| Layer | Files | Verified by |
| --- | --- | --- |
| Pure verifier rules | new `history/src/verify/rules.rs` | New Verus area `history_rules`, linked |
| Merkle recursion, generic `H: Hasher` | `history/src/merkle.rs` | New Verus area `history_merkle` (`leaf`, `parent` uninterpreted), linked |
| Canonical encodings | `history/src/encoding.rs`; `bytes`/`decode` of `Committed`, `Link`, `Leaf`, `Genesis`, roster record, round message | New Verus area `history_encoding`: round trip, injectivity, pairwise prefix-free domain tags. This is what lets `EUF` on bytes imply facts about statements. |
| Keeper attest | `src/stream/keeper/chain.rs` (`true_of`, `statements`, `signed_size`, `publication_cut`) | Existing area `stream_chain`, restated, linked to `Attest.Keeper.TrueOf` |
| Composition | `history/src/{chain,proof,share,genesis,archive}.rs` | Straight-line calls into verified rules and trusted primitives. Tests, differential replay and mutation controls (§5). |
| Trusted primitives | `sha2::Sha256`, `ring` Ed25519 | A-crypto premise; `Share::verify` is the only signature call |
| Keeper attest shell | `src/stream/keeper/round.rs` | Keeper tests |
| Async shell | `src/stream/writer/{history,certify,authority}.rs` | Writer tests, simulation; no decision beyond fallback order |

The pattern copies `src/stream/keeper/chain.rs:1-112`: scalar predicates under
`#[cfg_attr(verus_keep_ghost, verus_spec(...))]`, crypto and storage behind
`#[cfg(not(verus_keep_ghost))]`.

### 4.2 Verus laws

| Area | Law | Feeds |
| --- | --- | --- |
| `history_rules` | `a_quorum_needs_f_plus_one_distinct_members`, `an_outsider_or_duplicate_share_rejects` | HC1 |
| | `a_link_continues_index_digest_and_at`, `a_seal_raises_the_epoch`, `reconfigure_and_end_keep_the_epoch` | HV1 |
| | `a_reconfigure_changes_one_slot_to_an_enrolled_member`, `no_zone_holds_more_than_f` | HV1, HV13 |
| | `after_end_only_seal_or_reconfigure_at_its_size`, `a_head_under_an_end_is_the_final_size` | HV12 |
| | `a_head_lies_in_its_cut`, `an_empty_root_is_exactly_size_zero` | HV3, HV10 |
| | `the_epoch_of_a_record_is_the_last_link_strictly_before_it` | HV5 |
| | `a_keeper_id_is_never_reused` (mirrors `Roster::enroll`, `genesis.rs:193-200`) | HV2 |
| | `the_picked_survivor_has_the_greatest_end`, `a_page_is_contiguous_within_floor_and_end` | HS2, HS3 |
| `history_merkle` | `split_is_largest_power_below`, `inclusion_root_equals_spec`, `consistency_roots_equals_spec`, `a_path_is_consumed_exactly`, `a_produced_path_verifies` | HM2–HM6 |
| `history_encoding` | `encodings_round_trip`, `encodings_are_injective`, `domains_are_prefix_free` | §3.1 `HInj` use |
| `stream_chain` (restated) | `a_keeper_attests_only_prefixes_of_its_committed_cut` (replaces `may_sign_head`, `may_sign_link`), `a_keeper_signs_the_committed_head_not_the_accepted_tail` (kept), `a_link_continues_the_chain_tail_at_the_record_tail` (kept, `End` for `Delete`), `a_keeper_destroys_only_unreferenced_certified_keys` (OD-H6) | HK1 |

`may_admit` stays as the acknowledgement rule; its signature aspect leaves.

### 4.3 Verus-to-Lean equivalences (new `history` entries in `verification/link/specs.json`)

| Verus spec fn | Lean definition |
| --- | --- |
| `quorum` | `Attest.Certificate.quorum` |
| `step_rule` | `Attest.Chain.stepRule` |
| `head_fits` | `Kernel.CutOK ∧ Attest.Chain.endBound ∧ emptyRoot` |
| `epoch_of` | `Attest.Chain.epochOf` |
| `domain_ok` | `Kernel.DomainRule` (shared with the durability boundary's keeper check) |
| `roster_step` | `Attest.Chain.rosterStep` |
| `spec_split`, `spec_inclusion_root`, `spec_consistency_roots` | `Attest.Merkle.split`, `.rootFromPath`, `.consRoots` |
| `true_of`, `publication_cut` | `Attest.Keeper.TrueOf`, `Kernel.CutOK` (closes `verus/stream_chain/README.md`: "until it lands the laws have no Lean counterpart") |
| `pick_survivor`, `page_positions_ok` | `Attest.Salvage.pick`, `.pagePositions` |

**Representation.** The rule functions stay scalar: digest equality and signature validity
enter as `bool`, exactly like `stream_chain`'s `previous_matches`. Digests that must cross (Merkle)
map to `UInt8` lists of length 32, which the bridge already supports ("Bytes use `UInt8`",
`verification/link/README.md` "Representations"). The one new translator rule: map a Verus
uninterpreted `spec fn` (`leaf`, `parent`) to a Lean section `variable`, so the Merkle
equivalences hold for every `H` and specialize to `CryptoModel.H`. `translate.py` has no such
rule today.

**Link controls** (`verification/link/controls.json`): per equivalence, one Verus-side comparison
flip, one dropped conjunct and one changed Lean definition.

---

## 5. Evidence besides proofs

### 5.1 Trace replay (extends `lean/run_stream_traces.py`, `StreamTrace.lean`)

The seeded simulators (`seeded_stream_journal`, `seeded_reconfiguration`,
`seeded_keeper_loss_repair`; TJ §16) emit three new rows:
1. `Attest{keeper, round, stmts}`: Lean checks `TrueOf` against the keeper's replayed committed
   view, and `Holds` against the simulator's oracle `C(s)` (HK1, HK2 on real traces).
2. `Store{keeper, cert}`: committed state unchanged (HK3).
3. `Proof{kind, bytes, verdict}` for every `History` call: accepted proofs are checked against
   HV3–HV6 over the oracle; rejected honest proofs fail replay (HM4, HV11), so an over-rejecting
   verifier is caught.

The simulator also gains the two events TJ §18 says are missing: `certified head piggybacked`
and `lone survivor salvage`.

### 5.2 Differential verifier

The Rust verifier is generic over `Hasher`. A structural test hasher lets `Attest/Exec.lean`
evaluate `verifyCut`, `verifyInclusion` and `verifyArchive` on the same serialized proofs, with a
signature oracle fed by the Rust check. Corpus: every proof the simulation produced, plus
mutants (one-field bit flips, dropped and duplicated shares, swapped paths, reordered links).
Rust and Lean must agree on accept or reject for every input (≥ 10⁵ mutants). New file
`history/tests/differential.rs`.

### 5.3 Adversary tests and witnesses

- **Key-theft adversary** (`history/src/tests.rs` and simulation): holds `f` keys of each
  ensemble and receives every share ever emitted, including shares for suffixes a later epoch
  superseded. Every forged head, link or inclusion is rejected.
- **A-keys tightness witness:** with `f+1` stolen keys of one ensemble, a forged fork verifies
  (the assumption is used, not vacuous).
- **HX1 witness:** `f+1` keys of a *retired* ensemble plus a truncated authority certify a head
  beyond `at(k+1)`.
- **TLC `theft` scenario** in `verification/119-stream-journal/StreamJournal.tla`: shares as model
  values, a thief with fewer than a majority, invariant `NoFork` over certified heads. The
  existing `sign-accepted-tail` and `link-outgoing-only` controls must find forks.
- **Majority-loss salvage scenario:** kill `f+1` members at random points; every survivor cut
  verifies, `max S_k ≤` oracle head, pages match leaves, and coverage
  (`oracle head − max S_k`) is reported as a distribution for OD-8.

### 5.4 Negative controls (each mutation must fail the named law)

| # | Mutation | Must fail |
| --- | --- | --- |
| N1 | `quorum` accepts `f` signers | `a_quorum_needs_f_plus_one…`, link `quorum`, theft test |
| N2 | Distinct-signer check dropped (`share.rs:228-233`) | same |
| N3 | Signer looked up in the roster instead of the governing ensemble | `an_outsider…`, HV1, theft test |
| N4 | `size ≤ next.at` dropped in `head_fits` | `a_head_lies_in_its_cut`, HV10 link control (not a soundness test: HX1) |
| N5 | `previous == digest` dropped | `a_link_continues…`, differential |
| N6 | `Seal` with `epoch ≥` | `a_seal_raises_the_epoch`, HV8 |
| N7 | `Reconfigure` changes two slots or the epoch | `a_reconfigure_changes_one_slot…` |
| N8 | `roster_at` binding dropped | `…to_an_enrolled_member`, differential (retired key reintroduced) |
| N9 | `domain_ok` allows `f+1` | `no_zone_holds_more_than_f`, HV13 |
| N10 | `end` guard dropped, or a head above `End.at` accepted | `after_end_only…`, `a_head_under_an_end…`, HV12 |
| N11 | `epoch_of` uses `≤` | `the_epoch_of_a_record…`, trace replay |
| N12 | `inclusion_root` swaps `parent(left, right)` in one branch | `inclusion_root_equals_spec`, differential |
| N13 | `consistency_roots` off by one at `split` | `consistency_roots_equals_spec` |
| N14 | trailing path element accepted | `a_path_is_consumed_exactly` |
| N15 (Lean) | leaf and node share a domain byte | `mth_injective` fails to build |
| N16 | domain prefix dropped from `Committed::bytes` | `domains_are_prefix_free` |
| N17 | `decode` without `finish()` | `encodings_round_trip` |
| N18 | `genesis.stream_id() == stream` skipped | differential, HV14 |
| N19 | `true_of` admits `size > head` (sign the tail; existing `sign-accepted-tail`) | `a_keeper_attests_only_prefixes…`, trace replay, TLC `theft` |
| N20 | canonical link cut signed before the link commits | same |
| N21 | trim decided before the leaf prefix is durable | salvage replay (archive misses leaves) |
| N22 | `pick_survivor` picks the least end, or `page_matches` skips the digest | `the_picked_survivor…`, HS2 |
| N23 | keeper destroys a key a chain tail still names | `a_keeper_destroys_only…` |

---

## 6. Implementation steps (ordered; file ownership; gates)

Each step from H1 on is one hard-cut-over commit. Builds and tests run on the qualification host,
not on this disk. "Shared" rows need the named boundary in the same wave.

| Step | Owns | Work | Gate |
| --- | --- | --- | --- |
| **H0** Lean crypto and Merkle | new `verification/lean/Logkeeper/Attest/{Crypto,Merkle}.lean`; `Logkeeper.lean` imports | §3.1, §3.2 | `lake build`; HM1–HM6 proved; axiom audit clean; N15 fails |
| **H1** History format cut-over | `history/src/{share,proof,chain,genesis,encoding,archive,lib}.rs`; new `history/src/{roster.rs,verify/rules.rs}`; delete `history/src/opening.rs`, `history/src/opening/` (shared with OD-7) | One `Committed`; slim `Leaf`; `{Seal, Reconfigure{roster_at}, End}`; roster records; genesis `roster_at`, `n`; per-slot zones; generic `f`; `Verified*` types with private constructors and `trust_base`; `page_matches`; delete `Timing`, `Consistency`, `Checkpoint::digest`, `verify_opening`, `Member.attestation` | `cargo test -p journal-history`; `history/src/tests.rs` rewritten, including the missing `End` tests and N1–N23 as attack tests where Rust-observable; every removed test listed with its reason |
| **H2** Verus areas | `verification/verus/history_{rules,merkle,encoding}/{area.json,laws.rs,proof.rs,README.md}`; `verification/verus/run.py` registration; `verus_spec` attributes in `history/src/{verify/rules,merkle,encoding}.rs` | §4.2 | `run.py` verifies each area at its baseline count; each declared control fails at its law |
| **H3** Lean Attest model | `verification/lean/Logkeeper/Attest/{Interface,Statement,Keeper,Certificate,Chain,Cut,Salvage,Exec}.lean`; `StreamReconfiguration.lean` per §3.8 (shared with the kernel boundary for the `CutOK` move) | §3.3–3.8 | HK1–HK4, HC1–HC2, HV1–HV14, HS1–HS3 with no `sorry`; axiom audit; `certified_statement_is_committed` removed |
| **H4** Link | `verification/link/{specs.json,translate.py,Equivalences.lean,controls.json,inventory.md}` | §4.3, including the uninterpreted-`spec fn` rule | `python3 verification/link/run.py` passes; three controls per new equivalence fail |
| **H5** Keeper attest and wire | `src/stream/keeper/{chain.rs,round.rs,rules.rs,metrics.rs}`; `src/stream/{wire.rs,codec.rs}`; `verification/verus/stream_chain/*`; `verification/check_journal_wire.py` (shared with the protocol boundary for `observe`) | Delete admission verify and `round::admission`; add `true_of`/`statements`; canonical link cuts; `observe`/`Check` replies carry the keeper's share; delete `HeadShare`; key destruction (OD-H6) | `stream_chain` and controls pass; wire-table check passes; `grep` gate: no `verify(` in `src/stream/keeper/{rules,chain,state}.rs` |
| **H6** Writer shell and journal tool | `src/stream/writer/{history.rs,certify.rs,authority.rs,reconfigure.rs}`; `src/stream/journal.rs`; operator CLI | Authority with `roster_records`; `roster_at` in `Reconfigure` and genesis; `journal enroll/retire` append roster records; possession check; `salvage_read` returns `VerifiedPage`; delete `consistency_of`, `head_shares`, `verified_failure_domains`, `preserves_failure_domains`; document `verified_writer_epoch` (OD-H11) | Writer `history`/`certify` tests; conformance suite; end-to-end `journal init → enroll → rotate → reconfigure → retire → End → verify old cut and archive` (HV10) |
| **H7** Evidence | `src/stream/keeper/simulation/*`; `verification/lean/{run_stream_traces.py,check_stream_trace.lean}`; `history/tests/differential.rs`; `verification/119-stream-journal/{StreamJournal.tla,run.py,EXPECTED.md}` | §5 | Seed range clean; injected N4, N19, N21 fail replay; 0 differential disagreements; TLC `theft` holds and its controls find forks |
| **H8** Documents | `verification/target-journal.md` §1, §4.1–4.12, §9, §10.2, §16, §17 (D3, D4, D8), §18; `verification/formal-inventory.md` | Replace TJ §4.6 with this kernel (with `End`, closing the GL §6 `Close` drift); fix §4.10 (HX1); FI rows for every H-theorem; Verus area count (8 today, 11 after H2) | `check_journal_wire.py` passes; every FI row names an existing theorem, law or trace |
| **H9** RTDB (RTDB-owned) | RTDB `rust/crates/journal-logkeeper/src/history.rs`, `lineage/src/signed.rs`, `server/src/multi/activation.rs` | Drop `Timing` (OD-1), `Consistency`, `verified_ensemble`, `verified_failure_domains`; adopt `trust_base` in settlement (OD-H10); pin a pushed `main` SHA | RTDB's own gates. Not touched by this boundary. |

Dependencies: H0 → H3 → H4; H1 → H2 → H4; H1 → H5 → H6 → H7; H8 last. H0 ∥ H1.
Cross-boundary: `End` acceptance and generic `n` (kernel boundary, OD-2, OD-4); domain refusal at
acceptance (durability boundary, OD-3); `stamp` and the attestation key (time boundary, OD-1,
OD-10); I-E, I-G1, I-Leaves, `CutOK` (kernel boundary).

---

## 7. Owner decisions

Inherited, not re-decided: OD-1(d), OD-2, OD-3(c), OD-4(c), OD-7, OD-8, OD-10(a); GL #13
(`History::consistency`) and GL #14 (portable checkpoint, which changes D4).

**OD-H1. Where authentication sits** (restates D3 and TJ §1 item 6; changes TJ §4.4–4.5).
- (a) As built: signing in the round, signatures checked at acceptance.
- (b) Mandatory, co-located layer over committed state; no signature on any acceptance path.
- (c) Detached or on-demand certifier.
- **Recommend (b).** It keeps D3's cost and "no mode", proves G1–G9 without keys, and reduces
  G10 to one interface law. (c) fails G11.2 and G10.5; (a) puts `EUF` into the kernel for no
  guarantee.

**OD-H2. One statement kind** (format; deletes `Link` and `Admission` statements and the
admission share; changes D8's table).
- (a) Keep three kinds.
- (b) One `Committed` statement meaning "a prefix of `C(s)`"; link certificates are canonical
  link cuts; eligibility is a verifier rule.
- **Recommend (b).** One grammar, one law; Lemma 5's bound becomes a corollary; every link
  certificate also certifies the records through `at(n)`. Cost: 32 bytes per certified link.

**OD-H3. Roster changes as journal-stream records** (confirms GL #19; changes TJ §4.1 "carries
links only").
- (a) `Enroll`/`Retire` links (today).
- (b) One `Roster` link kind on the journal stream only (C).
- (c) Records of the journal stream; the roster is a fold over a verified archive prefix.
- **Recommend (c).** The keeper kernel then knows three link kinds on every stream and nothing
  about rosters, and roster soundness is archive soundness reused (HV2). C's objection, that a
  verifier must "prove the absence of a later `Retire`", does not apply: a verifier needs the
  roster *at* `roster_at`, and later retirements never invalidate earlier proofs (HV10). Cost:
  the journal stream must never be trimmed below its last roster record. Its only writer is
  the operator tool, which never trims; a violation fails closed (new proofs unavailable), not
  open.

**OD-H4. Verified roster binding for every ensemble** (strengthens G4 and G10.3).
- (a) Only the genesis is checked against the roster (today, `chain.rs` `JournalChain::genesis`;
  the `Reconfigure` arm checks `valid_ensemble` and a self-signed admission only).
- (b) `Reconfigure` carries `roster_at ≤` the verified journal size; the incoming member, key and
  zone must equal `roster(roster_at)[keeper]`; zones are tracked per slot; `domain_ok` holds for
  every ensemble.
- **Recommend (b).** It is the only way OD-3(c) is *verified* rather than trusted, and it stops a
  certified `Reconfigure` from reintroducing a retired or never-enrolled key.

**OD-H5. What may follow `End`** (refines G8's "no epoch extends the stream").
- (a) Nothing (today's `Delete`).
- (b) `Seal` and `Reconfigure` at `at = End.at`; no record and no second `End` (today's `Close`
  behaviour, `chain.rs:309-318`).
- **Recommend (b), and reword G8 to "no record and no second `End` extends the stream".** G8
  also keeps G4 until the stream is fully trimmed; repairing an idle ended stream (G14.2), or
  trimming after the ending writer crashed, needs a new seal.

**OD-H6. Key destruction and revocation** (makes A-keys dischargeable; corrects TJ §4.10).
- (a) Operator removes key files by hand (today; the keeper only counts unreferenced keys,
  `src/stream/keeper/metrics.rs:449-473`).
- (b) The keeper overwrites, deletes and directory-syncs a history key once no chain tail names
  it **and** it holds a complete certificate for every link that key had to certify, then reports
  it destroyed; TJ §4.10 states that retirement is not protection (HX1).
- (c) (b) plus forward-secure, index-bound keys (a new primitive).
- **Recommend (b).** A-keys covers theft after a member left, forever; without destruction a
  later theft of `f+1` old keys forks from that link on, and the theory cannot rule it out. The
  certificate condition preserves G10.5. (c) is stronger but no consumer need forces a new
  primitive. A verifier's monotone private `ChainState` cache stays optional.

**OD-H7. Logkeeper verifies salvage pages** (strengthens G11.2; small RTDB API change).
- (a) The consumer compares records with leaves (today: "Compare the returned bytes with the
  leaves from `salvage_archive` before use", `history/src/lib.rs`; RTDB R3).
- (b) `salvage_read(&survivor, &VerifiedArchive, from, max) -> VerifiedPage` runs `page_matches`.
- **Recommend (b).** A soundness check moves into the verified kernel (HS2).

**OD-H8. Leaf = payload digest** (changes TJ §4.3/§4.12 leaf and the archive format).
- (a) Keep `{stream, at, writer_epoch, payload_sha256, timing}`.
- (b) `{payload_sha256}` under the leaf tag; position is bound by the tree (HM2), stream by the
  signed statement, epoch derived (I-E).
- **Recommend (b).** Nothing a guarantee needs is lost, `VerifiedLeaf` keeps every field RTDB
  reads, and the encoded leaf shrinks from 80 bytes (160 with timing) to 47.

**OD-H9. Attestation keys only in roster entries** (changes the genesis and `Member` formats,
TJ §4.10 row 3).
- (a) Keep `Member.attestation` in every stream ensemble.
- (b) Roster entries only, under OD-1(d) and OD-10(a); deleted everywhere if OD-1 is not (d).
- **Recommend (b).** `stamp` is stream-free, so rotating an attestation key no longer needs a
  `Reconfigure` on every stream.

**OD-H10. Settlement independence checks the trust actually used** (changes RTDB S2 semantics).
- (a) `Anchor::independent_of` only: distinct journals and disjoint *genesis* members and keys
  (`history/src/genesis.rs:316-327`); TJ §4.1 admits "later roster changes require separate
  checks", and nobody runs them.
- (b) Return each proof's signer set; require disjoint signer sets (C).
- (c) `VerifiedChain::trust_base()`: every key of every ensemble the verification relied on
  (stream and journal); settlement requires the two trust bases to be disjoint.
- **Recommend (c).** A-keys is stated over ensembles, not over whoever happened to sign; (b)
  passes two proofs whose ensembles share a keeper as long as that keeper signed only one.
  RTDB owns the call sites (`lineage/src/signed.rs:166`, `server/src/multi/activation.rs:571`).

**OD-H11. `verified_writer_epoch` is a lower bound** (RTDB contract wording; restates G10.3).
- (a) "The latest certified seal" (today; implemented as the tip of whatever chain reachable
  keepers serve, RTDB `journal-logkeeper/src/history.rs:414-418`).
- (b) Document it as "the epoch of the newest verified `Seal`; never evidence that no newer seal
  exists", optionally renamed `verified_epoch_at_least`.
- **Recommend (b)** (HV9). Current RTDB use is safe under (b): the hand-off
  (`db/src/multi.rs:602-609`) only detects a higher competing seal and then fences with its own
  seal.

---

## Appendix A. Disagreements between the drafts, and the choice made

| Topic | M | C | P | Chosen | Why |
| --- | --- | --- | --- | --- | --- |
| Statement kinds | One (`Cut`), canonical link cut | Two (`Head`, `Link`) | One (`Committed`) | **One, named `Committed`** | C gives no reason to keep `Link`. The canonical link cut is a valid `CutOK` statement, every member of `ensemble(n-1)` can compute it (`root_at`, G6), and it removes a grammar and a law. The name avoids clashing with the proof object `Cut`. |
| Roster | Records | One `Roster` link kind | Records | **Records** (OD-H3) | Keeps roster semantics out of the keeper kernel; C's "absence of later `Retire`" need does not exist (HV10). |
| Zone source for domain check | Roster zones of the next ensemble | `zones_after` from roster | Roster zones | **Per-slot zones fixed at entry** | Reading every member's zone from `roster(roster_at)` would make a repair link invalid when a *staying* member was retired, which can wedge one-slot repair. |
| Membership gate in `attest` | Kept in `attestable` | Kept in V13 | Replaced by `true_of` | **`true_of` is the law; membership only selects the key** | A true statement is safe whoever signs it; the verifier rejects outsiders (N3). |
| `size ≤ at(k+1)` check | Not load-bearing (F1) | Needed for V8 stability | Control N4 "lets through" an attack | **Defensive, not load-bearing; HV10 says it never rejects a genuine head** | Under A-keys a certificate holds a genuine share, and a genuine head under `k` already has `size ≤ at(k+1)` (publication rule). P's N4 attack needs an honest keeper to sign past its cut, which HK1 forbids. |
| After `End` | `Seal`/`Reconfigure` at `z` | Nothing | `Seal`/`Reconfigure` at `z` | **M/P** (OD-H5) | G8's own G4 clause and G14.2 need a seal after `End`. |
| Leaf | Payload digest only | `{stream, at, payload}` | `{stream, at, payload}` | **Payload digest only** (OD-H8) | C and P give no guarantee that needs `stream` or `at` in the leaf; both are bound by the tree position and the signed statement. |
| Attestation key | Follow OD-1 | Roster only | In roster | **Roster only, conditional on OD-1(d)** (OD-H9) | Same outcome; stated conditionally. |
| Settlement independence | — | Signer sets | — | **Trust base of ensembles** (OD-H10) | Signer sets are weaker than what A-keys counts. |
| Sign after replies | — (in round) | Yes (OD-H2) | In round | **Keep signing in the round** | Not a law (HK1 holds either way). It saves about 20 µs per round but adds a round of certification lag to every cut, settlement and salvage cover, on top of TJ §4.4's existing one-round lag. Revisit only with `stream-measure` data. |
| Key destruction | Mandatory zeroization (OD-H1a) | Verus `may_zeroize` law | Keeper destroys (OD-H6b) | **Keeper destroys, with a certificate condition** (OD-H6) | All agree; P's form plus the condition that keeps G10.5. |
| Salvage page check | In kernel (T18) | V12 | Logkeeper runs it (OD-H7) | **Logkeeper runs it** (OD-H7) | Agreement; made an API change. |
| Verus areas | One `history_verify` | One `history_kernel` | Three | **Three: `history_rules`, `history_merkle`, `history_encoding`** | Encoding injectivity is a distinct obligation that `EUF`-on-bytes needs; Merkle needs uninterpreted hashing the rules do not. |
| Bridge | Opaque digest type | Scalar form | Uninterpreted `spec fn` → Lean `variable` | **Scalar rules; P's rule for Merkle** | Bytes already map to `UInt8`; only uninterpreted functions are new. |
| `CutOK` home | `Attest` | `Attest/Chain` | `Kernel` | **`Kernel`** | Publication is a kernel notion; the attest layer imports it. |
| Step order | Extract first, cut over later | Extract and delete together | Cut over first | **Cut over first (H1), then Verus (H2)** | No proof effort is spent on formats being deleted. |
| Possession check | Operator tool | Ops tool, `possession` domain | Writer shell or drop | **Operator tool, `"logkeeper/possession\0"`** | Catches a mistyped key at enrollment (a liveness hazard); no verifier reads it. |
| `verified_writer_epoch` | Restate G10.3 | Lower-bound law | Keep accessor | **Lower bound** (OD-H11) | Agreement in substance. |

## Appendix B. Repository facts re-checked (including corrections to the drafts)

- **Confirmed:** admission verified at acceptance (`src/stream/keeper/chain.rs:412-433`);
  `Reconfigure` not bound to the roster by verifiers (`history/src/chain.rs` `extend_with`);
  genesis bound to `roster(roster_link)` (`JournalChain::genesis`); `Close` absent from TJ §4.6
  and untested in `history/src/tests.rs` (0 matches for "close"); `CERTIFICATE_SIGNERS = 2`,
  `MAX_SHARES = 3`, `Ensemble = [Member; 3]`; `Member.attestation: Option<[u8; 32]>`;
  `independent_of` compares genesis members only; `Chain::epoch_of` uses strict `<`;
  `authority_through` truncates at the head's link; no key is destroyed by code; FI says "Five
  areas" while `verification/verus` holds eight; `specs.json` has four areas, none for history.
- **C's `independent_of` count (25)** includes unrelated test names. The RTDB call sites outside
  `journal-logkeeper` are two: `lineage/src/signed.rs:166` and `server/src/multi/activation.rs:571-572`.
- **M's bridge claim** that the bridge maps "only ints, bools, `Seq` and `Ordering`" is
  incomplete: bytes already map to `UInt8`. The new piece is uninterpreted functions.
- **M's leaf size (81 → 32 bytes)**: `Leaf::bytes` is 80 bytes without timing (160 with); the
  slim encoded leaf is 47 bytes including the domain tag.
- **P's link-certificate cost (~64 bytes)**: the canonical cut adds only its root; size, link,
  digest and stream are derived from the link.
- **P's N4 attack** is not reachable without breaking HK1 (Appendix A).
