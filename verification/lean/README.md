# Logkeeper Lean interface

The package states the stream journal and its proposer, writer, keeper and WAL
refinements (`Logkeeper.Stream*`) over the durable-acceptor and prefix-agreement
references (`DurableAcceptor`, `PrefixAgreement`, `JournalRefinement`, `Kernel`).
Pin dependants to the exact Logkeeper revision and the same Lean toolchain.
