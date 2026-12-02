# Logkeeper Lean interface

The package states the stream journal and its proposer, writer, keeper and WAL
refinements (`Logkeeper.Legacy.Stream*`) over the durable-acceptor and prefix-agreement
references in `Logkeeper.Legacy` (`DurableAcceptor`, `PrefixAgreement`,
`JournalRefinement`, `Kernel`).
Pin dependants to the exact Logkeeper revision and the same Lean toolchain.

Run `lake build` from this directory, then run `python3 audit_axioms.py`. Lake
builds the root and every `Logkeeper/` module on disk. The audit checks source
for proof placeholders, inspects the compiled declarations for axiom dependencies,
and enforces the [kernel import rules](../kernel/README.md#c2-import-rules-checked-in-ci-by-verificationleanaudit_axiomspy-w8).
