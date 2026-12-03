# Journal contract

Consumers can depend on `journal-contract` without depending on Logkeeper. It
is the interface defined in `docs/endgame/CONTRACT.md`: `Reader::{head, read}`
and `Journal::{create, claim, append, release, trim, end, extend, stamp}`. The
API lives in `journal_contract::next` and is re-exported at the crate root.
There is one claim kind and no guard: the legacy `seal` with its `Guard` is
gone, and there is no compatibility layer.

## A stream is a virtual log

- `StreamId` names the virtual log. Positions are virtual and run on across
  segments; Logkeeper moves segments by itself (keeper loss, drain, overload,
  custody). The caller calls `extend` only to change placement (a cross-cell
  or pool move).
- The caller builds the genesis with `Genesis::new(journal, GenesisSpec{..})`.
  Its canonical bytes name the log: `StreamId = SHA-256(bytes)[..16]`, known
  before any I/O. They carry the limits, both scopes, the quiet `q_W`, the
  stream `config` (`StreamConfig{share, read_fanout}`) and the durability.
  Logkeeper chooses the ensemble and roster position.
- `create` is idempotent until the stream ends. `end(size, dispose)` is how an
  incarnation dies: afterwards `claim`, `append` and `extend` refuse `Ended`.

## Claim and release

`claim(stream, epoch, kind)` is granted iff the epoch is above every promise,
the caller is in scope (Writer: a certificate inside the genesis
`writer_scope`; Custody: a steward of the genesis cell), and the current
tenure either released to this caller or to nobody, or has been quiet for the
genesis `q_W`. Otherwise it refuses `Active{quiet_ms = q_W}`, which never
fences the holder. `release(stream, epoch, to)` is irrevocable: the holder
stops writing and hands the log to `to` (or to anyone). A Custody tenure never
appends; an extend it commits keeps the journal and both scopes.

## Identity and authorization

A handle belongs to one node. The node's certificate names `{node, cell,
pool, role}`. The keepers record the claiming certificate's key digest
(`KeyDigest`) and node in the tenure and accept `append`, `release`, `trim`,
`end` and `extend` only from that key. Reads are admitted for `writer_scope ∪
reader_scope`. `Unauthorized` is definite.

`View.writer` and `View.holder_node` report the key and node that claimed the
current tenure, `View.released` and `View.released_to` its release,
`View.writer_scope` the tail segment's writer scope, `View.archived` the
highest position confirmed on object storage, and `View.fork` the log's fork
basis from its root genesis (`GenesisSpec.fork`, SPEC §5.7). Under `Durability::Archived` an
append returns only once `archived` covers it. `stamp(challenge)` returns
`f+1` anchor-set time attestations over the challenge.

## Reference journals

`MemoryJournal::new()` and `FileJournal::open(path)` (`journal_contract::next`)
model each stream as a virtual log of segments: `extend` starts a new
segment at the head with the placement's scopes, positions never reset, and
limits, scopes and durability come from the genesis. They have no colder
tier, so `View.archived` is the head, and no anchor signers, so `stamp` is
`Unavailable`. Create one journal and call `handle(Principal)` for each caller
certificate (`Principal::node(key, node, scope)` or
`Principal::steward(key, node, scope)`), or `reader(Principal)` for a
read-only view; admission follows each segment's `writer_scope` and
`reader_scope` and the caller's role.

## Run conformance

Enable the `conformance` feature and call `conformance::next::run` with
three writer handles in the genesis `writer_scope` (nodes `fixture_node(0..3)`),
a restart handle and a handle in `reader_scope` only, and a genesis factory
(`conformance::next::fixture_genesis`, whose scopes are `fixture_scope` and
`fixture_reader_scope`). Exported histories use the version 4 JSONL format
that `contract/replay` reads.
