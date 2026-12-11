# logkeeper-contract

Consumers can depend on `logkeeper-contract` without pulling in the full
`logkeeper` runtime or AWS SDKs. It defines the authoritative consumer
contract specified in [docs/endgame/CONTRACT.md](../docs/endgame/CONTRACT.md).

## Public surface (`logkeeper_contract`)

- **Log API:** `Heads`, `HeadReads`, `SegmentReads`, `Writer`, `Maintenance`, `Clock` and `PoolFeed`. Reads
  return `ReadResult<T>` with `Refusal`. Writes return `WriteResult<T>` with
  `WriteError`, which distinguishes a definite refusal from an unknown outcome.
  Implementations accept `RootFetch` at construction. A hot seal returns the
  `Writer` capability.
- **Head register & segments:** `Head::{Hot, Cold, End}`, `EndCause`, `HeadRecord`, `Next`, `Ending`,
  `SegmentGenesis`, `SegmentHeader`, `SegmentRef`, `Predecessor`, `Appended`,
  `Page`, `Query`, `Answer`, `Fresh` and `Feed`. [The contract lists the active format versions.](../docs/endgame/CONTRACT.md#8-format--wire-versions-hard-cutover)
- **One `Checkpoint` & five `RootBasis` variants:** `Checkpoint`,
  `CheckpointEvidence::{Committed, Sealed}`, `CheckpointError`,
  `Checkpoint::verify(verifier, fetch)`, `Checkpoint::verify_evidence`,
  `DurablePoint::{Empty, Fork, Checkpoint}`,
  `RootBasis::{Empty, Checkpoint, Fork, Reroot, Lost}`, `LossEvidence`,
  `FetchedRoot`, `RootFetch`, `NoRoots`, `fork_chain`.
- **Per-segment data keys & sealing:** `SegmentKeys`,
  `Key32`, `SegmentKey`, `SegmentKeyError`, `L_KEY` (30 s), `D_SEG` (24 h),
  `MAX_SEGMENT_RECORDS` (`2^30`), `PAYLOAD_TAG`,
  `payload_aad`, `seal_record_payload`,
  `open_record_payload`, `ciphertext_leaf` and `admit_drop`.
- **Closed signing domain:** `SignKind::{Batch, Checkpoint, Fenced, Attestation, Witness, View}`,
  `Signer::sign(kind, bytes)`, `verify_signature`, `IdentitySigner`,
  `IdentityVerifier`, `IdentitySignature`, `BatchSeal`, `SignedFenced`,
  `FenceCertificate`.
- **Reference implementation & conformance** live in the dev-only `logkeeper-testkit`:
  `MemoryLog`, `MemoryLogWorld`, `MemorySegmentKeys`, `TestIdentities`, and
  `conformance::{run, Recorder, check}` (plus the standalone replay checker in
  [replay/](replay/)).

Every item is named at the crate root (`logkeeper_contract::Checkpoint`); the modules
(`sign`, `identity`, `segment`, `checkpoint`, `basis`, `genesis`, `head`, `error`,
`verify`, `api`, `keys`, `roles`) are private.

## Usage

```toml
logkeeper-contract = { git = "https://github.com/bijectionhq/logkeeper", rev = "<commit>" }
```

Enable the `serde` feature if you serialize contract types with `serde`.
