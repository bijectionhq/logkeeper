# Step 0: one guarantee list (proof-first lens)

Draft, 2026-12-02. Snapshot: `origin/main` 521ad12d of Logkeeper (this checkout) and RTDB
`origin/main:dev/doc/rtdb-multi-writer-driven.md` (cited below as **RTDB §n**). Logkeeper's
spec is `verification/target-journal.md` (**TJ §n**). Formal inventory:
`verification/formal-inventory.md` (**FI**).

Lens: every guarantee below is stated so that it is a Lean theorem over a small kernel
transition system, and so that the Rust that implements it is a Verus-verified total
transition function linked to that Lean definition. Where an existing guarantee is not
stateable that way, the draft says so and proposes a restatement.

---

## 0. Inputs reconciled

| Source | IDs | Where |
| --- | --- | --- |
| Formal inventory | J1-J6, C1-C6, R1-R2 | FI "Properties" |
| RTDB journal requirements | A1-A9 | RTDB §2.2 |
| RTDB harness | H1-H9 | RTDB §4.14, TJ §13 |
| RTDB product guarantees | G1-G7, W1-W5, C1-C4 (RTDB's), T0-T3, I1-I4, R1-R5, S1-S3 | RTDB §4.2-§4.11, §5 |
| Trust model | crash-fault keepers, < majority keys stolen ever, trusted writers | TJ §1 "Trust model" |
| Implicit | timed originals, quorum clock samples, failure domains, salvage, signatures, immutability, quotas, trim, delete/close | TJ §4.3, §6.3-6.4, §9; `src/stream/writer/authority.rs:381-397` |

The RTDB adapter actually calls more than the seven verbs. From
`rust/crates/journal-logkeeper/src/{lib.rs,history.rs}` on RTDB `origin/main`:
`confirm_writer_head`, `retained_prefix` (= `observed_head`), `published_prefix`,
`mark_replay`, `trim_with_checkpoint` (= `trim_with_bookmark`), `close`, `close_at`,
`open_keyed`, `namespace_genesis`, `release_finished_writer`, `verified_failure_domains`,
`verified_writer_epoch`, `verified_ensemble`, `sample_clock`, `timed_original_capacity`,
`append_timed_original`, `prove_timed_original`, `cut`, `inclusion`, `archive`,
`survivors`, `salvage_read`, `salvage_archive`. The guarantee list must account for each of
them (section 3 does).

## 1. Fault and trust model (stated once, used by every guarantee)

- **F-crash.** Keepers are crash-recovery and follow the protocol. Any number may crash,
  restart, or be partitioned; messages may be lost, duplicated, reordered (TJ §1, §16;
  seeded simulation faults). No timing assumption for safety.
- **F-storage.** The three storage premises of TJ §15.1 (file sync, directory sync, atomic
  rename) and the single CRC premise. Damage beyond them is a lost member (TJ §15.2).
- **F-loss(f).** At most `f` members of any governing ensemble of size `n = 2f + 1` are
  permanently lost. Today `n = 3`, `f = 1` is hard-coded (`Ensemble = Member × 3`, TJ §4.3;
  `abbrev KeeperId := Fin 3` in `lean/Logkeeper/StreamJournal.lean:10`;
  `Slot::{First,Second,Third}` in `src/stream/proposer/mod.rs`). See OWNER DECISION OD1.
- **F-domain.** Failure domains (zones) named in the roster fail independently
  (FI "Premises": "independent AZ failure").
- **T-keys.** For every ensemble that ever governs a link or a head, fewer than a majority
  of its history keys are ever stolen, including after the keeper leaves it (TJ §1).
  SHA-256 collision resistance at 128 bits for `StreamId`; Ed25519 unforgeability (FI).
- **T-writers.** Writers and the repairer are authenticated (mTLS identity), authorized,
  and follow the protocol (TJ §1, §10.1). Full BFT is out of scope.
- **T-clock(ε).** A keeper's clock source reports true time within its stated error
  (FI "bounded clock error for timed originals"). Used only by G10.
- **P-sync.** For liveness only: eventually, message delay and processing are bounded
  (partial synchrony), and Tokio is fair (FI premise).

Proof-first rule: every safety guarantee (G1-G9) must be a Lean theorem that uses only
F-crash, F-storage, F-loss, T-keys and T-writers as hypotheses. P-sync appears only in
G11-G12. T-clock appears only in G10.

---

## 2. The guarantee list

Twelve guarantees. G1-G7 are the **kernel** (agreement, fencing, durability, observation,
retention, identity). G8-G10 are the **attestation layer**, defined as a pure function of
the kernel's committed state plus keys and clocks. G11-G12 are **liveness**.

### G1. Prefix agreement (safety)

**Statement.** For each stream there is one committed entry sequence `C`. Every keeper's
committed prefix (records and links, ordered as entries) is a prefix of `C`, and `C` only
grows. At most one entry is committed at each entry index, so at most one record per LSN
and one link per chain index. This holds across any sequence of seals and
reconfigurations.

**Assumptions.** F-crash, F-storage, F-loss(f), T-writers. No clocks.

**Forcing need.** RTDB G3 ("Followers apply exactly the committed records in order"),
G6 ("exact recovery"), §4.5 "Exactness" ("a committed record at position x is immutable").
Every other guarantee is stated over `C`.

**Replaces.** J1 (agreement half), C1, `StreamReconfiguration.committed_entries_agree_across_reconfiguration`,
`StreamJournal.committed_contiguous_and_irrevocable`, `PrefixAgreement.every_chosen_prefix_agrees`.

**Lean.** Keep `PrefixAgreement` and `DurableAcceptor` as the abstract theorems; keep
`StreamReconfiguration.committed_entries_agree_across_reconfiguration` as the main
statement. Restate `StreamJournal` with a generic `n` (today `Fin 3`). The rank lemma
`rank_is_prefix_order` (J3) is not a guarantee; it is a lemma of G1 and should be listed
under G1, not as its own property.

### G2. Record-position contract (safety)

**Statement.** Positions count records only (links take no LSN). `C` restricted to
records is contiguous `1..=head`. `append(e, at, rs)` with `at == head + 1` commits some
prefix `rs[0..k]` at `at..at+k-1` and nothing else (k = n on `Ok`; k = 0 on a definite
error; any k on `Unavailable`). An identical retry at a retained position returns the
same last LSN; a different record at a committed position returns `Conflict`. A read
returns exactly committed records `[from, ..]`, never an accepted-but-uncommitted one.

**Assumptions.** G1's.

**Forcing need.** A1 (RTDB §2.2: `at == head + 1`, `through == floor - 1`, timed
originals at `companion + 1`), A3 (prefix-committed group, identical retry, `Conflict`
on overlap), RTDB G4 ("retry returns original"), RTDB §4.5 `read_through`.

**Replaces.** J1 (contiguity half), A1, A3, D7, R2 (I/O guards), contract text
"Committed records are contiguous and immutable" (TJ §10.1), RTDB I2.

**Lean.** `StreamReconfiguration.link_takes_no_lsn`, `StreamJournal.append_is_conditional_and_idempotent`,
`read_returns_exact_committed_records`. The batch-prefix outcome is today a Verus law
(`verification/verus/stream_append_batch`) without a Lean counterpart in
`link/specs.json`; add one.

### G3. Exclusive writer (safety)

**Statement.** `seal(e)` by proposer `p` returns head `h` such that (a) every append
acknowledged before `seal` was invoked is at or below `h`; (b) after it returns, no
append at epoch `< e`, or at `e` by a different proposal, ever commits; (c) a reply of
`Fenced` to an append means none of its records committed or ever will (definite);
(d) a reconfiguration by the live writer never fences it (A7). Within an epoch, all
entries come from one proposer in one order.

**Assumptions.** G1's.

**Forcing need.** RTDB W1 ("Only an epoch sealed by this process's Writer appends or
trims, and Logkeeper enforces it"), G1 handoff ("seal covers every acknowledged append"),
G2 ("one writer"), G7 ("Fenced or Unavailable withdraws"), A7.

**Replaces.** J2, C5, C6, A7, RTDB W1, `StreamJournal.seal_fences_and_covers_acknowledged_appends`,
`late_lower_epoch_cannot_extend_after_seal`, Verus `stream_proposer` "Fenced report".

**Lean.** Existing theorems suffice for (a)-(b). (c) is today only a Verus law in
`stream_proposer` (FI C6 "Shipped-verified", no Lean): add the Lean statement
"`Fenced` ⇒ not in `C`" over the I/O automaton and link it.

### G4. Durability of acknowledged records, with stated exposure (safety)

**Statement.** If `append` returned `Ok(last)`, then every record through `last` is
durable on a majority of the governing ensemble, and that majority spans at least
`f + 1` distinct failure domains. Under F-loss(f) it stays in `C` and readable from some
member forever (until trimmed or the stream ends). Every committed membership change
preserves this: the incoming member holds the full committed history before the change
takes effect, and the change does not reduce the number of distinct domains in the
ensemble unless no spare exists (then the stream is reported `Degraded`). A third party
can read the exposure (the domains of the current ensemble) from the verified authority.

**Assumptions.** F-crash, F-storage, F-loss(f), F-domain.

**Forcing need.** RTDB G1 ("Lossless through any single-zone loss", §4.8 ladder),
RTDB §4.10 ("a `Reconfigure` link admits a spare only once it holds the full history"),
RTDB `db/src/journal.rs:224-231` `require_protected_journal` calls
`verified_failure_domains` before replicated replay.

**Replaces.** J5 (durable before reply), C4 (two copies after change), TJ §10.1
"two durable copies in different zones", `Kernel.two_durable_locations_survive_one_loss`,
`StreamReconfiguration.two_copies_after_change`, `admission_transfers_prefix`,
`writer/authority.rs:390` `preserves_failure_domains`, the commit "Preserve distinct
journal failure domains during reconfiguration" (8ff21e5b).

**Proof-first note.** Today the domain rule is a writer-side check
(`!distinct(current) || distinct(proposed)`, `writer/authority.rs:392`), so no verifier
or keeper enforces it, and no Lean or Verus statement covers it. OWNER DECISION OD8
proposes making it a chain-verification rule so G4's exposure clause is a theorem about
any verified chain.

### G5. Fresh observation (safety)

**Statement.** `head` has two strengths, both returning one view
`{head, epoch, floor}` from a single linearization point:
- **Linearizable.** The head existed during the call and covers every append acknowledged
  before the call began; `epoch` was the sealed epoch on a majority at that point, so a
  writer that sees its own epoch knows it was not fenced before the point (today's
  `confirm_writer_head`). May block until a new seal while an accepted tail is unpublished.
- **Acknowledged.** Non-blocking: the head is committed and covers every acknowledged
  append before the call, but is not monotone across observers (today's
  `published_prefix`).

**Assumptions.** G1's.

**Forcing need.** RTDB §4.5 ("A linearizable read admitted by the writer confirms its
sealed epoch on a fresh quorum"; `multi/read_fence.rs`, `multi/cold_sql.rs`,
`multi/store_floor.rs` call `confirm_writer_head`), RTDB §4.2 takeover step 2 ("reads
through `head()`") which must not block on a dead writer (`multi.rs:326,478` call
`published_prefix`), RTDB §4.3 "Select" (head and floor in one view).

**Replaces.** J4, `head`, `confirm_writer_head`, `observed_head`, `published_prefix`
(TJ §7 "Head", "Published recovery index", §10.3), `StreamHead.head_linearizable`.

**Lean.** `StreamHead.head_linearizable` covers the linearizable mode. The acknowledged
mode and the epoch confirmation have no Lean statement today; both are one-line
corollaries of the read-index proof once stated. The two-mode split is forced: the
TJ §6.2 history `fresh_head_requires_publication_after_quorum_acceptance_and_writer_loss`
shows the linearizable mode blocks after writer loss, and takeover needs progress there.

### G6. Retention and bounded resources (safety)

**Statement.** The floor never decreases. Only the current sealed epoch may trim, and
only through a position at or below the committed head. Trim discards records only; links
and leaves are never discarded. A read below the floor returns `Trimmed { floor }`, never
a gap or a different record. Exhausting a limit (`Full`, `TooLarge`) is a definite refusal
with no record committed, and `trim` needs no space.

**Assumptions.** G1's.

**Forcing need.** RTDB T0-T1 and C1 (§4.3-4.4: only the sealed writer trims, through a
checkpoint), RTDB §4.3 replay budget (charged against `stream_quota_bytes`, "Logkeeper's
default quota of 8 GiB"), RTDB I4 ("signed leaves outlive trims"), RTDB §4.3 Failures
("`Trimmed { floor }`, and the reader re-bases").

**Replaces.** Verus `stream_keeper` `trim_cannot_cross_the_head`, `read_cannot_cross_the_floor`,
`record_charge`; TJ §3.1 "Trim discards records only"; `StreamJournal.trim_below_head`.
Does **not** include the bookmark (see OD3).

### G7. Identity and finality (safety)

**Statement.** `StreamId = H(genesis)`; `create(genesis)` is idempotent; one ID names at
most one history. A stream ends with exactly one terminal link, after which no record
is ever committed; the terminal link fixes the final head (and, for a closed stream, the
retained floor). An ended ID is never re-created.

**Assumptions.** G1's, plus SHA-256 collision resistance.

**Forcing need.** A5, A9, RTDB I1, RTDB §3 record-then-create, RTDB §4.4 "Abandon"
(`delete`), RTDB §4.2 "Lossless source cut" ("the source quorum certifies the final
readable cut and rejects every later append", called as `close_at` from
`server/src/multi/activation/recovery.rs:1275`).

**Replaces.** D1, D13, TJ §4.12 rows 1-2, `StreamReconfiguration.one_genesis_per_stream`,
`deleted_id_is_never_recreated`, `StreamJournal.tombstone_is_terminal`, Verus
`create_cannot_reuse_a_stream_id`, `delete_is_terminal`, the `Close` link (TJ §4.3 kind 6)
and `Kernel.close_permanently_refuses_delayed_admission`. OD4 merges `Delete` and
`Close` into one terminal link.

### G8. Authenticated history: no fork, third-party verifiable (safety; attestation layer)

**Statement.** Fix anchor `A`. (a) Any two cuts of stream `S` that verify under `A` are
prefix-consistent and agree on every shared link. (b) A verified inclusion of leaf
`(S, at, epoch, digest)` implies the record at `at` in `C` has that epoch and digest.
(c) Verification needs only `A`, `S` and the proof, and survives trims, reconfiguration,
key rotation and retirement. (d) Every committed head and link is certifiable from any
two members that committed it (no dependency on the writer surviving).

**Assumptions.** G1, T-keys, T-writers. Not F-loss: (a)-(b) hold even after the stream is
lost.

**Forcing need.** RTDB S1 ("Every proof RTDB accepts is verified against a configured
anchor"), §4.11 settlement (`verify_settlement(&control_anchor, &application_anchor)`),
lineage `AuthenticatedCut`, R1/R3 of salvage, I4, A6. Third parties (Bijection, the
activation broker, attesters with reader credentials only, RTDB §4.4) verify without
keeper access. This is the forcing need for signatures: G1-G7 alone give no evidence a
non-member can check.

**Replaces.** C3, C5 (verification half), I4, A6, D3, D4, D8, TJ §4.8 theorem,
`StreamReconfiguration.certificate_has_genuine_signer`, `certified_statement_is_committed`,
`cut_bounds_later_links`, `head_under_link_is_bounded`, Verus `stream_chain`.

**Kernel or layer? Layer.** The kernel's safety (G1-G7) uses no signature: keepers are
crash-fault and the transport is authenticated (F-crash, T-writers). Signatures matter
only to a verifier outside the protocol. The proof structure in TJ §4.8 already shows it:
Lemma 1 is the kernel (G1), and Lemmas 2-5 use only "a genuine share is over committed
state" plus T-keys. So the attestation layer is a pure function
`attest : CommittedState × Keys → Statements` with one interface lemma
"`genuine share ⇒ statement holds of C`". Keep D3 (always on; no mode), but separate the
crates and the proofs (OD6). The `Reconfigure` link itself stays in the kernel because
durability (G4) and liveness (G12) need membership change; only its admission share and
certificates are attestation.

### G9. Salvage after majority loss (safety, plus a stated non-safety bound)

**Statement.** If a majority of the governing ensemble is lost: (a) no keeper accepts a
write from a minority, and the committed history never rewinds or forks; (b) every
surviving member serves a verified cut `S`, its records and leaves through `S`, and the
authority, without a quorum; (c) every record at or below `S` is in `C` (so two
survivors never disagree at or below either cut). (d, performance, not safety) `S`
covers the last certified head piggybacked to that survivor, which on a survivor in
contact with the writer is at most one `certify_interval` plus one commit behind.

**Assumptions.** (a)-(c): G1, G8. (d): P-sync and D6.

**Forcing need.** A8; RTDB §4.8 (salvage R1-R5, "Never writes on a minority",
`survivors`, `salvage_read`, `salvage_archive`), RTDB G1 "beyond [single zone], declared".

**Replaces.** A8, D6, D12 (forget), TJ §9, RTDB R5's impossibility argument, I3
("positions are never rewound").

**Proof-first note.** (d) is not a theorem and must not be listed as one. RTDB §4.8
already concedes "A survivor that lost contact with the writer may hold a substantially
older certificate". State (d) as a measured bound (TLC/simulation), not as a law.

### G10. Time-bounded evidence (safety under T-clock; attestation layer)

**Statement.** A keeper can sign a **time-bounded statement**
`(statement, lower, upper)` meaning "my true time was in `[lower, upper]` while the
statement held of my state". Two forms are needed: (a) a **clock sample** over a fresh
challenge (statement = challenge); (b) **durability before a cutoff**: a certificate
from a majority proving a record was durable on a write quorum no later than
`max(upper)`. A verifier accepts (b) only from `≥ f + 1` distinct members of the
governing ensemble and uses the maximum upper bound, so one stolen key cannot move the
bound earlier.

**Assumptions.** T-clock(ε), T-keys, G8.

**Forcing need.** (a) RTDB §4.2 "Clock agreement" (`WriterClockAgreesWithKeepers`;
`multi/keeper_clock.rs` calls `sample_clock`): a candidate needs a majority to attest its
clock before sealing so a fast clock cannot end a live lease early. (b) A4 / RTDB §4.9
Timed Store, G5 "funded call at most once", settlement (`TimedOriginal::verify` requires
`quorum_sync_upper_micros < cutoff`).

**Replaces.** A4, D11, TJ §6.3-6.4, the `Timed` entry kind, `StageOriginal`,
`SampleClock`, `Timing` in `Leaf`, `timed_original_capacity`. How much of the timed
original protocol stays in Logkeeper is OWNER DECISION OD2.

### G11. Operation progress (liveness)

**Statement.** Under P-sync: (a) if the writer holds the newest epoch and a majority of
each governing ensemble is responsive, every `append` completes (per-writer wait-free);
(b) `seal` completes when a majority of every ensemble it must promise is responsive and
no higher seal intervenes (obstruction-free, not wait-free: dueling proposers can
livelock, and preventing that is the consumer's lease, G12); (c) `read` completes from
any single member holding the range, falling back without waiting (A2); (d) the
acknowledged `head` (G5) completes whenever a majority answers, even after writer loss;
(e) every proposer machine reaches `Complete` in a bounded number of events given
replies or expirations.

**Forcing need.** RTDB G7 (fail closed, but not wedge), A2, RTDB §4.2 Failures (append
during a barrier "waits about one round trip").

**Replaces.** A2, D9 (barrier stalls one RTT), TJ §5.4 "the only visible cost is the
barrier's one round trip".

**Proof-first note.** Nothing in liveness is proved today (FI lists no liveness
property). Proposed split: Lean proves **enabledness** (from every reachable state with a
responsive majority, the commit step is enabled); Verus proves **termination** of each
`advance` loop with a `decreases` measure; TLC checks fairness-based liveness on the
small model. No timing constant enters a Lean theorem.

### G12. Durability restoration and takeover (liveness)

**Statement.** Under P-sync: (a) a live writer replaces a lost, wiped, retired or
key-rotated member within `lane_timeout` plus copy time if a spare exists, without a
fence or new epoch; (b) a stream with no live writer is restored by the repairer after
`idle_after`, with at most one fence of a quiet live writer per move; (c) Logkeeper has no
writer-replacement timeout: a writer is replaced only by a consumer-initiated `seal`,
and the journal provides what the consumer's lease needs (G3 seal, G5 acknowledged head,
G10a clock samples). Safety of (a)-(b) is G1-G4: the idle test only decides when to act
(TJ §5.6).

**Forcing need.** RTDB §4.10 ("A live writer replaces a lost keeper after 5 s ... The
repairer handles streams idle for 60 s"), A7 ("at most one fence per move"), RTDB §4.2
("Logkeeper has no writer-replacement timeout. Only RTDB's lease policy below replaces a
writer"), D5, D10.

**Replaces.** A7 (liveness half), D5, D10, TJ §5.2, §5.6.

**On takeover liveness.** Three actors can seal: the writer, the repairer, and an RTDB
candidate. The journal guarantees only obstruction-freedom (G11b). The RTDB lease and
the repairer's `idle_after` are what make takeover converge; both are consumer or policy
inputs, not kernel guarantees. The repairer fencing a quiet live writer (D10) is the one
place the journal itself causes a takeover, and the bound "at most one fence per move"
must be stated and checked (it is not in FI today).

---

## 3. Mechanisms and guarantees with no forcing consumer need

Each row: what it is, why no guarantee above needs it in its current place, and the
proposed disposition. "Move out" names the destination.

| Item | Evidence | Disposition |
| --- | --- | --- |
| `MarkReplay`, `bookmark` in `Trim`/`Sync`, `ReplayBookmark`, the bookmark field of `observed_head`/`published_prefix`, `trim_with_bookmark` | TJ §7, §10.3; RTDB `db/src/journal.rs:491`, `multi.rs:1509` | **Move out to RTDB** (OD3). It is a consumer index of its own `Checkpoint` record. G6 keeps the floor only. |
| `open_keyed`, `namespace_genesis`, opening split/freeze, `history/src/opening*`, `StreamKey` in the contract | `src/stream/writer/opening.rs:20-80`, `contract/src/key.rs`; RTDB `server/src/multi/activation.rs:617`, `root_stream.rs:308` | **Move out** (OD5). A key→stream registry built from ordinary streams and inclusion proofs. It contradicts D1 ("no registry") inside the journal and duplicates RTDB §3's root-stream bindings. Destination: RTDB's root stream, or a separate crate over the kernel contract, never the keeper. |
| `StageOriginal`, the timed stage packs (`DATA/timed-original/`), the `Timed` entry kind, `Timing` in `Leaf`, the receiver-certificate mount, `timed_original_capacity`, the reconfiguration barrier's wait for timed reservations | TJ §6.3, §8 "Timed stages", §5.3; `src/stream/keeper/timed.rs`, `transport/timed_original/clock.rs` | **Move out to a timed layer over G10** (OD2, recommended option B). |
| Separate attestation key per member (`Member.attestation`) | TJ §4.3, §4.10 key hygiene | OWNER DECISION OD9. |
| `SealPolicy` / `with_seal_policy` | TJ §10.1 "defaults to allow, and no policy ships" | **Delete.** No caller, no guarantee. |
| Separate `Close` and `Delete` link kinds | TJ §4.3 kinds 3 and 6 | **Merge** into one terminal link (OD4). |
| `Enroll` / `Retire` as link kinds | TJ §4.1, §4.3 kinds 4-5 | **Restate** as ordinary certified records of the journal stream, interpreted by the attestation layer. The kernel then has three link kinds (`Seal`, `Reconfigure`, terminal). No guarantee changes; the kernel's link rule shrinks. |
| `release_finished_writer` | `src/stream/writer/mod.rs:237-240` ("neither releases the keeper's promise nor starts a new epoch") | **Client-local**, not part of the contract or any guarantee. Keep in the writer shell. |
| `verified_writer_epoch`, `verified_ensemble`, `verified_failure_domains` | RTDB `multi.rs:602`, `recovery_lag.rs:52`, `journal.rs:229` | **Keep as derived accessors** of the verified authority (G8, G4 exposure). Not separate guarantees. |
| `History::consistency` | TJ §10.2; no non-test caller in RTDB `rust/crates` (grep for `consistency(` returns 0) | **Delete from the public API** unless Bijection needs it; `Cut::same_prefix` and archives cover RTDB. Keep the RFC 6962 consistency path internally for `Cut` (TJ §4.7). |
| Verifier `Checkpoint` (TJ §4.9) | D4 | **Layer**: a verifier cache. Not a guarantee. |
| `Envelope`, connection coalescing, pooled connections | TJ §7 Transport | **Transport shell**, no guarantee. Proof obligation only: an envelope refines the sequence of its independent requests (one WAL round). |
| `Damaged`, `Restore`, scrub, quarantine (TJ §15.2) | | **Keep as storage mechanisms of G4** under F-storage, outside the kernel protocol. `quarantine_keeps_intact_streams` (`StreamWAL.lean:254`) stays as a storage-refinement lemma. |
| `List`, `Discard`, `keeper forget`, `Enrollment` | TJ §5.6-5.7, §9 | **Maintenance plane** for G12/G9. Keep the safety law (`discard_needs_a_tip_without_this_keeper_covering_its_chain`), no new guarantee. |
| `idle_ms`, metrics, `certify_interval`, `lane_timeout`, `idle_after` | TJ §5.6, §12.3, D5-D6 | **Policy parameters** of G9(d), G12. Never appear in a safety theorem. |
| Study 118 holds vs grace | `verification/118-holds-vs-grace` | **Move out to RTDB.** Holds are RTDB records (RTDB §4.4); the journal has no grace. |
| `Kernel.lean` (`Placement`, `generation`, `ReplayStatus`, `checkpointEnd`, `firstRetained`) and its dependent `JournalRefinement` steps | `lean/Logkeeper/Kernel.lean:9-80`; `JournalRefinement.lean:133-194` uses `Kernel.Step` | **Discard.** It models consumer concepts (replays, checkpoints, placement generations) from the pre-writer-driven design. Keep `JournalRefinement.Majority` and `majorities_overlap`, generalized to `n`. |
| `StreamReplacement.lean`, TLA `replacement` scenario, `Replace` trace rows | FI "Not covered" says obsolete; `StreamTrace.lean` imports it | **Delete**, and drop the import from `StreamTrace`. |
| RTDB-side duplicates: `Hold`, `Checkpoint`, lease, `WriterRelease` | RTDB §4.1, §4.4 | Already consumer-owned (TJ §11.1). No change. |

---

## 4. Owner decisions

**OD1. Ensemble size.** Losing a majority loses the stream (TJ §1 item 8), and salvage
loses up to the uncertified tail (G9d).
- (a) Keep `n = 3` hard-coded.
- (b) Make the kernel, Lean, Verus and wire generic in `n = 2f + 1`, with `n` fixed per
  stream in its genesis; deploy `n = 3`.
- (c) As (b), and deploy `n = 5` for hosted journals.
With three zones, `n = 3` tolerates one zone or one keeper. `n = 5` laid out 2-2-1
tolerates one zone, or any two keepers, but **not** a zone plus one more keeper, so it
does not strengthen RTDB G1's zone statement. It does close the common window "one
keeper lost, a second disk fails before repair". Ack latency stays a cross-zone
majority. **Recommendation: (b) now**: the generic proof is the ideal kernel, and `Fin 3`
in `StreamJournal.lean`, `StreamProposer.lean` and `Slot` is an artefact. The default
deployment, (a)-level 3 or (c) 5, is the owner's call on risk. Recommend 5 for hosted
streams that carry funded calls.

**OD2. Timed originals.**
- (A) Keep today's shape: `Timed { evidence, payload }` entry, staging members,
  protected stages, timing in the leaf (TJ §6.3).
- (B) Kernel provides only G10: a time bound in each keeper's round-signed head
  statement, plus fresh-challenge clock samples. The timed layer (in Logkeeper's client
  crate or RTDB) appends the effect at `c + 1` as an ordinary record, then an evidence
  record at `c + 2` holding the majority's time-bounded certificate for `c + 1`. RTDB
  replay treats the effect as valid iff `c + 2` is that evidence with `max(upper) <
  cutoff`; otherwise the next writer writes `Refuse` at `c + 2`. The receiver acts only on
  a verified inclusion of `c + 2`. At-most-once (RTDB G5) holds because `c + 2` has one
  committed record (G1) and the seal adopts any accepted evidence (G3).
- (C) As (B), but the evidence rides inside the same entry (two-phase in the kernel).
(B) deletes `StageOriginal`, stage packs, the `Timed` entry, `Timing` in `Leaf`, and the
barrier's wait for reservations, and makes G10 one primitive for both clock samples and
durability. Its costs: RTDB's "timed originals at `companion + 1`" arithmetic (A1) gains
an evidence position, and the bound is "committed by" rather than "staged durable by",
which is one round trip later, so cutoffs need that margin.
**Recommendation: (B).** It is the smallest kernel and moves a Bijection-specific protocol
out of the keeper. It changes A4 and D11, so it needs the owner and RTDB.

**OD3. Checkpoint bookmark.** (a) keep `bookmark`/`MarkReplay` in the keeper; (b) move
it to RTDB. With (b), a cold reader reads forward from the floor to the first
`Checkpoint` with `through == floor - 1`. RTDB T1 guarantees it exists at or below the
head, and replay reads those records anyway. **Recommendation: (b).** It removes
consumer state from `Trim`, `Sync`, seal recovery and replica sync (TJ §10.3), which
today all have to carry it.

**OD4. One terminal link.** Merge `Delete` and `Close` into one terminal link fixing the
final head and floor; "delete" is that link plus reclamation of records. Leaves and
chain stay forever (D12). **Recommendation: merge.** G7 then has one terminal rule. This
changes the meaning of `Deleted` reads (records are reclaimable, not unreadable at once);
RTDB maps `Deleted` to `rtdb/unknown-database` and does not read deleted records
(RTDB §4.5 Failures).

**OD5. Keyed opening.** Move `open_keyed`/namespaces out of the keeper and `journal-history`
into RTDB's root stream (RTDB §3), or into a separate crate over the kernel contract.
**Recommendation: RTDB root stream.** RTDB §3 already specifies record-then-create
through it, and one registry is enough.

**OD6. Attestation as a layer.** Keep D3 (always on). Split crates and proofs: kernel
(G1-G7) imports no crypto, and the attestation layer (G8-G10) imports the kernel's
`Committed` predicate only. **Recommendation: yes.** No product guarantee changes. The
kernel's Lean and Verus get smaller, and the TJ §4.8 proof becomes one interface lemma
plus the existing Lemmas 2-5.

**OD7. One `head` with two strengths.** Replace `head`, `confirm_writer_head`,
`observed_head` and `published_prefix` with `head(stream, Linearizable | Acknowledged)
-> View { head, epoch, floor }`. **Recommendation: yes.** This changes the contract's
`head` signature (TJ §10.1), which the hard cutover allows.

**OD8. Failure-domain distinctness as a verified chain rule.** Make "a `Reconfigure`
never reduces the number of distinct domains" a `verify_link` rule (TJ §4.6) and a keeper
acceptance rule (TJ §4.5), not only a writer check. **Recommendation: yes.** It turns
G4's exposure clause into a theorem for every verified chain. This strengthens a product
guarantee: a writer could no longer reconfigure into a shared zone, even when that is
the only spare. Today it may when the current ensemble is already non-distinct.

**OD9. Attestation key.** (a) Keep a separate attestation key per member for time
statements; (b) sign time bounds with the history key inside the round. Under T-keys the
two have the same theft bound. **Recommendation: (b)** if OD2(B) is chosen: one key, one
signature per round, and the clock source as a configured input. Keep (a) only if the
clock service must hold its own key (TJ §6.4 "private clock service"), which is a custody
requirement for the owner and Bijection to confirm.

**OD10.** Delete `SealPolicy` (no caller). Not a guarantee change; listed for
completeness.

---

## 5. Proof-first consequences for steps 1-4

### 5.1 Kernel shape for refinement

- **Keeper.** One total, pure `step : KeeperState → Request → KeeperState × Reply` per
  stream, with `KeeperState = { promise, synced, entries, head, chain_head, floor,
  terminal }`. The WAL is a storage refinement of the sequence of `step`s
  (`StreamWAL.replay_reads_only_its_stream` already states the per-stream fold). Today
  Verus verifies scalar decision predicates (`may_append`, `may_trim`, `link_follows` over
  `u64`/`bool` in `verification/verus/stream_keeper/laws.rs`,
  `stream_chain/laws.rs`), and `link/specs.json` links those predicates. The kernel should
  verify and link the whole `step`: one Verus `ensures` saying the Rust result equals the
  generated Lean `step`, so every guarantee proved over Lean `step` transfers.
- **Proposer.** Keep the sans-IO `Operation::advance(event, elapsed) -> Effects`
  (`src/stream/proposer/mod.rs`). Restate it as a pure
  `advance : PState → Event → PState × Effects` (no `&mut self`), so it can be linked the
  same way. FI "Not covered" lists `Writer::reconfigure` and the repairer's control flow
  as unproved; under this shape they are compositions of linked `advance` machines.
- **Generic `n`.** Replace `Fin 3`/`Slot` with `Fin n` and the existing generic
  `JournalRefinement.Majority` (OD1).
- **Layers.** `Kernel` (G1-G7) ← `Attest` (G8-G10, imports `Kernel.Committed` only) ←
  clients (writer, repairer, salvage, timed layer). Each layer is a separate Lean
  namespace and Verus area.

### 5.2 Existing formal work: keep, restate, discard

| Artefact | Verdict |
| --- | --- |
| `PrefixAgreement`, `DurableAcceptor` | Keep as is (abstract core of G1, G3). |
| `JournalRefinement` | Restate: keep `Majority`, drop `Kernel.Step` dependence. |
| `Kernel.lean` | Discard (consumer model, section 3). |
| `StreamJournal`, `StreamHead`, `StreamRead`, `StreamWriter`, `StreamRecovery` | Restate over generic `n` and the single `step`; the theorems are the G1-G5 statements. |
| `StreamReconfiguration` | Keep; split the certificate lemmas into `Attest`. |
| `StreamIO`, `StreamIOWitness`, `StreamRpc`, `StreamAsync`, `StreamProposer` | Restate as the proposer `advance` refinement; drop `Fin 3`. |
| `StreamWAL`, Verus `stream_wal`, `stream_wal_replay`, `stream_append_wire` | Keep (storage and byte refinement under F-storage). |
| `StreamTrace`, `run_stream_traces.py` | Keep; drop the `StreamReplacement` import. |
| `StreamReplacement`, TLA `replacement` | Discard. |
| TLA `119-stream-journal` | Keep the scenarios that witness G1-G4 and G12; add liveness checks for G11. |
| Study 117 | Keep (shared WAL refinement). Study 118: move to RTDB. |
| `verification/link` | Keep the generator; move its targets from scalar predicates to whole `step`/`advance`. Add links for the batch prefix (G2) and `Fenced` (G3c), which are Verus-only today. |

### 5.3 What each guarantee is in Lean (target statements)

| G | Lean form |
| --- | --- |
| G1 | `∀ exec, Rules exec.ledger` and `committed_entries_agree_across_reconfiguration` (exists). |
| G2 | `appendOutcome` relation: result ⇒ committed prefix of the batch; `read ⊆ C`. |
| G3 | `seal_fences_and_covers_acknowledged_appends` (exists) + `fenced_reply_not_committed` (new). |
| G4 | `acknowledged ⇒ durable on majority ∧ distinctDomains ≥ f+1`, invariant under `Reconfigure` (generalize `two_copies_after_change`). |
| G5 | `head_linearizable` (exists) + `acknowledged_head_covers` + `confirmed_epoch_current` (new). |
| G6 | `floor` monotone; `trim` precondition; `read < floor ⇒ Trimmed`. |
| G7 | `one_genesis_per_stream` (exists, under `CollisionResistant`) + `terminal_absorbs`. |
| G8 | `genuine_share_committed` interface lemma ⇒ `cuts_consistent` (TJ §4.8 as one theorem). |
| G9 | `minority_cannot_commit` + `survivor_cut_committed` (from G8). |
| G10 | `time_certificate_sound` under an explicit `ClockBound ε` hypothesis. |
| G11 | `commit_enabled_with_majority` (Lean) + Verus `decreases` on every `advance`. |
| G12 | TLC liveness with fairness; Lean only `repair_preserves_G1_G4`. |
