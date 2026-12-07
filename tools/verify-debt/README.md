# Final verification planner

`plan.py` uses Python 3.10+ and Git. It reads `VERIFY-DEBT.md` from the selected commit and the `Verify:` blocks in the requested history, including blocks followed by a separate co-author trailer. Planning only runs read-only Git commands.

```sh
python3 -I tools/verify-debt/plan.py --repo . --since 8b0f5fa7 \
  --output-dir /tmp/logkeeper-verification --emit-sh
python3 -I tools/verify-debt/plan.py --repo ../rtdb --head origin/main --since 155dd9f37d \
  --output-dir /tmp/rtdb-verification
python3 -I tools/verify-debt/plan.py --repo ../bijection --head origin/main --since 534bd4cf9fd \
  --output-dir /tmp/bijection-verification
```

The report directory defaults to the current directory. Each invocation writes `verify-plan.md` and `verify-plan.json`. The tip defaults to `HEAD` and `--head origin/main` selects the local remote-tracking ref. `--format logkeeper`, `--format rtdb`, and `--format bijection` override automatic ledger-format detection.

Preparation steps such as requested dependency updates run first, followed by lint and static gates, checks, clippy, unit tests, integration tests, chaos and fuzz, proofs, then e2e. Cargo tests explicitly limited to a library or doctests count as unit tests. Test runs without a target selector may cover integration tests and are scheduled in that phase. Deduplication compares the command, working directory, and environment. Repeated e2e requests keep the largest run count. RTDB Cargo steps default to `rust/` when the ledger leaves the workspace implicit.

When a `VERIFY-DEBT.md` row names a commit, by SHA or subject, that row's commands supersede the commit's `Verify:` trailer: the trailer is left out of the steps and listed under **Superseded Verify trailers**, because the row may have re-pointed or retired what the trailer names. A command the ledger marks `retired: code deleted in <sha> (coordinator <date>)` becomes a `retired` note instead of prose for review. The planner keeps outstanding ledger rows even if they predate `--since`. Within the selected range it links rows to matching SHAs or commit subjects and can use ledger line history when those are unavailable. The JSON records the original text and attribution for every source. Each group with known commits includes a candidate bisection window and the implicated SHAs. The **No check owed** section records status-only and documentation entries. **Check notes and prerequisites** preserves context such as known failures, ignored tests, source review, and bisection constraints. **Unparsed entries** retains obligations whose exact commands or expected outcomes still need review. A TLC shorthand such as `TLC Model.cfg` pairs the config with `Model.tla` in the same directory.

`--emit-sh` also writes `verify-plan.sh`. Pass a path after `--emit-sh` to choose another name or an absolute location. Review the plan before running the script during the final pass. Some historic commands refer to packages or features that existed only at the attributed revision. The runner uses the repository's working tree, creates a fresh run directory under `verify-plan-logs` or its first argument, and writes numbered logs for each step. It stops on the first failure and returns the command's exit status. Proof steps that cite `LOGKEEPER_SOURCE`, `LEAN_BIN`, or `PROOF_OUTPUT` require those variables when run. RTDB's JVM binding checks require `RTDB_NATIVE_LIBRARY` to point to the FFI shared library produced by the preceding build.

The fixtures are excerpts of the three repositories' `VERIFY-DEBT.md` files. The RTDB and Bijection excerpts were copied from their `origin/main` refs. Run the tests from the Logkeeper root:

```sh
python3 -I -m unittest discover -s tools/verify-debt
```

## Known gaps in the G13 audit

The comparison used the same ledger tips before and after the planner change. The original implementation reported 56 unparsed entries at Logkeeper `08b58d60d2ca`, 347 at RTDB `4ffab7aee4b7`, and 25 at Bijection `d538d45f9cf3`. The updated planner reports 0, 32, and 5 respectively. Logkeeper also reports zero on the G13 checkout. The later samples from RTDB `9c76ff384548` and Bijection `70247df83162` have 37 and 5 unparsed entries respectively.

RTDB line numbers below refer to `VERIFY-DEBT.md` at the two sampled revisions. The last rows identify commit `Verify:` blocks by SHA.

| RTDB gap | `4ffab7aee4b7` | `9c76ff384548` | Why review is needed |
|---|---:|---:|---|
| Post-final LOSS-GROWTH and DROPPED-GC | | 10, 11 | Design and collection work scheduled after the final pass. |
| Logkeeper writer equivocation | | 12, 389 | Production reproduction depends on a Logkeeper revision that returns the definite refusal with both seals. |
| Cross-node segment read and fence | 13, 342 | 16, 375 | The ledger asks for a full e2e scenario and provides no scenario command. The concrete cell-level checks are planned where cited. |
| Fix 11 mutation target | 17 | | Moving the mutation target is a source edit. The historical note names the old path and the replacement call site. |
| Re-pin-dependent source-lane tests | 19 | 21 | The row groups tests across commits around a compatibility boundary. Their concrete commands remain attributed to the defining rows and trailers. |
| Declared loss and disposal | 22 | 24 | The full combination of a stray marker, a successor rewrite and collection is described as a scenario without a named test. |
| Awake idle footprint | 37 | 39 | Needs a measurement harness and a resident-byte measurement procedure. |
| Placed-node migration checks | 76 | 104 | Explicit commands are planned. The remainder lists source fixes and behaviour to confirm on the migrated node. |
| Placed Multi ignored-test review | 268 | 301 | The listed suites run, with manual review of each expected failure and its reason. |
| Open-ended valid time and erase then put | 269 | 302 | Two additional behaviours to confirm. The ledger supplies no separate test selector for them. |
| Search tests that depend on classic layout keys | 270 | 303 | The suites run. Check the named cases and distinguish missing fixture behaviour from regressions. |
| Declared-loss collection negative result | 301 and `97cf5a2dfbc5` | 334 and `97cf5a2dfbc5` | Historical expected failure requires reading the failure output and confirming the collection assertion is the first failure. |
| Multi image and compiled build report | 306 | 339 | The Python checks are planned. The image review needs the selected Linux platform matrix and its build outputs. |
| Native SQL snapshot tokens | 323 | 356 | The row records missing source plumbing for the named cases. |
| Terminal and fork seal e2e coverage | 338 | | This revision requests tests that had yet to be written. |
| Unlinked seal path | 341 | | This revision requests a forged `seals_after` fixture. |
| Crypt Verus over `aad.rs` | 361 | 408 | The ledger provides a source path without a registered proof area or invocation. |
| `SourceIngest` with a driver | 382 | 429 | Coverage depends on the later driver wiring; the row names no runnable test. |
| P11 temporal areas and link | 387 | 434 | The row records proof bindings that need source changes before their checks apply. |
| `NodeStorage::source_poll` and idle park | 391 | 438 | Requires a registered source kind and a test fixture. |
| S2 classic `skipped-txs/` payloads | 393 | 440 | Historical implementation dependency on a classic writer later removed. |
| `rtdb/erased-under-view` sites | 402 | 449 | Manual audit of the remaining raise and mapping sites after classic deletion. |
| `patch_block`, wrapped `UnitStore`, and the erasure walk | 438, 445, 465 | 485, 492, 512 | The explicit suites are planned. The residual checks specify source invariants and cases for review. |
| `LifecycleBackend::seal_terminal` | 468 | 515 | Requires a source change to the implementation. |
| Create grant and disposal hook | 508, 515 | 555, 562 | No dedicated grant test is named. The disposal hook needs a running node. |
| Apply `dropped/` grants | 517 | 564 | Terraform deployment and a P30 follow-up. The runner plans format, validation, and tests from the Terraform trailers. |
| Shell-rule bindings and P28 scratchpad | | 569, 570, 572, 573 | Re-pointing shell manifests and applying a source patch require manual work. |
| Remote-storage dependents | `69be3f8a087f` | `69be3f8a087f` | The explicit `rtdb-storage` check is planned. The trailer leaves the dependent package set unspecified. |
| Pending checks | `8683cdfd9050`, `fdc34f55c176` | `8683cdfd9050`, `fdc34f55c176` | The trailers say `pending` without identifying the outstanding verification. |

Bijection has the same five entries at both sampled revisions. Lines 35, 63, 101 and `88048c6025fd`'s third `Verify:` block require rebuilding and re-pinning named evidence and route-census digests. The stale-evidence inventory runs where requested. Line 57 requests the `verification/dst` harness without identifying its suite, RTDB checkout, or evidence output directory.
