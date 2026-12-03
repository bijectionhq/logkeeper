# Proposer tickets, decisions, and observation

This area mounts the production ticket allocator, the shared Writer decisions,
and the Observe predicates. It verifies that tickets are fresh, that only the
matching ticket receives a reply, and that observation retries consume a
finite budget. A linearizable observation needs every named ensemble, a
confirmed sample, and coverage of both the committed cut and the retained
floor.

The shared Writer rules cover history rank, the outgoing and incoming
majorities at a reconfiguration, and the absence of possible acceptance when
reporting `Fenced`. The `kernel_seal`, `kernel_holder`, and `kernel_outcome`
areas cover the corresponding kernel decisions.

The controls edit shipped Rust and require a Verus diagnostic at the affected
law or function. `NB1-ignore-named-ensembles` removes the Observe requirement
for a majority in each named ensemble.
