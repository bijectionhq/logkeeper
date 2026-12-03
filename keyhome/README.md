# keyhome

The key home: the one place key material exists. It keeps key objects in two
unversioned buckets under `keys/<domain>/`, wraps them under KMS (the `Kms`
trait: `AwsKms` with the `aws` feature, `FileKms`, `MemoryKms`), and serves
lineage keys, keyrings, custody keys and the keepers' daily epoch keys
(`KeyHomeEpochKeys`).

**Origin.** Moved from the RTDB repository (`rust/crates/keyhome`) at commit
`626e569479`, unchanged in behaviour and in its on-disk and S3 formats. The
changes of the move:

- the `logkeeper` feature depends on `journal-contract` (this workspace's
  `contract/`) instead of the `logkeeper` crate: `EpochKeys` and its types
  now live at `journal_contract::epoch`, and Logkeeper re-exports them at
  `logkeeper::stream::log::epoch`, so Logkeeper's keeper can depend on this
  crate without a cycle;
- `epoch_error` maps `Error::Destroyed` (to `EpochKeyError::Corrupt`): at
  `626e569479` the `logkeeper` feature did not compile without that arm;
- two tests that already failed at `626e569479` were `#[ignore]`d with the
  reason on arrival, then fixed in follow-ups (below);
- workspace-inherited manifest keys are spelled out; clippy's
  `type_complexity` is allowed.

**Changes since the move.**

- A lineage create refused by the `destroyed` marker deletes the lineage key
  from both buckets whichever check refuses it, so no refused create leaves
  a key behind (before, a refusal on the first check left a key that a
  stopped destruction had not deleted).
- The epoch-key test asserts the lease contract: a key cached before a
  forget may be served until its lease (`L_KEY`) lapses, and the forget is
  complete once every such lease has lapsed (it expected the other
  process's live lease to refuse at once).
- `AwsKms::with_replica` holds a multi-Region key and its replica: it wraps
  under the primary, and unwraps with the primary, falling back to the
  replica (one blob, the same encryption context) on availability errors
  only (unreachable, timeouts, `KMSInternalException`,
  `DependencyTimeoutException`, `KeyUnavailableException`, throttling),
  never on access, key-state or integrity refusals. `AwsKms::new` keeps
  one key and no fallback. KMS errors now carry the SDK's full error
  context in their message.
- **Format change.** Epoch keys live at
  `keys/<domain>/logkeeper/<cell>/<pool>/epoch/<day>` (was
  `keys/<domain>/logkeeper/<pool>/epoch/<day>`, with the scope's cell
  required to equal the domain), and the wrapping context
  (`"logkeeper/keyhome/epoch/v1/" ‖ path`) covers the cell. Cells sharing a
  domain and a pool name no longer share or co-forget a key. A cell is one
  path segment; any cell of the domain is accepted. Keys at the old paths
  are not read. RTDB's IAM grant `keys/<domain>/logkeeper/*/epoch/*` still
  matches.
- `keyhome::metrics::secondary_repair_stuck()` reads a process-wide counter
  of refused secondary repairs (`SECONDARY_REPAIR_STUCK_TOTAL`,
  `keyhome_secondary_repair_stuck_total`) for a host to register in its own
  registry; the `tracing` event stays, and `KeyHome::stuck_secondary_repairs`
  still counts one home's. Logkeeper's keeper exports it on `/metrics`.

**Features.** `object-store` (`ObjectStoreBucket`), `aws` (`AwsKms`, AWS SDK
for KMS), `logkeeper` (`EpochKeys` for `KeyHomeEpochKeys`). A default build
pulls no AWS SDK.

**Depending on it** from another repository:

```toml
keyhome = { git = "https://github.com/bijectionhq/logkeeper.git", rev = "<sha>", features = ["logkeeper"] }
```
