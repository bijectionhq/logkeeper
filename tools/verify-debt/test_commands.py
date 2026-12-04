import unittest

from commands import normalize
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
