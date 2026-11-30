# Formal verification inventory

2026-11-30. This inventory lists what is machine-checked for the writer-driven journal, what
is only modeled, and what remains. The design is [`target-journal.md`](target-journal.md),
and section 16 there describes each method. CI runs every check below in the `proofs` job
(section 12.5).

## Status vocabulary

| Status | Meaning |
| --- | --- |
| **Shipped-verified** | Verus proves the shipped Rust function against laws, and each control that mutates the shipped source fails at its declared law. |
| **Shipped-linked** | As above, and the function's Verus spec is regenerated into Lean and proved equivalent to the named Lean definition (`verification/link`). |
| **Modeled** | General Lean theorem or bounded TLC result over a model; no production link. |
| **Replayed** | The shipped keeper's effects, recorded by the seeded simulator, satisfy the Lean model. |
| **Premise** | Stated assumption, not proved. |

## Proof stack

| Layer | Tool | Scope |
| --- | --- | --- |
| Reference | Lean 4.35 (`verification/lean`) | `Kernel`, `DurableAcceptor`, `PrefixAgreement` and `JournalRefinement`, plus `Stream*` for the journal, I/O automaton, writer, head, reconfiguration, WAL, read, recovery and proposer. Standard axioms only. |
| Bounded models | TLC 2.19 (`119-stream-journal`, `117-shared-wal`, `118-holds-vs-grace`, `29-read-index`) | `StreamJournal.tla` with ten scenarios, each with witnesses and negative controls. |
| Production refinement | Verus `0.2026.11.20.9da409b`, Z3 4.16 (`verification/verus`) | Five areas. |
| Verus to Lean | `verification/link` | 38 equivalences, with 39 controls on both sides. |
| Conformance | `check_journal_wire.py`, seeded simulation, `journal_contract::conformance` | Wire tables, shipped keeper and writer under faults, linearizability. |
| Trace replay | `lean/run_stream_traces.py` | Every keeper effect of the seeded simulation, replayed in Lean, with 45 mutation controls. |

## Verus areas

| Area | Verified functions | Controls | Production code |
| --- | ---: | ---: | --- |
| `stream_keeper` | 36 | 21 | `keeper/rules.rs`: create, seal, sync, append, trim, check, read, delete, discard and quota decisions |
| `stream_writer` | 23 | 17 | `writer/decision.rs`: acknowledgement, seal ranking by `(synced, tail, chain_tail)`, sync start, publication bounds, head freshness and quorum |
| `stream_proposer` | 20 | 7 | `proposer/`: ticket matching, the two-majority rule for `Reconfigure`, seal quorum over named ensembles and the `Fenced` report |
| `stream_chain` | 19 | 10 | `keeper/chain.rs`: link continuation, the publication cut, signing only committed facts, admission and stale seals |
| `stream_wal` | 93 | 15 | WAL, pack and index byte formats and layout |

## Properties

| ID | Property | Status | Evidence |
| --- | --- | --- | --- |
| J1 | Committed records are contiguous and immutable; one record per LSN | Modeled, shipped-verified for the keeper rules | `StreamJournal`, `StreamReconfiguration` (`committed_entries_agree_across_reconfiguration`), `stream_keeper` |
| J2 | A fenced epoch cannot commit; seals cover acknowledged appends | Modeled, shipped-linked | `StreamJournal`, TLC `rules`, `protocol`, `takeover`; `link_may_seal`, `link_covers`, `link_acknowledged` |
| J3 | Seal ranks by `(synced, tail, chain_tail)`, which is prefix order within an epoch | Shipped-linked | `StreamReconfiguration.rank_is_prefix_order`; `link_outranks` against `SealRankBelow` |
| J4 | Head is linearizable | Modeled, shipped-linked | `StreamJournal`, `StreamHead`; Study 29; `link_fresh_sample`, `link_eligible_sample`, `link_head_quorum` |
| J5 | A reply is durable before it is sent; frames demultiplex exactly | Modeled | TLC `wal`; `StreamWAL`; Study 117 bridge |
| J6 | WAL, pack and index bytes round-trip and reject torn or corrupt input | Shipped-verified, shipped-linked | `stream_wal` (byte laws), `link_frame_wire` and the other `StreamWAL` equivalences |
| C1 | One committed link per chain index; no fork across a `Reconfigure` | Modeled | `StreamReconfiguration`; TLC `reconfigure`, `takeover` |
| C2 | A `Reconfigure` commits on a majority of both ensembles | Shipped-verified, modeled | `stream_proposer`; Lean `linkIncoming`; TLC `takeover` (`link-outgoing-only` control) |
| C3 | A certificate contains a genuine share; a head is signed only by a member holding its leaves | Modeled, shipped-verified | `StreamReconfiguration`; `stream_chain` |
| C4 | The admission guarantees two copies in the new ensemble | Modeled | `StreamReconfiguration.two_copies_after_change`; TLC `reconfigure` (`no-barrier` control) |
| C5 | A seal behind a committed `Reconfigure` is stale | Shipped-verified | `stream_chain`, TLC `takeover` (`EPromise`) |
| C6 | An append is `Fenced` only when no keeper may hold it | Shipped-verified | `stream_proposer` |
| R1 | Keeper effects of the seeded simulation refine Study 119 | Replayed | `run_stream_traces.py` |
| R2 | Stream I/O guards (append head, issued positions, capacity discard) | Modeled | `StreamIO`, `run_stream_io_controls.py` |

## Premises stated, not proved

Cryptographic hash and signature security (SHA-256 collision resistance at 128 bits for stream
IDs; Ed25519); filesystem and directory sync semantics (qualified per deployment, section 15.1
of the spec); fewer than a majority of an ensemble's keys stolen; bounded clock error for timed
originals; independent AZ failure; Tokio fairness; one well-formed TLS identity per keeper and
client.

## Not covered

- Replacement proofs. `StreamReplacement.lean`, the TLA `replacement` scenario and the
  `Replace` rows of the trace checker model the earlier `Replace` request. They still check, but
  the shipped journal reconfigures through `Reconfigure` links, which `StreamReconfiguration`
  and the `reconfigure` and `takeover` scenarios cover.
- Async socket handling, file metadata crash points and arbitrary combinations of faults are
  outside the bounded simulation.
- A Verus proof of `Writer::reconfigure` and the repairer's control flow; the simulation and
  the writer tests cover them.
