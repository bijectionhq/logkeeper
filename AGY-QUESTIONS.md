# Questions raised during IDEAL §0 hard cutover

> **Historical record (2026-12-04).** These notes cite the hard-cutover tree.
> See the [current contract](docs/endgame/CONTRACT.md) and
> [API-v1 migration](docs/endgame/API-v1.md) for the public interface.

## 1. Constant-size `SegmentHeader` inside `CheckpointEvidence` to avoid unbounded genesis nesting

- **Location:** `IDEAL.md:45-62`, `contract/src/next/log/mod.rs` (`Checkpoint`, `CheckpointEvidence`, `SegmentGenesis`)
- **Question:** §0.2 defines `CheckpointEvidence` as `Committed { genesis, batch_seal } | Sealed { genesis, fence_certificate }` and embeds `Checkpoint` in genesis predecessors (`Predecessor::Checkpoint`), handover checkpoints (`Predecessor::Segment.checkpoint`), and `RootBasis`. If `CheckpointEvidence` stores the full `SegmentGenesis` (including its `Predecessor`), then every park/wake cycle or daily `D_seg` handover nests the previous `SegmentGenesis` and its `FenceCertificate` (including DER certificate chains) inside the new one, causing `SegmentGenesis` and `HeadRecord` sizes to grow linearly without bound over the database's lifetime.
- **Options:**
  1. Store a fixed-size `SegmentHeader` (every field of `SegmentGenesis` except `predecessor`, replaced by `predecessor_digest: Digest32 = SHA-256(predecessor.bytes())`) inside `CheckpointEvidence`, and define `SegmentGenesis::id()` as `SHA-256(SEGMENT_TAG || header.bytes())`. Then `header.id() == genesis.id()`, `header.db`, `header.segment_key`, `header.base`, `header.members`, `header.masking_base`, and `header.well_formed()` are all cryptographically bound to the segment id and verified identically by `Checkpoint::verify`, while `Checkpoint` stays O(1) size forever.
  2. Embed the full `Box<SegmentGenesis>` inside `CheckpointEvidence`, accepting unbounded linear growth across parks/wakes and daily segment rolls.
- **Recommendation & action taken:** Option 1 (`SegmentHeader` with `predecessor_digest`). It preserves every cryptographic check in §0.2 (`genesis.segment_key`, quorum `fence_certificate`, `genesis.db == db`, `root` fetch matching digest/`through`/`chain`) while preventing unbounded growth of `SegmentGenesis` and `HeadRecord`.

## ideal -> next::log shape changes

When moving the staged §0 types from `journal_contract::next::log::ideal` (`5645e66c`) into `logkeeper_contract::next::log` and deleting `ideal`, the following shape changes apply (everything else — `SegmentHeader`, `SegmentGenesis`, `SegmentRef`, `Checkpoint`, `CheckpointEvidence`, `CheckpointError`, `DurablePoint`, `RootBasis`, `FetchedRoot`, `RootFetch`, `NoRoots`, `Head`, `Next`, `Fresh`, `Predecessor`, `SignKind`, `Signer`, `IdentitySigner`, `IdentityVerifier`, `BatchSeal`, `SignedFenced`, `FenceCertificate`, `Key32`, `SegmentKey`, `SegmentKeyError`, `SegmentKeys`, `MemorySegmentKeys`, `payload_aad`, `seal_record_payload`, `seal_record_payload_with_nonce`, `open_record_payload`, `ciphertext_leaf`, `kek_path`, `segment_key_path`, `drop_admitted`, `check_drop`, `has_quorum_loss`, `fork_chain`, `L_KEY`, `D_SEG`, `PAYLOAD_TAG` — keeps its exact shape and is exported directly from `logkeeper_contract::next::log`):

1. **Crate/package rename (§0.3 item 3):** `journal-contract` → `logkeeper-contract` (`logkeeper_contract`), `journal-history` → `logkeeper-history` (`logkeeper_history`). `JournalId` / `StreamId` deleted; use `DbId` / `DbRef`.
2. **Trait name:** `IdealLogApi` is `LogApi` (the one live log trait in `logkeeper_contract::next::log`), which also carries `genesis`, `trim`, and default `feed` as before.
3. **AEAD & `2^30` record roll (Final Decision 1):**
   - `seal_record_payload` / `seal_record_payload_with_nonce` / `open_record_payload` use **AES-256-GCM** (`ring::aead::AES_256_GCM`) instead of ChaCha20-Poly1305; record format remains `nonce (12B) || ct || tag (16B)` with the same `payload_aad`.
   - Added `pub const MAX_SEGMENT_RECORDS: u64 = 1 << 30;` and `LogConfig.max_segment_records` (default `MAX_SEGMENT_RECORDS`).
   - `roll_due(age: Duration, records: u64, d_seg: Duration, max_records: u64) -> bool` replaces 2-argument `roll_due(age, d_seg)` so both `D_SEG` and `MAX_SEGMENT_RECORDS` are checked in one rule.
4. **Plain ciphertext leaf (Final Decision 2):** `leaf_digest(record: &Record)` delegates to `ciphertext_leaf(&record.bytes)` (`SHA-256(&record.bytes)`), replacing the old tagged plaintext leaf.
5. **Ciphertext chain returned on `Appended` and `Page`:** Because `Log::append` seals each record under `K_S` with a fresh random nonce internally, callers cannot recompute ciphertext chain digests from plaintext alone. Both `Appended` and `Page` gained `pub chain: Digest32`:
   - `Appended { end: Lsn, chain: Digest32, witnessed: TimeWitness }`
   - `Page { records: Vec<(Lsn, Record)>, committed: Lsn, sealed: bool, chain: Digest32 }`
6. **Async drop guard helper:** `drop_admitted(coverage: &Checkpoint, end: Lsn) -> bool` and `check_drop(...) -> LogResult<()>` keep `ideal.rs`'s exact signatures; the async `LogApi` guard helper used by `Log::drop_segment` and `MemoryLog::drop_segment` is named `admit_drop`.
7. **`Head::End` with `RootBasis::Lost { durable: DurablePoint::Checkpoint(_), .. }`:** `Head::check_basis` requires `root.is_some()` (and `cp.names(root)`).
8. **SPEC-REVIEW-1 contract updates (Items 2 & 5):**
   - `CheckpointEvidence::Committed` verifies `batch_seal` under `SignKind::Batch` (never `SignKind::Checkpoint`); `BatchSeal::sign_checkpoint` / `verifies_checkpoint` deleted.
   - Removed the `floor` concept: `SegmentGenesis::floor()` / `SegmentHeader::floor()` → `predecessor_end()`, `LogError::Trimmed { floor }` → `LogError::Trimmed { base }` (lowest retained position), `Feed::History { floor }` → `Feed::History { through }`, and `LogApi::trim(&self, segment: &SegmentRef, coverage: &Checkpoint)` is gated on a verified `Checkpoint`.
9. **Deleted legacy items:** `contract/src/next/log/ideal.rs`, `contract/src/next/log/ideal/tests.rs`, `epoch.rs`, `EpochKeys`, `EpochCache`, `Vouch`, `DayManifest`, `TrimFloors`, `FloorSeal`, `TrimSeal`, `seal_floor`, `oldest_epoch_held`, `forget_admitted`, `DurableRoot`, `FlushBasis`, `ForkFrom`, `RootPrev`, `ChainTooLong`, `Role::Steward`.

## 2. Repair / Append masking-bit binding under plain `ciphertext_leaf`

**Resolved: option 1, 66c21eff.** `sealed = masking u8 ‖ nonce ‖ ct ‖ tag`, leaf `SHA-256(sealed)` unchanged, masking also in the AAD; keepers, readers and `InclusionProof` refuse `Record.masking != sealed[0]`.

- **Location:** `contract/src/next/log/mod.rs` (`leaf_digest`), `contract/src/segment_keys.rs` (`seal_record_payload`, `ciphertext_leaf`), `src/stream/log/keeper.rs:334-345` (`Live::extend`), `src/stream/log/law_tests.rs:205-243`, `history/src/proof/tests.rs`
- **Question:** Final Decisions (1) and (2) specify `sealed = nonce || ct || tag` (with `masking` in AES-256-GCM AAD `payload_aad`) and `leaf_digest(record) = ciphertext_leaf(&record.bytes) = SHA-256(sealed)`. Because `Record { bytes, masking }` carries `masking` outside `bytes` and keepers do not hold `K_S`, `BatchSeal` (which commits only to the fold of `leaf_digest`) does not authenticate `record.masking` at keepers. Our randomized keeper law test (`keeper_laws_hold_over_random_runs`) immediately flagged this: an in-scope caller issuing `SegRequest::Repair` (or a corrupted non-held `Append`) can supply genuine `record.bytes` and genuine `BatchSeal` with `!record.masking`, and a lagging keeper will accept it and compute the wrong `last_masking` (violating Law K4 on that keeper; readers still reject the corrupted record on decrypt via `payload_aad`, returning `Corrupt`). Similarly, `InclusionProof` (`history`) does not bind `proof.record.masking` without `K_S`.
- **Options:**
  1. **Fold `masking` into the sealed record bytes** (`masking u8 || nonce (12B) || ct || tag (16B)`) while keeping `ciphertext_leaf(sealed) = SHA-256(sealed)` unchanged. Then plain `SHA-256(sealed)` binds `masking` at keepers (preserving Law K4 against malicious repairers) AND in `InclusionProof` without changing `ciphertext_leaf` or adding a second hash. Keepers check `record.bytes.first() == Some(&u8::from(record.masking))` (or derive `masking` from `sealed[0]`).
  2. **Keep `sealed = nonce || ct || tag` and `leaf_digest(r) = SHA-256(&r.bytes)` as decided**, accepting that keeper-side `last_masking` trusts in-scope repairers (while readers verify `masking` via AES-256-GCM AAD on open).
  3. **Prefix `masking` in `leaf_digest`** (`SHA-256(masking u8 || sealed)`), which diverges from plain `SHA-256(sealed)`.
- **Recommendation & action taken:** Applied Final Decisions (1) and (2) verbatim (Option 2: `nonce || ct || tag` and `leaf_digest(r) = ciphertext_leaf(&r.bytes) = SHA-256(&r.bytes)`) so Logkeeper and RTDB stay 100% wire-compatible right now; retained `Conflict` checking on held-position `masking` retries in `law_tests.rs` and added AEAD AAD masking-flip refusal coverage in `history/src/proof/tests.rs`. If Law K4 must hold against malicious in-scope repairers, we recommend Option 1 (`masking u8 || nonce || ct || tag`).
