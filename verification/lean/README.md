# Logkeeper Lean package

[The Lean inventory](../formal-inventory.md#lean-module-bindings) records
the law, source binding and verification status of each module. The
[Core model inventory](../formal-inventory.md#lean-abstract-0-model) gives
the top-level theorem statements and their premises.

From this directory, `lake build` checks the package and
`python3 audit_axioms.py` checks dependencies on axioms and the Ideal model's
import boundary. The audit also has a `--selftest` mode.
