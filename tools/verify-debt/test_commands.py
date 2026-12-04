import unittest

from commands import normalize, note_kind
from sources import read_ledger
from test_sources import fixture


class CommandTests(unittest.TestCase):
    def test_explicit_cargo_keeps_scope_filter_and_test_harness_flags(self):
        steps, rest = normalize("cargo test --locked --package=rtdb-db --lib collect -- --ignored")
        self.assertEqual(rest, "")
        self.assertEqual(steps[0].argv, (
            "cargo", "test", "--lib", "--locked", "-p", "rtdb-db", "collect", "--", "--ignored",
        ))
        self.assertEqual(steps[0].phase, "unit tests")

    def test_logkeeper_package_shorthand(self):
        steps, rest = normalize(
            "check and clippy logkeeper-net with tls and no default features; "
            "test logkeeper-net, logkeeper-server, and logkeeper with all features; built: no"
        )
        self.assertEqual(rest, "")
        self.assertEqual(len(steps), 5)
        self.assertIn("--features", steps[0].argv)
        self.assertIn("--no-default-features", steps[1].argv)
        self.assertIn("--all-features", steps[-1].argv)
        self.assertEqual(steps[-1].argv.count("-p"), 3)

    def test_rtdb_expands_separate_filters_against_the_adjacent_test(self):
        row = next(row for row in read_ledger(fixture("rtdb"), "rtdb") if "split wake" in row.label)
        steps, _ = normalize(row.text)
        self.assertEqual([step.argv[-1] for step in steps[1:]], [
            "a_wake_creates_its_awake_timer", "a_writer_that_sees_fenced_reseals",
            "a_handoffs_successor_seals", "a_planned_handoff_fences_first",
        ])
        self.assertEqual([step.phase for step in steps], ["check", "unit tests", "unit tests", "unit tests", "e2e"])

    def test_rtdb_preserves_feature_and_target_variants(self):
        steps, _ = normalize(
            "`cargo check --locked -p rtdb-node --tests`, the same with `--features multi`, "
            "`cargo test --locked -p rtdb-node --test series`, `--test fragments` and `--test vector`"
        )
        self.assertEqual(len(steps), 5)
        self.assertNotIn("--features", steps[0].argv)
        self.assertIn("multi", steps[1].argv)
        self.assertEqual([step.argv[-1] for step in steps[2:]], ["series", "fragments", "vector"])

    def test_rtdb_proof_runner_keeps_cwd_and_environment(self):
        rows = read_ledger(fixture("rtdb"), "rtdb")
        row = next(row for row in rows if "AdapterRetry" in row.text)
        steps, _ = normalize(row.text)
        self.assertEqual([step.cwd for step in steps], [".", ".", "verification/rtdb"])
        self.assertEqual(steps[-1].argv, ("lake", "build", "RTDB.Erase.AdapterRetry"))
        row = next(row for row in rows if "system_time" in row.text)
        steps, _ = normalize(row.text)
        self.assertEqual(steps[0].env, ("BIJECTION_LOCAL_EXECUTION=owner-authorized",))

    def test_bijection_separates_lint_from_no_cargo_and_reports_manual_debt(self):
        rows = read_ledger(fixture("bijection"), "bijection")
        row = next(row for row in rows if "new evidence page" in row.text)
        steps, _ = normalize(row.text)
        self.assertEqual([step.argv for step in steps], [("just", "stack", "lint", "llm-wiki")])
        row = next(row for row in rows if "Gate digests to re-pin" in row.text)
        steps, rest = normalize(row.text)
        self.assertFalse(steps)
        self.assertIn("Gate digests to re-pin", rest)

    def test_bijection_cargo_for_named_packages(self):
        row = next(row for row in read_ledger(fixture("bijection"), "bijection") if "for `bijection-store`" in row.text)
        steps, rest = normalize(row.text)
        self.assertEqual(len(steps), 3)
        self.assertTrue(all("bijection-cell" in step.argv for step in steps))
        self.assertIn("verification/dst", rest)

    def test_proof_kinds_and_e2e_repetition(self):
        for wording in (
            "Verus area `log_rules`", "`python3 verification/link/run.py`", "TLC `model.cfg`",
        ):
            with self.subTest(wording=wording):
                steps, rest = normalize(wording)
                self.assertEqual([step.phase for step in steps], ["proofs"])
                self.assertEqual(rest, "")
        steps, _ = normalize("`cargo test -p rtdb-e2e --test scenarios handoff` (×5)")
        self.assertEqual((steps[0].phase, steps[0].repeat), ("e2e", 5))

    def test_unsupported_shell_and_already_completed_gate_are_not_steps(self):
        self.assertEqual(normalize("`crate-graph check --only boundaries` ran on the change"), ([], ""))
        steps, rest = normalize("`cargo test -p logkeeper | tee test.log`")
        self.assertEqual(steps, [])
        self.assertIn("tee", rest)

    def test_explicit_commands_from_deferred_proofs_and_dependency_pins(self):
        cases = {
            'python3 verification/rtdb/shell_gate.py --logkeeper-root "${LOGKEEPER_SOURCE:?}" seat-roll': (
                "python3", "verification/rtdb/shell_gate.py", "--logkeeper-root", "${LOGKEEPER_SOURCE:?}", "seat-roll",
            ),
            "/Users/sachaichbiah/.elan/bin/lake build": ("lake", "build"),
            "`cargo metadata --locked --format-version 1 >/dev/null`": (
                "cargo", "metadata", "--locked", "--format-version", "1",
            ),
            "`cargo tree --locked -p rtdb-logkeeper -i logkeeper-contract`": (
                "cargo", "tree", "--locked", "--invert", "logkeeper-contract", "-p", "rtdb-logkeeper",
            ),
            "`terraform -chdir=aws/terraform/rtdb-cluster validate`": (
                "terraform", "-chdir=aws/terraform/rtdb-cluster", "validate",
            ),
        }
        for wording, argv in cases.items():
            with self.subTest(wording=wording):
                steps, rest = normalize(wording)
                self.assertEqual(rest, "")
                self.assertEqual([step.argv for step in steps], [argv])
        steps, rest = normalize(
            "VERUS_Z3_PATH=/Users/sachaichbiah/.local/verus/z3 python3 verification/verus/run.py log_rules"
        )
        self.assertEqual(rest, "")
        self.assertEqual(steps[0].env, ("VERUS_Z3_PATH=/Users/sachaichbiah/.local/verus/z3",))

    def test_logkeeper_maps_proof_references_and_retains_test_filters(self):
        cases = {
            "the Lean final pass below": ("python3", "audit_axioms.py", "--selftest"),
            "Lean `Step.endCold` (PROOF-TASKS `API1-c9-lean-endcold`)": ("lake", "build", "Logkeeper.Ideal.Term"),
            "none (docs only); the proof tasks owe Verus `log_rules`": ("python3", "verification/verus/run.py", "log_rules"),
            "Verus `SCALE-S3-witness-reuse`, `SCALE-S3-witness-sampling`": ("python3", "verification/verus/run.py", "log_rules"),
            "`cargo test -p logkeeper --test scale` (gating; with `--features stream` for the member-lookup test)": (
                "cargo", "test", "--features", "stream", "-p", "logkeeper", "--test", "scale",
            ),
            "`cargo +nightly fuzz run hint_v6 -- -runs=1000`": (
                "cargo", "+nightly", "fuzz", "run", "hint_v6", "--", "-runs=1000",
            ),
        }
        for wording, argv in cases.items():
            with self.subTest(wording=wording):
                steps, _ = normalize(wording, layout="logkeeper")
                self.assertIn(argv, [step.argv for step in steps])

    def test_rtdb_expands_adjacent_scope_and_filter_lists(self):
        cases = (
            ("`cargo test --locked -p rtdb-format --test xtdb_refusal`, `--test source_classification`",
             ["xtdb_refusal", "source_classification"]),
            ("`cargo test --locked -p rtdb-index fold_meta` and `catalog::pages`", ["fold_meta", "catalog::pages"]),
            ("`cargo test --locked -p rtdb-base` with `--test allocation_scope`, `--test memory` separately",
             ["allocation_scope", "memory"]),
            ("`cargo test --locked -p rtdb-e2e --test scenarios` filters `a_parks_drop_verifies`, `segment` and `erased_entity`",
             ["a_parks_drop_verifies", "segment", "erased_entity"]),
        )
        for wording, filters in cases:
            with self.subTest(wording=wording):
                steps, rest = normalize(wording, layout="rtdb")
                self.assertEqual([step.argv[-1] for step in steps], filters)
                self.assertEqual(rest, "")

    def test_rtdb_named_e2e_and_proof_loop(self):
        steps, rest = normalize("the across-roll e2e scenario ×5", layout="rtdb")
        self.assertEqual(rest, "")
        self.assertEqual(steps[0].argv[-1], "a_session_reads_on_across_a_roll_on_its_node")
        self.assertEqual(steps[0].repeat, 5)
        steps, rest = normalize(
            'for proof in ordinary_store_selection ordinary_store_bound_supply; do '
            'BIJECTION_LOCAL_EXECUTION=owner-authorized PYTHONDONTWRITEBYTECODE=1 '
            'python3 "verification/lean/$proof.py" --lean "${LEAN_BIN:?}" '
            '--output "${PROOF_OUTPUT:?}/$proof" || exit; done', layout="rtdb",
        )
        self.assertEqual(rest, "")
        self.assertEqual([step.argv[-1] for step in steps], [
            "${PROOF_OUTPUT:?}/ordinary_store_selection", "${PROOF_OUTPUT:?}/ordinary_store_bound_supply",
        ])

    def test_bijection_named_lints_and_stale_evidence_inventory(self):
        steps, _ = normalize(
            "stack build/cargo policy tests (`test_rule_contract.py`, `test_config.py`); "
            "`check_ownership.py --check`; `verification/verus/check_bindings.py`; "
            "`stalerefs.py --check`; `just stack lint llm-wiki`", layout="bijection",
        )
        self.assertEqual([step.argv[1] for step in steps], [
            "tools/stack/build/cargo/test_rule_contract.py", "tools/stack/build/cargo/test_config.py",
            "verification/inventory/check_ownership.py", "verification/verus/check_bindings.py",
            "verification/gate/stalerefs.py", "stack",
        ])
        steps, rest = normalize("Re-pin at the final pass. Run `evidence_fresh.py --stale-only` for the list.",
                                layout="bijection")
        self.assertEqual(steps[0].argv[-2:], ("verification/gate/evidence_fresh.py", "--stale-only"))
        self.assertIn("Re-pin", rest)

    def test_bijection_cargo_scope_in_trailers(self):
        for wording in (
            "cargo check -p bijection-store -p store_lowering --all-targets --all-features; "
            "cargo clippy and cargo test for the same packages",
            "cargo check --all-targets --all-features, cargo clippy --all-targets and "
            "cargo test for -p bijection-store -p store_lowering",
        ):
            steps, rest = normalize(wording, layout="bijection")
            self.assertEqual(rest, "")
            self.assertEqual([step.argv[1] for step in steps], ["check", "clippy", "test"])
            self.assertTrue(all(step.argv[-4:] == ("-p", "bijection-store", "-p", "store_lowering") for step in steps))

    def test_terraform_tail_scopes_format_validate_and_tests_to_the_module(self):
        steps, rest = normalize(
            "terraform fmt -check and terraform validate in aws/terraform/rtdb-cluster; tftest; built: no",
            layout="rtdb",
        )
        self.assertEqual(rest, "")
        self.assertEqual([step.argv for step in steps], [
            ("terraform", "-chdir=aws/terraform/rtdb-cluster", "fmt", "-check"),
            ("terraform", "-chdir=aws/terraform/rtdb-cluster", "validate"),
            ("terraform", "-chdir=aws/terraform/rtdb-cluster", "test"),
        ])

    def test_jvm_binding_checks_keep_the_native_library_as_a_required_argument(self):
        steps, rest = normalize(
            "run the JVM binding tests that load `xtdb.rust-test`, `xtdb.rust.corpus` and "
            "`xtdb.rust.property-corpus` once Gradle is allowed", layout="rtdb",
        )
        self.assertEqual(rest, "")
        build, gradle = steps
        self.assertEqual(build.argv[-4:], ("--manifest-path", "rust/Cargo.toml", "-p", "rtdb-ffi"))
        self.assertEqual(gradle.argv, (
            "sh", "./gradlew", "-Dxtdb.native.library=${RTDB_NATIVE_LIBRARY:?}",
            ":bindings:xtdb-rust-bindings:test", ":bindings:xtdb-rust-bindings:integration-test", "--continue",
        ))
        self.assertEqual((build.phase, gradle.phase), ("check", "integration tests"))

    def test_notes_preserve_constraints_and_unhandled_argv(self):
        wording = "Bisect: 7b43db44ab does not compile on its own; a final-pass bisect skips it."
        steps, rest = normalize(wording, layout="rtdb")
        self.assertFalse(steps)
        self.assertEqual(note_kind(wording, rest, "rtdb", "Standing items", False), "Bisection constraint")
        wording = "P24; `cargo test -p logkeeper | tee test.log`"
        self.assertIsNone(note_kind(wording, wording, "rtdb", "Per commit", True))
        self.assertFalse(normalize("re-pin gate digests (lean System, PortBridge, Trace)", layout="bijection")[0])
