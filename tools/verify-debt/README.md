# Final verification planner

`plan.py` uses Python 3.10+ and Git. It reads `VERIFY-DEBT.md` from the selected commit and every Git `Verify:` trailer in the requested history. Planning only runs read-only Git commands.

```sh
python3 -I tools/verify-debt/plan.py --repo . --since 8b0f5fa7 \
  --output-dir /tmp/logkeeper-verification --emit-sh
python3 -I tools/verify-debt/plan.py --repo ../rtdb --since 155dd9f37d \
  --output-dir /tmp/rtdb-verification
```

The report directory defaults to the current directory. Each invocation writes `verify-plan.md` and `verify-plan.json`. The tip defaults to `HEAD` and `--head origin/main` selects the local remote-tracking ref. `--format logkeeper`, `--format rtdb`, and `--format bijection` override automatic ledger-format detection.

Steps run in this order: lint and static gates, checks, clippy, unit tests, integration tests, chaos and fuzz, proofs, then e2e. Cargo tests explicitly limited to a library or doctests count as unit tests. Test runs without a target selector may cover integration tests and are scheduled in that phase. Deduplication compares the command, working directory, and environment. Repeated e2e requests keep the largest run count.

The planner keeps outstanding ledger rows even if they predate `--since`. Within the selected range it links rows to matching SHAs or commit subjects and can use ledger line history when those are unavailable. The JSON records the attribution for every source. Each group with known commits includes a candidate bisection window and the implicated SHAs. Use the endpoints as candidates after checking which revisions pass and fail. The **Unparsed entries** section retains manual obligations, conditions, and ambiguous wording for review. A TLC shorthand such as `TLC Model.cfg` pairs the config with `Model.tla` in the same directory.

`--emit-sh` also writes `verify-plan.sh`. Pass a path after `--emit-sh` to choose another name or an absolute location. Review the plan before running the script during the final pass. The runner uses the repository's working tree, creates a fresh run directory under `verify-plan-logs` or its first argument, and writes numbered logs for each step. It stops on the first failure and returns the command's exit status.

The fixtures are excerpts of the three repositories' `VERIFY-DEBT.md` files. The RTDB and Bijection excerpts were copied from their `origin/main` refs. Run the tests from the Logkeeper root:

```sh
python3 -I -m unittest discover -s tools/verify-debt
```
