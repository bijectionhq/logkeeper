# Questions raised during IDEAL §0 hard cutover

## 1. Constant-size `SegmentHeader` inside `CheckpointEvidence` to avoid unbounded genesis nesting

- **Location:** `IDEAL.md:45-62`, `contract/src/next/log/mod.rs` (`Checkpoint`, `CheckpointEvidence`, `SegmentGenesis`)
- **Question:** §0.2 defines `CheckpointEvidence` as `Committed { genesis, batch_seal } | Sealed { genesis, fence_certificate }` and embeds `Checkpoint` in genesis predecessors (`Predecessor::Checkpoint`), handover checkpoints (`Predecessor::Segment.checkpoint`), and `RootBasis`. If `CheckpointEvidence` stores the full `SegmentGenesis` (including its `Predecessor`), then every park/wake cycle or daily `D_seg` handover nests the previous `SegmentGenesis` and its `FenceCertificate` (including DER certificate chains) inside the new one, causing `SegmentGenesis` and `HeadRecord` sizes to grow linearly without bound over the database's lifetime.
- **Options:**
  1. Store a fixed-size `SegmentHeader` (every field of `SegmentGenesis` except `predecessor`, replaced by `predecessor_digest: Digest32 = SHA-256(predecessor.bytes())`) inside `CheckpointEvidence`, and define `SegmentGenesis::id()` as `SHA-256(SEGMENT_TAG || header.bytes())`. Then `header.id() == genesis.id()`, `header.db`, `header.segment_key`, `header.base`, `header.members`, `header.masking_base`, and `header.well_formed()` are all cryptographically bound to the segment id and verified identically by `Checkpoint::verify`, while `Checkpoint` stays O(1) size forever.
  2. Embed the full `Box<SegmentGenesis>` inside `CheckpointEvidence`, accepting unbounded linear growth across parks/wakes and daily segment rolls.
- **Recommendation & action taken:** Option 1 (`SegmentHeader` with `predecessor_digest`). It preserves every cryptographic check in §0.2 (`genesis.segment_key`, quorum `fence_certificate`, `genesis.db == db`, `root` fetch matching digest/`through`/`chain`) while preventing unbounded growth of `SegmentGenesis` and `HeadRecord`.
