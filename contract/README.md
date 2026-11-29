# Journal contract

Consumers can depend on `journal-contract` without depending on Logkeeper. The
contract is seven verbs: `create`, `seal`, `append`, `read`, `head`, `trim` and
`delete` (Logkeeper's `verification/writer-driven-endgame.md`, section 10.1).

Use `MemoryJournal` for in-process fixtures and `FileJournal` when a local
journal must survive reopening. Create one journal and call
`handle(Identity::from(uri))` for each caller. Handles outlive the journal value
that created them.

    let journal = journal_contract::reference::MemoryJournal::default();
    let writer = journal.handle(journal_contract::Identity::from_static("urn:logkeeper:client:writer"));
    let reader = journal.handle(journal_contract::Identity::from_static("urn:logkeeper:client:reader"));

To persist the fixture, create it with
`FileJournal::open(path, Limits::default())?`. Reopen with the same limits
after dropping every handle. File mutations perform synchronous file writes
and `fsync` on the calling thread. Trim releases the stream's payload quota.
The underlying append-only file retains past mutations. Use the file journal
on a local filesystem for development.

## Streams are named by their genesis

A stream's ID is the digest of its genesis: `StreamId = u128(SHA-256(genesis)[0..16])`.
The consumer builds the genesis with a fresh nonce, records it durably, then
calls `create(genesis)`. `create` is idempotent and returns `genesis.stream_id()`,
so a crash at any point leaves either nothing or a recorded genesis to create
again. A genesis whose stream was deleted returns `Deleted`.

The genesis structure belongs to `journal-history`; the reference journals
accept any bytes.

## Batch append

`append(stream, epoch, at, records)` commits the records at `at ..= at + n - 1`
and returns the last LSN. A definite error commits nothing. `Unavailable` may
have committed any prefix of the batch. The identical batch at the same `at`
completes it: the retained overlap must match exactly and the rest is appended.
A different record at an overlapping position, or an empty batch, returns
`Conflict`. A batch holds at most `MAX_APPEND_RECORDS` records and
`Limits::max_append_bytes` bytes; exceeding either, or the per-record limit,
returns `TooLarge { max }` with the limit exceeded.

## Run conformance

Enable the `conformance` feature in the consumer or implementation's test
dependency on `journal-contract`. Call `conformance::run` inside your async
test runner with a factory of handles and a factory of geneses. The suite
requires a healthy backend, the small fixture limits in `conformance::LIMITS`,
and a distinct genesis for each nonce, fresh for each run.

RTDB can exercise the journal contract with either reference and use a handle
from the same fixture for its own integration tests.

```rust
use bytes::Bytes;
use journal_contract::{Genesis, conformance, reference::MemoryJournal};
use std::sync::Arc;

async fn check_reference() {
    let journal = MemoryJournal::new(conformance::LIMITS);
    conformance::run(
        |identity| Arc::new(journal.handle(identity)),
        |nonce| Genesis::new(Bytes::copy_from_slice(&nonce.to_be_bytes())),
    )
    .await;
}
```

A Logkeeper writer test can start one fresh keeper ensemble configured with
`conformance::LIMITS` and connect three writer clients with distinct
authenticated identities authorized in both `clients` and `writers`. The
factory receives `urn:logkeeper:client:1` through `urn:logkeeper:client:3` in
order. Map each to its authenticated client and share the ensemble across the
three clients. Its geneses must name that ensemble.

After a takeover, the consumer must apply the stream through the head
returned by `seal` before serving requests.

Failures panic with the check name. A seeded history failure includes the seed
and the recorded calls, intervals, and results. The suite uses 24 seeds, whose
appends include two-record batches, plus directed scenarios for creation,
batches, errors, retries, fencing, trim races, and long polls. The history
checker places each record of a batch at its own point within the call, in
order, so an unavailable batch may commit any prefix of its records.
