# Journal contract

Consumers can depend on `journal-contract` without depending on Logkeeper. It
is the interface defined in `docs/endgame/CONTRACT.md`: `Reader::{head, read}`
and `Journal::{create, seal, append, trim, end, extend}`. The API lives in
`journal_contract::next` and is re-exported at the crate root. The legacy
seven-verb `Journal` (with `delete`, opaque genesis bytes and `Identity`) is
gone; there is no compatibility layer.

## A stream is a virtual log

- `StreamId` names the virtual log. Positions are virtual and run on across
  segments; Logkeeper moves segments by itself (keeper loss, drain, overload,
  custody). The caller calls `extend` only to change placement (a cross-cell
  or pool move).
- The caller builds the genesis with `Genesis::new(journal, GenesisSpec{..})`.
  Its canonical bytes name the log: `StreamId = SHA-256(bytes)[..16]`, known
  before any I/O. Logkeeper chooses the ensemble and roster position.
- `create` is idempotent until the stream ends. `end` is how an incarnation
  dies: afterwards `seal`, `append` and `extend` refuse `Ended`.

## Identity and authorization

A handle belongs to one node. The node's certificate names `{node, cell,
pool, role}`. A Writer `seal` is admitted only for a certificate inside the
genesis `writer_scope`; the keepers record its key digest (`KeyDigest`) in
the tenure and accept `append`, `trim`, `end` and `extend` only from that
key. Reads are admitted for `writer_scope ∪ reader_scope`. `Unauthorized` is
definite.

`View.writer` reports the key that sealed the current tenure and
`View.archived` the highest position confirmed on object storage. Under
`Durability::Archived` an append returns only once `archived` covers it.

## Reference journals

`MemoryJournal` and `FileJournal` (`journal_contract::next`) model one
segment per log. Create one journal and call `handle(key)` for each caller
key; `handle_without_write(key)` models a caller outside `writer_scope`.

## Run conformance

Enable the `conformance` feature and call `conformance::next::run` with
three writer handles, a restart handle and an unauthorized handle, and a
genesis factory (`conformance::next::fixture_genesis`).
