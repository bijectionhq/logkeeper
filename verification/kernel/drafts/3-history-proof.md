# Boundary 3: authenticated history as its own kernel (proof-first lens)

2026-12-02. Snapshot `origin/main` `521ad12d` (detached at `/Users/sachaichbiah/code/lk-kernel-design`).
Input: `verification/kernel/00-guarantees.md` (cited as **GL**, with GL §n and GL item #n for its
delete table). Other sources: `verification/target-journal.md` (**TJ**), `verification/formal-inventory.md`
(**FI**), and the RTDB doc `git -C ../rtdb show origin/main:dev/doc/rtdb-multi-writer-driven.md`
(**RTDB**). Everything below was read from those files. I built nothing and changed nothing except
this draft.

**Thesis.** Authenticated history is a *pure layer over committed state*. It has exactly one
interface to the replication kernel: an honest keeper's signature is a true statement about a
prefix of `C(s)`. Signing stays **mandatory and co-located** with the keeper's WAL round, so
D3's "always on" holds. But the acceptance path does no cryptography. The verifier is a small
set of total, pure functions. Their soundness is one Lean theorem family (G10, G11), proved from
G1 plus three crypto hypotheses. Their Rust is Verus-verified against spec functions that are
linked to those Lean definitions.

---

## 0. Findings from the code (the starting facts)

Each finding is grounded in a file I read. Several of them shape the design.

| # | Fact | Where |
| --- | --- | --- |
| F1 | **The verifier has no formal coverage at all.** No Lean file, Verus area or link spec mentions Merkle trees, cut verification, chain walking, `verify_shares` or the archive. `grep -ril merkle verification/{lean,verus,link,119-stream-journal}` returns nothing. The Verus `stream_chain` area covers the *keeper's* signing predicates (`src/stream/keeper/chain.rs`), not `history/`. Its README says: "until it lands the laws have no Lean counterpart". `verification/link/specs.json` has only `stream_keeper`, `stream_writer`, `stream_proposer` and `stream_wal`. | FI "Verus areas"; `verification/verus/stream_chain/README.md` |
| F2 | **TJ §4.8 is not machine-checked as a theorem.** `StreamReconfiguration.lean` proves pieces: `CutOK` bounds (l.147–170), `certificate_has_genuine_signer` (l.173) and `one_genesis_per_stream` (l.443). Its `certified_statement_is_committed` (l.190) takes `Committed : Prop` and a hypothesis that signers sign it, so the conclusion is assumed. Nothing composes anchor → chain → head → Merkle into "two verified cuts are consistent". | `verification/lean/Logkeeper/StreamReconfiguration.lean` |
| F3 | **Acceptance does cryptography.** `valid_reconfigure` verifies the admission share under the incoming key before the keeper accepts a `Reconfigure` (`src/stream/keeper/chain.rs:414-435`). This is the only crypto on the replication input path. | same |
| F4 | **Three statement kinds, one semantics.** `Statement::{Head, Link, Admission}` (`history/src/share.rs:39`). In the round where link `n` commits, the keeper's committed `(head, chain_head)` moves to `chain_head = n`. So the `Head` statement it signs in that round already names `digest(n)`, and `Link(digest(n))` repeats it. `Admission` serves two purposes: the reconfigure admission, and enrollment proof of possession with `previous = [0;32]` (`src/stream/journal.rs:21-27`). | `share.rs`, `keeper/round.rs:73-160` |
| F5 | **The `Close` link has no test in `history/`.** `grep -i close history/src/tests.rs` is empty. The rule in `chain.rs:309-318` is untested there and absent from TJ §4.6 and Lean (GL §6). | `history/src/tests.rs` |
| F6 | **Verifiers do not check a reconfigured member against the roster.** `Chain::extend_with`'s `Reconfigure` arm checks only `valid_ensemble` and the admission (`chain.rs:283-360`). Only the genesis is checked against `roster(roster_link)` (`chain.rs:467-484`). So the G4 domain rule (OD-3) cannot be verified for any ensemble after link 0. A retired key can also be reintroduced by a certified `Reconfigure`. | `history/src/chain.rs` |
| F7 | **The journal chain is a special mode of the chain walk.** `extend_with(.., roster: Option<&mut Roster>)` takes a different path for the journal stream (`chain.rs:283`). Genesis verification also calls `verify_opening` (keyed opening, `chain.rs:471`). | `history/src/chain.rs` |
| F8 | **The leaf carries derived and consumer data.** `Leaf { stream, at, writer_epoch, payload_sha256, timing }` (`history/src/proof.rs:27`). `writer_epoch` is checked against the chain anyway (`check_epoch`, `proof.rs:278`). `Timing` is RTDB evidence (OD-1). | `history/src/proof.rs` |
| F9 | **No key is ever destroyed.** TJ §4.10 says "the keeper zeroes it". The code only *counts* keys that no chain tail names (`src/stream/keeper/metrics.rs:449-473`) and reads key paths from config (`src/stream/transport.rs:105-128`). A-keys is a forever assumption ("counting keys taken after a member left", GL §1). Nothing in the system discharges it. | as cited |
| F10 | **`n = 3` is hard-coded in the verifier**: `CERTIFICATE_SIGNERS = 2` (`share.rs:24`), `Ensemble = [Member; 3]` (`genesis.rs:62`), `MAX_SHARES = 3`. | as cited |
| F11 | **Salvage pages are not checked by Logkeeper.** `salvage_read` checks positions against the cut but leaves the digest comparison to the consumer. The trait doc says: "Compare the returned bytes with the leaves from `salvage_archive` before use" (`history/src/lib.rs`; `src/stream/writer/history.rs:466-510`). RTDB R3 re-implements the check. | as cited |

---

## 1. Guarantees this boundary delivers, and its assumptions

| G | Part owned here | Part consumed from elsewhere |
| --- | --- | --- |
| **G10** (all five parts) | Verifier soundness and completeness, no-fork, inclusion, derived epoch, verification from `(A, s)` only, and `f+1` certification without the writer | G1 (one `C(s)`), G4 (ensemble shape and domain rule, which the verifier re-checks) |
| **G11** parts 2–4 | Survivor cut semantics, survivor choice, record-against-leaf checks, and the declared-loss statement | G1 and G11.1 (no minority recovery, which the kernel owns). Coverage is measured, not proved (OD-8). |
| **G7** (verifier half) | `StreamId = H(genesis)[0..16]` checked by every verifier. One genesis per ID under A-crypto. | Idempotent `create` (kernel) |
| **G8** (verifier half) | `End` is terminal for records in every verified chain, and no head exceeds `End.at`. | `End` acceptance (kernel) |
| **G4** (verifier half, OD-3) | Every verified ensemble meets the domain rule against roster zones. | Keepers refuse violations (kernel) |
| **G5** (proof half) | `observe` replies carry an attestation, replacing `HeadShare` (GL #7). | The view itself |
| **G12** | Not owned. `stamp` signs with a *different* key (OD-10) and is never a history statement. This boundary only guarantees that no history statement contains time. | — |

**Assumptions.** These are GL §1's, with the exact form the proofs use:

- **A-crash, A-store, A-writers**: inherited through G1. This layer adds nothing to them.
- **A-keys(E)**: for every ensemble `E` that governs a link or head in `C(journal)` or `C(s)`, the set of stolen history keys satisfies `|stolen ∩ E| ≤ f`, **at any time, forever** (F9). The proofs instantiate it only at ensembles that the verified chain prefix has already shown to be committed (§3.5). That is why a chain cannot "invent" an ensemble to which the assumption does not apply.
- **A-crypto**, split into three Lean hypotheses so each theorem names only what it uses:
  - `HInj`: SHA-256 is injective on the messages the system builds. This is the symbolic collision-resistance model.
  - `TruncInj`: the 128-bit `StreamId` truncation is injective on built geneses. This is D1, the weakest premise in G10.
  - `EUF`: a valid Ed25519 signature under an unstolen key implies that the honest key holder produced that message.
- **A-anchor**: the verifier's anchor is configured, never taken from a proof (RTDB S1).
- **No** A-clock, A-sync, A-loss or A-domain. G10.1–G10.2 and G11.3 hold even after the stream is lost.

---

## 2. The minimal kernel

### 2.1 The decision: authentication is a layer over committed heads, mandatory and co-located

The task asks this on the merits. There are three candidate shapes:

| Shape | What it is | Verdict |
| --- | --- | --- |
| (i) **Inside acceptance** | Keepers sign or verify on the accept path: sign the accepted tail, or check signatures before accepting, as `valid_reconfigure` does today (F3). | **Reject.** TJ §4.4 already shows that signing the tail is weaker under key theft and forces root rollback. Checking signatures at acceptance couples G1's proof to EUF for no gain: the writer is trusted (A-writers), and nothing in G1–G9 depends on a key. |
| (ii) **Detached certifier** | A separate service, or on-demand only, that reads committed heads and signs when asked. | **Reject.** G11.2 needs certificates *durably at survivors before* the loss. On-demand signing yields nothing after a majority is gone. G10.5 needs every committer able to certify its own committed state, which is the keeper's state. |
| (iii) **Layer, mandatory, co-located** | The keeper's `attest` is a pure *output* function of its committed state, run at the end of every WAL round and on `observe`. Certificate storage is an opaque *input* that the kernel stores without interpreting. | **Adopt.** |

**What (iii) means precisely:**
1. The kernel transition `step` never reads a signature, a key or a certificate's validity.
   `store(certificate)` changes only an opaque slot. That makes it a stuttering step for
   `C(s)`, which Lean can state.
2. `attest(committed, stmt) -> Share` is defined only when `TrueOf(committed, stmt)`. That is
   the single law that crosses the boundary (§3.3).
3. Signing is batched per WAL round, so D3's cost is unchanged. There is still no mode: a
   mode would split every theorem in two (TJ §17 D3).
4. As a result, the admission *signature* is deleted (GL #16). The acceptance check
   `valid_reconfigure` keeps the one-slot and valid-ensemble arithmetic and loses
   `admission.verify` (F3). The learner's "I hold everything through the link"
   acknowledgement remains a kernel message, with no signature.

### 2.2 State

The verifier holds no mutable global state. It works on four values:

```text
ChainState  = { stream, index: u64, digest: D, epoch: u64, at: u64,
                ensemble: Vec<MemberRef>, ended: Option<u64> }    // n = |ensemble| = 2f+1, from genesis (OD-2)
Roster      = Map<KeeperId, { key, attestation, zone }>           // pure fold over journal roster records
VerifiedCut = { stream, end, root, chain: Vec<ChainState> }       // only produced by verify_cut
Checkpoint  = ChainState + journal tip                            // private verifier cache, no portable digest (GL #14)
```

The keeper-side attestation state is **existing kernel state, read-only**: committed
`(head, chain_head)`, the `at` of each link, the leaves (never trimmed, G6), the link
digests, and the history keys.

### 2.3 Formats after the cutover (hard cutover, no compatibility)

```text
Leaf       = "logkeeper/leaf\0" ‖ stream:u128 ‖ at:u64 ‖ payload_sha256:[32]
             // delete writer_epoch (derived, F8) and timing (OD-1)
Statement  = "logkeeper/committed\0" ‖ stream:u128 ‖ size:u64 ‖ root:[32] ‖ link:u64 ‖ digest:[32]
             // the ONLY statement kind; replaces Head, Link, Admission (F4)
Round msg  = "logkeeper/round\0" ‖ keeper:u128 ‖ round_size:u32 ‖ round_root:[32]   // unchanged
Link n≥1   = "logkeeper/link\0" ‖ stream ‖ index ‖ previous ‖ epoch ‖ at ‖ kind
  1 Seal         proposal:u128 ‖ identity                      // body is kernel data (GL #18); the verifier ignores it
  2 Reconfigure  slot:u8 ‖ Member ‖ roster_at:u64              // admission share deleted; roster_at added (OD-H4)
  3 End          (empty)                                        // replaces Close(6) and Delete(3) (OD-4)
Genesis    = "logkeeper/genesis\0" ‖ journal ‖ creator ‖ nonce ‖ roster_at:u64 ‖ n:u8 ‖ Member×n
Journal roster record (a RECORD of the journal stream, OD-H3):
           = "logkeeper/roster\0" ‖ (Enroll ‖ Member ‖ zone | Retire ‖ keeper)
```

Enrollment proof of possession is not a statement. If kept, it is a writer-shell check over
its own domain string, `"logkeeper/enroll-pop\0"`. No guarantee needs it (§7, OD-H2).

**Meaning of the one statement.** `Committed{s, size, root, link, digest}` holds iff some
entry prefix `P ⊑ C(s)` has `|records P| = size`, `mth(leaves(records P)) = root`, and its
last link is `link` with digest `digest`. A pair `(size, link)` names an entry prefix exactly
when `at(link) ≤ size ≤ at(link+1)`, which is TJ §3.1's publication cut and Lean's `CutOK`.
From this one meaning:
- a **head under link k** is a `Committed` statement with `link = k`, certified by `f+1` of
  `ensemble(k)`;
- a **link n certificate** is the canonical `Committed{s, at(n), root_at(at(n)), n, digest(n)}`,
  certified by `f+1` of `ensemble(n-1)`. Every holder of the committed prefix can sign it,
  because leaves are never trimmed (G6);
- **Lemma 5's bound** (`size ≤ at(k+1)`) is a corollary of the meaning, not a separate signing rule.

### 2.4 Primitives (exact signatures)

There are two halves. Each pure function is total and returns `Result<_, ProofError>`.

**Keeper side (one primitive, in the kernel boundary's `step` effects, defined here):**

```rust
/// The statements a keeper may sign now: its committed head if it moved, and the
/// canonical link statement for each link committed since `signed`.
pub fn statements(view: &CommittedView, signed: (Lsn, LinkIndex)) -> Vec<Statement>;
/// The attest law, Verus-verified: true iff `stmt` names an entry prefix of `view`.
pub fn true_of(view: &CommittedView, stmt: &Statement) -> bool;
/// Crypto shell (trusted, ring): one signature over the round tree.
pub fn sign_round(signer: &Signer, keeper: KeeperId, stmts: &[Statement]) -> Vec<Share>;
```

`CommittedView` is `{ stream, head, chain_head, ats: &[u64], link_digests: &[D], root_at: fn(u64) -> D }`.

**Verifier (pure, in `history/`):**

```rust
// Merkle (RFC 6962), generic over the hash for Verus and for differential tests
pub fn root_from_path<H: Hasher>(at: u64, leaf: D, size: u64, path: &[D]) -> Result<D>;
pub fn consistency_roots<H: Hasher>(m: u64, n: u64, first: D, path: &[D]) -> Result<(D, D)>;

// Certificates
pub fn quorum(ensemble: &[KeeperId], signers: &[KeeperId], f: usize) -> bool;  // distinct, members, ≥ f+1
pub fn verify_certificate(cert: &Certificate, ensemble: &[Member]) -> Result<()>;

// Chain
pub fn step_link(state: &ChainState, link: &Link, roster: &dyn RosterAt) -> Result<ChainState>;
pub fn head_ok(chain: &[ChainState], stmt: &Statement) -> Result<()>;     // CutOK + End bound + empty-root rule
pub fn epoch_of(chain: &[ChainState], at: Lsn) -> Option<Epoch>;
pub fn domain_ok(zones: &[Zone], f: usize) -> bool;                         // no zone holds > f members (OD-3)

// Composition (these are the RTDB-facing verify methods)
pub fn verify_authority(anchor: &Anchor, s: StreamId, a: &Authority) -> Result<Vec<ChainState>>;
pub fn verify_cut(anchor: &Anchor, cut: &Cut) -> Result<VerifiedCut>;
pub fn verify_inclusion(anchor: &Anchor, p: &Inclusion) -> Result<VerifiedLeaf>; // writer_epoch derived
pub fn verify_archive(anchor: &Anchor, a: &Archive) -> Result<VerifiedArchive>;

// Salvage (G11)
pub fn pick_survivor(cuts: &[VerifiedCut]) -> Option<usize>;               // max end
pub fn page_matches(archive: &VerifiedArchive, page: &Page) -> Result<()>;  // contiguous, ≤ end, sha256 = leaf
```

`Authority` becomes `{ journal_links, journal_cut, roster_records, genesis, links }`.
`roster_records` are the journal's records `1..=max roster_at`. The verifier recomputes their
leaves and checks them against `journal_cut` at that size, so the roster is a fold over a
**verified archive prefix**. This reuses the archive theorem instead of adding a mechanism.

**Async shell** (`src/stream/writer/history.rs`, the `History` trait): it fetches bytes,
calls one pure `verify_*`, and returns the result. It decides only the retry and fallback
order. Its trait loses `consistency` (GL #13). `salvage_read` takes `&VerifiedArchive` and
runs `page_matches` itself (F11, OD-H7).

### 2.5 Delete, merge, move out

| Mechanism | Where | Action | Reason |
| --- | --- | --- | --- |
| `Statement::Link`, `Statement::Admission` | `history/src/share.rs:39-104` | **Merge** into `Statement::Committed` | F4. One statement gives one law (§3.3). |
| Admission share in `Reconfigure`, `valid_reconfigure`'s `admission.verify` | `history/src/chain.rs`, `src/stream/keeper/chain.rs:414-435`, `src/stream/writer/reconfigure.rs:798` | **Delete** | No crypto on the input path (§2.1). The no-fork proof uses the two-majority link, not the admission (TJ §4.8 Lemma 5: "Durability is the admission's job"). |
| `LinkKind::{Close, Delete}` and the `closed_floor`/`deleted` checkpoint fields | `chain.rs` | **Merge** into `End` (OD-4) | G8 |
| `LinkKind::{Enroll, Retire}` and the `roster: Option<&mut Roster>` mode | `chain.rs:283` | **Move** to journal-stream records (OD-H3) | F7. A uniform chain walk. |
| `verify_opening` in genesis verification; `opening.rs`, `opening/{index,transfer}.rs` (880 lines) | `history/src/` | **Move out** (OD-7) | Second ID rule |
| `Leaf.writer_epoch`, `Leaf.timing`, `Timing` | `history/src/proof.rs:17-58` | **Delete** (derive the epoch; OD-1 for timing) | F8 |
| `History::consistency`, `Consistency` as a trait call | `history/src/lib.rs` | **Delete** from the trait. Keep `consistency_roots` inside `verify_cut`. | 0 RTDB sites (GL #13) |
| `Checkpoint::digest` (the portable format) | `chain.rs` | **Delete**. Keep `Chain::resume` as a private cache. | GL #14 |
| `HeadShare` request | wire (TJ §7) | **Fold** into `observe` replies carrying one `Committed` share | GL #7 |
| `CERTIFICATE_SIGNERS = 2`, `[Member; 3]`, `MAX_SHARES = 3` | `share.rs`, `genesis.rs` | **Generalize** to `f+1` and `n` from the genesis | OD-2, F10 |
| `may_sign_link`, `may_sign_head` membership gates | `src/stream/keeper/chain.rs:68-91` | **Replace** with `true_of`. Membership is a verifier eligibility rule, not a keeper safety rule. | §3.3 |
| `verified_failure_domains`, `preserves_failure_domains` | `src/stream/writer/authority.rs:382-401` | **Delete** (GL #9). The verifier's `domain_ok` makes the property an invariant. | OD-3 |
| `verified_writer_epoch` | writer | **Keep** as an accessor over `epoch_of` | 17 RTDB sites (GL #11) |

---

## 3. Core laws (ready to become Lean theorems)

The notation follows GL §2. `C s : List Entry` is the committed entry sequence (from
`Kernel.Committed`). `records`, `links` and `at` are as in `StreamReconfiguration.lean:24-56`.
`mth` is the RFC 6962 Merkle tree hash. `Honest k := k ∉ Stolen`.

### 3.1 Crypto model (hypotheses, never axioms)

```lean
structure CryptoModel where
  H        : List UInt8 → Digest
  HInj     : Function.Injective H                    -- A-crypto (symbolic CR)
  trunc    : Digest → StreamId
  TruncInj : ∀ g g', built g → built g' → trunc (H g) = trunc (H g') → g = g'   -- D1
  Valid    : Key → Msg → Sig → Bool
  Signed   : Key → Msg → Prop                        -- what the honest holder actually signed
  EUF      : ∀ k m σ, Valid k m σ → k ∉ Stolen → Signed k m
```

### 3.2 Merkle laws (`Attest/Merkle.lean`)

- **M1 `mth_injective`**: `HInj → mth xs = mth ys → xs = ys`. This needs the `0x00`/`0x01`
  domain bytes, and it implies `|xs| = |ys|`.
- **M2 `inclusion_sound`**: `incRoot at leaf size path = some (mth ys) → |ys| = size → ys[at-1] = leaf`.
- **M3 `consistency_sound`**: `consRoots m n r₁ path = some (r₁, mth ys) → |ys| = n → m ≤ n → r₁ = mth (ys.take m)`.
- **M4 `inclusion_complete`, `consistency_complete`**: the paths built by `Tree::inclusion`
  and `Tree::consistency` verify. This is a fidelity law: it shows the verifier is not
  "reject everything".
- **M5 `split_spec`**: `split n` is the largest power of two `< n`, for `n ≥ 2`.

### 3.3 The single interface law (`Attest/Keeper.lean`)

- **K1 `attest_truthful`**: `Honest k → Signed (key k) (roundMsg k r) → stmt ∈ round r →
  TrueOf (committedView k t) stmt` for some time `t`.
- **K2 `true_of_holds`**: `TrueOf (committedView k t) stmt → Holds (C s) stmt`. This is the
  only place this layer imports the kernel: it uses G1 (a keeper's committed prefix is a
  prefix of `C s`) and G6 (leaves are never trimmed).
- **K3 `store_stutters`**: `step st (Store cert) = st' → C' s = C s`. Certificates never
  change committed history.
- **K4 `acceptance_crypto_free`** (a meta-law): the kernel `step` does not mention
  `CryptoModel`. In Lean, `Kernel.step` is defined in a file that does not import `Attest.Crypto`.

### 3.4 Certificates

- **C1 `quorum_has_honest`**: `|E| = 2f+1 → |Stolen ∩ E| ≤ f → Quorum E signers → ∃ k ∈ signers, Honest k`.
  This is today's `certificate_has_genuine_signer` (`StreamReconfiguration.lean:173`), restated for `n`.
- **C2 `certified_holds`**: `verifyCertificate cert E = ok → A-keys(E) → Holds (C s) cert.stmt`,
  from C1 + EUF + share path soundness (M2 over the round tree) + K1 + K2.

### 3.5 Chain, cut, inclusion, archive (G10)

- **V1 `verified_chain_committed`**: `verifyAuthority A s auth = ok chain → links(auth) <+: links (C s)`,
  and every `ChainState.ensemble` equals the ensemble that `C s` assigns at that link.
  The proof is by induction on `n`. Link `n`'s certificate is checked against
  `ensemble(n-1)`, which the induction hypothesis already shows to be committed, so A-keys
  applies to it. C2 then gives `Holds (Committed{.., n, digest n})`, and HInj identifies
  the link bytes. The base case is the genesis: `TruncInj` gives one genesis per `s`, and the
  journal side uses the same argument from the anchor.
- **V2 `roster_sound`**: the roster that `verifyAuthority` computes at `p` equals the fold over
  `records (C journal)` through `p`. This follows from V4 applied to the journal stream.
- **V3 `cut_sound`**: `verifyCut A c = ok v → ∃ P <+: C s, |records P| = v.end ∧ mth (leaves P) = v.root`.
- **V4 `archive_sound`**: `verifyArchive A a = ok v → a.leaves = leaves (records (C s)).take v.end`.
- **V5 `inclusion_sound`**: `verifyInclusion A p = ok l → (records (C s))[l.at - 1].digest = l.payload ∧
  epochOf chain l.at = committedEpoch (C s) l.at`. The second conjunct needs the kernel
  lemma "a record after `Seal` link `n` was committed under that link's epoch" (TJ §3.1),
  which G2 owns.
- **V6 `no_fork`** (G10.1): `verifyCut A c₁ = ok v₁ → verifyCut A c₂ = ok v₂ → v₁.stream = v₂.stream →
  (v₁.end ≤ v₂.end → v₁.root = mth (take v₁.end L₂))`, where `L₂` is the leaf list behind
  `v₂`, and both chains agree on every shared index. It follows from V3 twice and M1.
- **V7 `chain_facts`** (G10.3): the last `ChainState`'s `epoch`, `ensemble` and `ended` equal
  those of `C s` at that link.
- **V8 `stable_under_extension`** (G10.4): `verifyCut` reads only links `≤ head.link + 1`.
  So appending links, including rotation, retirement and `End`, never invalidates a cut
  that verified. `resume (checkpoint of verified prefix)` gives the same result as walking
  from the genesis.
- **V9 `committers_can_certify`** (G10.5): for every committed `Committed` statement at link
  `k`, `f+1` honest members of `ensemble(k)` whose committed prefix covers it satisfy
  `TrueOf`. So a certificate exists without the writer. This is an existence law, a
  completeness counterpart to C2.
- **V10 `domain_verified`** (G4 verifier half): `verifyAuthority = ok chain → ∀ st ∈ chain, domainOK (zones roster st.ensemble) f`.
- **V11 `end_terminal`** (G8 verifier half): if `End` is at index `e` in the verified chain,
  then every later link has `at = at(e)` and kind `Seal` or `Reconfigure` (OD-H5), and every
  verified head under `k ≥ e` has `size = at(e)`.

### 3.6 Salvage (G11)

- **S1 `survivor_prefix`** (G11.3): `verifyCut A Sₖ = ok v → records (C s) through v.end` are
  committed. Two survivors agree on `min(endᵢ, endⱼ)` (V6).
- **S2 `page_sound`**: `page_matches (verifyArchive ..) page = ok → ∀ r ∈ page, r = (C s)[r.at]`.
  By M1, a matching SHA-256 identifies the record.
- **S3 `declared_loss`** (G11.4): `pick_survivor cuts = some i → ∀ j, cuts[j].end ≤ cuts[i].end`.
  The salvaged history is exactly `records (C s) |>.take (cuts[i].end)` restricted to
  `[F, end]`. Nothing above it is claimed.
- Coverage (how close `max end` is to the true head) is **not** a law (OD-8).

### 3.7 Lean module structure

```text
Logkeeper/Kernel/…            (kernel boundary; exports Committed, Entry, CutOK, epochOf-committed)
Logkeeper/Attest/Crypto.lean      CryptoModel (hypotheses)
Logkeeper/Attest/Merkle.lean      mth, split, incRoot, consRoots; M1–M5
Logkeeper/Attest/Statement.lean   Committed statement, Holds, encode + injectivity
Logkeeper/Attest/Keeper.lean      TrueOf, K1–K4
Logkeeper/Attest/Certificate.lean Quorum (generic n), C1–C2
Logkeeper/Attest/Chain.lean       step, verifyAuthority, roster fold; V1, V2, V7, V10, V11
Logkeeper/Attest/Cut.lean         verifyCut/Inclusion/Archive; V3–V6, V8, V9
Logkeeper/Attest/Salvage.lean     pick, pageMatches; S1–S3
```

**Keep, restate or retire existing Lean:**

| File or declaration | Action |
| --- | --- |
| `StreamReconfiguration.lean`: `Entry`, `records`, `links`, `link_takes_no_lsn`, `rank_is_prefix_order`, `committed_*_agree`, `committed_entries_agree_across_reconfiguration`, `two_copies_after_change`, `admission_transfers_prefix` | **Keep**, owned by the kernel boundary (G1, G4). This layer imports them. |
| same: `atOf`, `CutOK`, `cut_bounds_later_links`, `head_under_link_is_bounded`, `head_past_link_commits_it` (l.145–170) | **Move** to `Kernel` (a cut is a kernel notion). `Attest.Statement` uses them for `Holds`. |
| same: `certificate_has_genuine_signer` (l.173) | **Restate** as C1 over generic `n`. Its proof is reusable as is. |
| same: `certified_statement_is_committed` (l.190) | **Retire**. Its conclusion is a hypothesis (F2). C2 replaces it with real content. |
| same: `Genesis`, `CollisionResistant`, `one_genesis_per_stream`, `fresh_nonce_gives_fresh_id` (l.428–451) | **Restate** inside `CryptoModel.TruncInj`. The theorems become V1's base case. |
| same: `mayCreate`, `deleted_id_is_never_recreated` (l.453–465) | **Retire** in favour of G8 `End` (kernel boundary). |
| `JournalRefinement.Majority` | **Keep**, generalize to `n` (GL #25), and use it in `Quorum`. |
| `Kernel.lean`, `StreamReplacement.lean` | **Retire** (GL #24, #25). |
| No Merkle or verifier module exists today | **New**: everything in `Attest/` (F1). |

---

## 4. Rust shape, Verus laws and the Verus-to-Lean link

### 4.1 Verified kernel versus shell

| Layer | Files | Verified by |
| --- | --- | --- |
| **Pure verifier decisions** (no crypto calls, inputs are digests and booleans) | new `history/src/verify/rules.rs`: `quorum`, `step_link_rule`, `head_ok_rule`, `epoch_of`, `domain_ok`, `cut_bounds`, `pick_survivor`, `page_positions_ok` | Verus area `history_rules`, linked |
| **Merkle recursion, generic `H: Hasher`** | `history/src/merkle.rs`: `split`, `inclusion_root`, `root_from_path`, `consistency_roots`, `verify_consistency` | Verus area `history_merkle`. `parent` and `leaf` are uninterpreted spec fns. Linked. |
| **Canonical encodings** | `history/src/encoding.rs`, `Statement::bytes`, `Link::bytes`, `Leaf::bytes`, round message | Verus area `history_encoding`: `decode ∘ encode = id`, `encode` injective, and the domain prefixes pairwise prefix-free. This is what lets EUF on *bytes* imply facts about *statements*. |
| **Keeper attest** | `src/stream/keeper/chain.rs`: `true_of`, `statements` | Existing area `stream_chain`, restated. Linked to `Attest.Keeper.TrueOf`. |
| **Composition** | `history/src/{chain,proof,share}.rs`: `verify_authority`, `verify_cut`, … | They call only the verified rules plus the trusted primitives below. They are covered by tests, differential replay and the mutation controls (§5), not by Verus. The control flow is straight-line. |
| **Trusted primitives** | `sha2::Sha256`, `ring` Ed25519 | Premise (A-crypto). Instantiated as `Hasher` and `Valid`. |
| **Async shell** | `src/stream/writer/history.rs` (`History` impl), `certify.rs` | Fetch, call one `verify_*`, return. No decision beyond fallback order. Reviewed only. |

The shape copies the pattern that already works in `src/stream/keeper/chain.rs:1-112`: scalar
predicates under `#[cfg_attr(verus_keep_ghost, verus_spec(...))]`, with the crypto and
storage code behind `#[cfg(not(verus_keep_ghost))]`.

### 4.2 Verus laws (`laws.rs`, one named law per Lean theorem it feeds)

| Area | Law | Feeds |
| --- | --- | --- |
| `history_rules` | `a_quorum_needs_f_plus_one_distinct_members` | C1 |
| | `a_seal_raises_the_epoch`, `a_reconfigure_keeps_the_epoch_and_changes_one_slot`, `a_link_continues_index_digest_and_at`, `nothing_follows_end_but_seal_or_reconfigure_at_its_at` | V1, V11 |
| | `a_reconfigured_member_is_in_the_roster_at_or_before_the_link`, `no_zone_holds_more_than_f` | V10 |
| | `a_head_under_k_lies_in_its_cut`, `a_head_after_end_equals_end` | V3, V11 |
| | `the_epoch_of_a_record_is_the_last_link_strictly_before_it` | V5 |
| | `a_cut_end_is_at_most_its_head`, `equal_end_needs_equal_root_and_empty_path` | V3 |
| | `the_picked_survivor_has_the_greatest_end`, `a_page_is_contiguous_from_its_floor_and_within_the_cut` | S2, S3 |
| `history_merkle` | `split_is_largest_power_below`, `inclusion_root_equals_spec`, `consistency_roots_equals_spec`, `a_path_is_consumed_exactly` | M2–M5 |
| `history_encoding` | `encodings_round_trip`, `encodings_are_injective`, `domains_are_prefix_free` | §3.1 |
| `stream_chain` (restated) | `a_keeper_attests_only_prefixes_of_its_committed_cut` (replaces `may_sign_head` and `may_sign_link`), `a_keeper_signs_the_committed_head_not_the_accepted_tail` (kept), `a_link_continues_the_chain_tail_at_the_record_tail` (kept, with `End` in place of `Delete`) | K1 |

### 4.3 Verus-to-Lean link equivalences (add a `history` entry to `verification/link/specs.json`)

| Verus spec fn | Lean definition |
| --- | --- |
| `quorum` | `Attest.Certificate.Quorum` (over `JournalRefinement.Majority`, generic `n`) |
| `step_link_rule` | `Attest.Chain.stepRule` |
| `head_ok_rule` | `Kernel.CutOK` ∧ `Attest.Chain.endBound` |
| `epoch_of` | `Attest.Chain.epochOf` |
| `domain_ok` | `Kernel.DomainRule` (shared with the G4 boundary) |
| `spec_split`, `spec_inclusion_root`, `spec_consistency_roots` | `Attest.Merkle.split`, `.incRoot`, `.consRoots` |
| `true_of` | `Attest.Keeper.TrueOf` |
| `pick_survivor`, `page_positions_ok` | `Attest.Salvage.pick`, `.pagePositions` |

**Translator work.** The Merkle specs call `parent` and `leaf`, which are uninterpreted. The
translator (`verification/link/translate.py`) must map a Verus `uninterp spec fn` to a Lean
section `variable`. The equivalences are then stated for all `H`, and they specialize to
`CryptoModel.H`. This is the only new representation rule. Digests map to `List UInt8` of
length 32, as bytes already do (`verification/link/README.md` "Representations").

**Link controls** (`verification/link/controls.json`): for each equivalence, one Verus-side
comparison flip, one dropped conjunct, and one Lean-side changed definition, as today.

---

## 5. Evidence besides proofs

### 5.1 Trace replay (extends `lean/run_stream_traces.py` and `check_stream_trace.lean`)

The seeded simulators (`seeded_stream_journal`, `seeded_reconfiguration`,
`seeded_keeper_loss_repair`) record three new event rows:
1. `Attest{keeper, round, stmts}`: Lean checks `TrueOf` against that keeper's replayed
   committed view at that round (K1 on real traces).
2. `Store{keeper, cert}`: Lean checks that the committed state is unchanged (K3).
3. `Proof{kind, bytes, verdict}` for every `History` call: the simulator's oracle `C(s)`
   checks the accepted proofs against V3–V5, and the rejected ones against completeness
   (M4, V9), so a verifier that over-rejects fails replay.

The simulation also gains the two events TJ §18 says are missing: `certified head
piggybacked` and `lone survivor salvage`. With them, S1–S3 are replayed on real loss traces.

### 5.2 Differential verification

The Rust verifier is generic over `Hasher`. Under `cfg(test)`, a structural hasher (a
canonical term encoding) lets the Lean `Attest.Cut.verifyCut` be **evaluated** (`#eval`) on
the same serialized proofs. A fuzzer (proptest over the `history/src/tests.rs` fixtures)
mutates proofs and requires Rust and Lean to agree on accept or reject. This tests the
composition layer that Verus does not cover.

### 5.3 Negative controls (each mutation must fail the named law)

Verus controls edit shipped `history/src/**` or `src/stream/keeper/chain.rs`, following
`verification/verus/README.md`. The "attack" column is a `history/src/tests.rs` adversary
holding `f` stolen keys.

| # | Mutation | Must fail | Attack it lets through |
| --- | --- | --- | --- |
| N1 | `quorum` accepts `f` signers | `a_quorum_needs_f_plus_one_distinct_members`, link `quorum` | One stolen key certifies a forged head |
| N2 | Drop the distinct-signer check | same | One key signs twice |
| N3 | Look a share's signer up in the roster instead of `ensemble(k)` | V1 (Lean), `step_link_rule` link | A retired key certifies |
| N4 | Remove the `size ≤ at(k+1)` bound | `a_head_under_k_lies_in_its_cut` | An old-ensemble minority plus an honest outgoing share certifies past the hand-off |
| N5 | Drop `previous == state.digest` | `a_link_continues_index_digest_and_at` | Chain splice |
| N6 | Seal with `epoch ≥ state.epoch` instead of `>` | `a_seal_raises_the_epoch` | Two seals at one epoch |
| N7 | Reconfigure changes two slots or the epoch | `a_reconfigure_keeps_…` | Ensemble swap without both majorities |
| N8 | Allow a head size `> End.at` | `a_head_after_end_equals_end` | Records after the end |
| N9 | `inclusion_root`: swap `parent(left, right)` in one branch | `inclusion_root_equals_spec` | Second preimage at another index |
| N10 | `consistency_roots`: `earlier < split` instead of `<=` | `consistency_roots_equals_spec` | — (completeness break) |
| N11 | `root_from_path`: skip the "path fully consumed" check | `a_path_is_consumed_exactly` | Proof extension |
| N12 (Lean) | Leaf and node share a domain byte | `mth_injective` fails to build | Leaf/node confusion |
| N13 | `epoch_of` uses `≤` instead of `<` | `the_epoch_of_a_record_is_the_last_link_strictly_before_it` | Mislabelled writer |
| N14 | `true_of` admits `size > head` (sign the tail) | `a_keeper_attests_only_prefixes…` | Uncommitted suffix certified |
| N15 | Drop the domain prefix of `Statement::bytes` | `domains_are_prefix_free` | Round message reinterpreted |
| N16 | `pick_survivor` picks the min, or `page_matches` skips the digest | S3, `a_page_is_…` | Silent salvage loss or bad records |
| N17 | `domain_ok` uses `≥ f` / `> f+1` | `no_zone_holds_more_than_f` | Two members in one zone |
| N18 | Reconfigure member not in `roster(roster_at)` is accepted | `a_reconfigured_member_is_in_the_roster…` | Reintroduced retired key (F6) |

**Reachability witnesses** (the assumption is necessary): with `f+1` stolen keys, the test
adversary *must* produce a fork that verifies. This shows A-keys is used, not vacuous. With
the TLC `link-outgoing-only` control (TJ §4.8), the existing TLC fork shows that the
two-majority link is needed.

---

## 6. Implementation steps (ordered, with file ownership and gates)

The ownership column lists files this boundary owns exclusively. Rows marked *shared* need the
named boundary's agreement on the same wave.

| Step | Work | Files | Acceptance gate |
| --- | --- | --- | --- |
| **H0** | Lean crypto model and Merkle laws | new `verification/lean/Logkeeper/Attest/{Crypto,Merkle}.lean`; `Logkeeper.lean` import | `lake build`; M1–M5 proved; `#print axioms` shows only `propext`, `Classical.choice`, `Quot.sound`; N12 Lean control fails |
| **H1** | Format cutover in `history/`: one `Statement`, slim `Leaf`, links `{Seal, Reconfigure{roster_at}, End}`, roster records, genesis `roster_at` and `n`, generic `f`; delete `opening*`, `Timing`, `Checkpoint::digest` and `History::consistency` | `history/src/{share,proof,chain,genesis,encoding,lib,archive}.rs`; new `history/src/roster.rs`; delete `history/src/opening.rs`, `history/src/opening/` (*shared with the keyed-opening move-out, OD-7*) | `history/src/tests.rs` rewritten, including the missing `End` tests (F5) and N1–N18 as attack tests; `cargo test -p journal-history` green on a host with disk |
| **H2** | Extract the pure rules and make Merkle generic over `Hasher` | new `history/src/verify/rules.rs`; `history/src/merkle.rs` | New Verus areas `verification/verus/history_{rules,merkle,encoding}/` verify with baseline counts; each control in §5.3 fails at its law |
| **H3** | Lean Attest model | `verification/lean/Logkeeper/Attest/{Statement,Keeper,Certificate,Chain,Cut,Salvage}.lean`; edit `StreamReconfiguration.lean` per §3.7 (*shared with the kernel boundary* for the `CutOK` move) | V1–V11, C1–C2, K1–K4 and S1–S3 proved; axiom audit; `certified_statement_is_committed` removed |
| **H4** | Link | `verification/link/{specs.json,translate.py,Equivalences.lean,controls.json,inventory.md}` | `python3 verification/link/run.py` passes; every §4.3 row has an equivalence and three controls |
| **H5** | Keeper attest | `src/stream/keeper/{round.rs,chain.rs}`; `verification/verus/stream_chain/{laws.rs,area.json,README.md}`; wire fold of `HeadShare` into `observe` in `src/stream/wire.rs` (*shared with the protocol boundary*) | `stream_chain` area re-verifies with `true_of`; admission verify gone from `valid_reconfigure`; keeper chain tests green |
| **H6** | Writer shell | `src/stream/writer/{history.rs,certify.rs,authority.rs,reconfigure.rs}`, `src/stream/journal.rs` (enrollment as a record, PoP domain) | Writer `history` and `certify` tests green; `salvage_read` uses `page_matches`; `verified_failure_domains` deleted |
| **H7** | Trace replay and differential | `src/stream/keeper/simulation/*` (event rows), `verification/lean/run_stream_traces.py`, `verification/lean/check_stream_trace.lean`, `history/src/tests.rs` (proptest differential) | Replay passes on the seed range; injected faults (N4, N14) fail replay; differential agreement on ≥ 10⁵ mutated proofs |
| **H8** | Documents | `verification/target-journal.md` §4, §9, §10.2, §16, §18; `verification/formal-inventory.md` (G10/G11 rows, eight plus three Verus areas, Merkle coverage) | `check_journal_wire.py` passes; FI lists every theorem above with its status |

Dependencies: H0 → H3 → H4. H1 → H2 → H4. H1 → H5 → H6 → H7. H8 comes last. H0 and H1 can run in parallel.

---

## 7. Owner decisions

Each of these changes an existing product guarantee, contract or format. Each lists options
and a recommendation.

**OD-H1. Where authentication sits** (restates D3; changes TJ §4.4–4.5).
- Options:
  - (a) as built: signing per round, plus signature checks at acceptance;
  - (b) a mandatory, co-located layer over committed state with no crypto at acceptance (§2.1);
  - (c) a detached or on-demand certifier.
- **Recommend (b).** It keeps D3's cost and "no mode", proves G1–G9 with no keys, and reduces
  G10 to one interface law (K1–K2). (c) fails G11.2 and G10.5.

**OD-H2. One statement kind** (format; deletes `Link` and `Admission` statements and the
admission share).
- Options:
  - (a) keep three kinds;
  - (b) one `Committed` statement whose meaning is "a prefix of `C(s)`", with eligibility
    (`ensemble(k)` for heads, `ensemble(n-1)` for links) as a verifier rule.
- **Recommend (b).** It is one law instead of three, and the Lemma 5 bound becomes a corollary.
  The cost is about 64 more bytes per link certificate in an `Authority`. Enrollment proof of
  possession becomes a writer-shell check over its own domain, or is dropped (no G needs it).

**OD-H3. Roster changes as journal records, not links** (confirms GL #19, which was "to
confirm in step 1").
- Options:
  - (a) `Enroll`/`Retire` links, as today;
  - (b) records of the journal stream, with the roster a fold over a verified journal archive
    prefix, and the journal stream's floor fixed at 1.
- **Recommend (b).** The chain walk becomes uniform for every stream (F7), the keeper knows
  three link kinds, and roster soundness is V4 reused.
- Cost: an `Authority` carries the journal's roster records through `max roster_at`, which is
  about as large as today's certified `Enroll` links. The journal stream may never be trimmed.

**OD-H4. Verified roster membership for every ensemble** (strengthens G4 and G10.3; closes F6).
- Options:
  - (a) only the genesis is checked against the roster (today);
  - (b) `Reconfigure` binds `roster_at ≤ link.at`; verifiers require the incoming member, key
    and zone to be in `roster(roster_at)`, and `domain_ok` to hold for the new ensemble.
- **Recommend (b).** It is the only way OD-3(c) can be *verified* rather than trusted, and it
  stops a certified `Reconfigure` from reintroducing a retired key.

**OD-H5. What may follow `End` in a verified chain** (interprets G8's "no epoch extends the stream").
- Options:
  - (a) nothing (today's `Delete`);
  - (b) `Seal` and `Reconfigure` at `at = End.at`, and no records (today's `Close`, `chain.rs:309-318`).
- **Recommend (b).** G8 also says "membership changes stay allowed until the stream is fully
  trimmed". An idle ended stream can only be repaired (G14.2) by a repairer that seals a new
  epoch. G8's wording should read "no *record* extends the stream".

**OD-H6. Destroying history keys** (makes A-keys dischargeable; fixes the TJ §4.10 drift, F9).
- Options:
  - (a) operator removes key files by hand (today);
  - (b) the keeper overwrites, deletes and directory-syncs a key file once no chain tail names
    it and every link it must sign under that key has a stored certificate, then reports it
    destroyed;
  - (c) (b), plus verifiers optionally pinning checkpoints (RTDB already records verified
    cuts, S3).
- **Recommend (b).** A-keys covers keys stolen *after* a member left, forever. Without
  destruction, a later theft of `f+1` old keys of any past ensemble forks the authority from
  that link on. The theory cannot rule this out, so key custody must.

**OD-H7. Logkeeper verifies salvage pages** (strengthens G11.2; small RTDB API change).
- Options:
  - (a) the consumer compares records with leaves (today, RTDB R3);
  - (b) `salvage_read(&survivor, &VerifiedArchive, from, max)` runs `page_matches` and returns
    only verified records.
- **Recommend (b).** It moves a soundness check from the consumer into the verified kernel (S2).

**Inherited, not re-decided here:**
- OD-1 (timing leaves the `Leaf`; RTDB's `VerifiedLeaf.timing` and `Timing` disappear);
- OD-2 (generic `n`; this boundary's `quorum` and Lean are generic from H0);
- OD-3, OD-4, OD-7, OD-8;
- D1 (the 128-bit `StreamId`). The proofs name it as `TruncInj`. Of all the premises, a
  violation of this one alone breaks G10.1. That is acceptable under D1's reasoning, but it is
  why the hypothesis is separate.
