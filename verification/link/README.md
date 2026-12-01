# Mechanical correspondence between Verus and Lean

From the Logkeeper checkout root, run both verifiers.

```sh
tools=/Users/sachaichbiah/code/codesign-agents/tools
python3 verification/verus/run.py --verus "$tools/verus"
python3 verification/link/run.py
```

The Verus runner checks the shipped functions and their production mutation
controls. The link runner checks the reference side of that evidence. It uses
the Lean package's pinned toolchain via `~/.elan/bin/lake`. Pass `--lake PATH`
to select another Lake executable or `--emit` to inspect the generated Lean
definitions.

## Coverage and maintenance

The [inventory](inventory.md) lists each harness declaration, its named Lean
counterpart where applicable, and which part of the correspondence is
mechanical. [specs.json](specs.json) names the Rust source definitions used to
generate `Logkeeper.Generated.Verus`. It also lists the helper definitions
that those specs call. The runner builds
[Equivalences.lean](Equivalences.lean) against the generated module in a
temporary copy of the Lean package.

Each linked spec requires an equivalence theorem whose statement mentions
the actual generated definition and the named reference definition. The
Lean kernel checks the theorem and the runner audits its transitive axioms
against `propext`, `Classical.choice`, and `Quot.sound`. When adding or renaming
a declaration, update the inventory. To add an equivalence, also add the
source spec and Lean name to the manifest and prove `link_<spec name>` in the
area's namespace. Unsupported syntax inside a selected spec fails generation
with its source path and line. The inventory records unsupported syntax and
projection gaps for the remaining claims.

## Representations

- Mathematical `int` and `nat` map to `Int` and `Nat`. An unsigned value
  carried as `Nat` comes from the interval `[0, 2^bits)`. The `usize` width for
  this harness is 64 bits. Finite unsigned casts retain truncation.
  [Verus cast semantics](https://verus-lang.github.io/verus/guide/reference-as.html)
- Bytes use `UInt8`, including when carried by a list. Array width and slice
  extent come from the applicable Rust type or proof domain. Predicates use
  `Prop`, with `Bool` for stored flags and theorems equating Boolean references
  to `true` where necessary.
- `Seq` is a list, `Map` is an option-valued function, and `Set` and `ISet`
  are predicates. Linked index operations at an unspecified value remain
  opaque. The indexed membership and pairwise lemmas prove that the explicit
  bounds suffice.
- [mappings.py](mappings.py) and [Bridge.lean](Bridge.lean) give the concrete
  field and variant projections. The stream specs use none beyond `Ordering`.

The translator and its representation mappings are part of the trusted
bridge. The Lean audit covers the emitted definitions and the stated
equivalences.

## Mutation controls

[controls.json](controls.json) contains one comparison flip and one omitted
conjunct on the Verus side, plus a changed definition on the Lean side. Each
mutation must still build the generated module and its dependencies. The
runner then requires a Lean proof error inside the named equivalence and
rejects unrelated failures. It applies each mutation in memory or in the
temporary Lean package and leaves the checkout unchanged.

## Stream journal

The generator extracts the single result postcondition from the shipped Verus
contracts in `src/stream/keeper/rules.rs` and `src/stream/writer/decision.rs`.
The Verus runner checks those contracts against their executable bodies.
Twenty-nine Lean theorems link the generated definitions to Study 119 and its I/O automaton. The
epoch projection reserves model epoch zero for the initial empty vote.
The acknowledgement link assumes the three slots project the observed durable
prefix witnesses, and the keeper retry link covers the model's single-record
case. Twenty-four stream controls change the Verus postconditions or Lean model
definitions and must fail at their named equivalence.

The writer links cover the recovery start and fallback epoch, append head and tail
bounds, head sample freshness and eligibility, and the index and quorum decisions.
The Lean statements apply these links to Sync agreement, exact fallback records,
append sendability and confirmed sampling. They take reply provenance and the
assigned byte slice from the async projection described in [the refinement notes](../lean/stream-async.md).

The replacement links cover every projected Replace decision and the
installation's ensemble and learner fields. The ensemble check also links
the three concrete keeper IDs to nonzero, distinct model IDs. The inventory
records the remaining projection work for the keeper's native state.

The WAL links cover the shipped frame encoder and acceptance predicate, the
four-byte big-endian word codec, and the fragment, index header, stream row, and
extent field order. `linked_wal_replays` feeds frames produced by the generated
encoder into the byte decoder and the recovery scan. `StreamWAL.lean` proves
that every proper frame prefix is rejected and that a torn newest frame
preserves the completed entries. The semantic classifier consumes the exact
decoded fragment bodies. The Rust proofs cover the fragment and index
parsers, the bounded reads, and the exact extent bytes.
The WAL framing proofs treat the protobuf request as opaque bytes.
The Append wire links project the registered protobuf schema and the actual
WAL writer's and reader's field keys and order into the same Lean layout.
The writer projection follows the domain field bindings and the ordinary
record runs from preparation to emission. Both WAL replay paths and the
writer use the shared stream codec. Verus checks the stream round trip,
the exact size and encoding of bounded fields, and the original payload
spans supplied to emission.
Nested timed messages, links and certificates keep their protocol codecs.

The publication extractor covers the fallible calls in
`new_segment`, `start_rotation`, `Pack::sync`, `Checkpoint::write`, and
`atomic_file`. Lean checks their sequence against the WAL publication model.
For a nonempty keeper round, it also follows the framed write and segment sync
into the atomic durable-end publication, then checks the order of signing,
reader notification and reply release in `Engine::round`.
The generated `replayable_prefix` guard links to `StreamWAL.durablePrefix`.
The Verus marker proof checks the segment sequence, exact byte offset and
CRC before that guard is applied.
The replay route and next-position links use the decoded stream and position
at the keeper's recovery and apply sites.
The next-position theorem supplies the exact append position to the journal
model and reserves the fully trimmed floor.
The [storage qualification matrix](../target-journal.md#151-storage-premises-and-deployment-qualification)
records the premises for file sync, directory sync, and atomic rename, and
the CRC-32 dependency premise.
