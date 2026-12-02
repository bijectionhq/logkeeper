"""Regression tests for the gate's result checks."""

from pathlib import Path
import subprocess
import tempfile
import unittest

from absent_names import RETIRED
from gate import verdict
from gates import Command, SHELL_POLICY, cargo, command_list


EMPTY = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s"
NONEMPTY = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"


class GateTests(unittest.TestCase):
    def test_retirement_table_covers_each_design_entry(self):
        self.assertEqual(list(RETIRED), [f"E{number}" for number in range(1, 46)])
        self.assertTrue(all(RETIRED.values()))

    def test_cargo_catches_empty_and_missing_summaries(self):
        command = cargo("--lib", "misspelled")
        self.assertIn("zero tests", verdict(command, 0, EMPTY))
        self.assertIn("zero tests", verdict(command, 0, ""))
        self.assertEqual(verdict(command, 0, f"{EMPTY}\n{NONEMPTY}"), "")

    def test_control_requires_the_declared_failure(self):
        command = Command(("checker",), exit_code=12, output=r"^Error: Invariant NoFork is violated\.$")
        self.assertIn("expected exit 12", verdict(command, 0, ""))
        self.assertIn("missing expected output", verdict(command, 12, "Error: Invariant Other is violated."))
        self.assertEqual(verdict(command, 12, "Error: Invariant NoFork is violated."), "")

    def test_named_controls_need_passing_tests(self):
        command = cargo("--lib", required_tests=("control_nd1",))
        self.assertIn("control_nd1", verdict(command, 0, f"test suite::control_nd10 ... ok\n{NONEMPTY}"))
        self.assertEqual(verdict(command, 0, f"test suite::control_nd1 ... ok\n{NONEMPTY}"), "")

    def test_verus_retirement_keeps_active_areas(self):
        paths = {part for command in command_list("R", "") for part in command.argv}
        self.assertIn("stream_proposer", paths)
        self.assertIn("time_stamp", paths)
        self.assertNotIn("stream_keeper", paths)

    def test_shell_grep_uses_portable_word_boundaries(self):
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "shell.rs").write_text("let a = majority(n);\nlet b = check_majority(n);\n")
            result = subprocess.run(("git", "grep", "--no-index", "-E", SHELL_POLICY, "--", "shell.rs"),
                                    cwd=directory, text=True, capture_output=True, check=True)
        self.assertIn("let a", result.stdout)
        self.assertNotIn("let b", result.stdout)

    def test_verus_control_requires_a_proof_failure_in_its_area(self):
        command = Command(("verus",), required_controls=(("stream_repair", "NR1"),))
        self.assertIn("stream_repair/NR1", verdict(command, 0, "stream_repair nr10: 2 verified, 1 expected diagnostic(s)"))
        self.assertIn("stream_repair/NR1", verdict(command, 0, "stream_repair nr1: 2 verified, 0 expected diagnostic(s)"))
        self.assertEqual(verdict(command, 0, "stream_repair nr1-seal-before-spare: 2 verified, 1 expected diagnostic(s)"), "")


if __name__ == "__main__":
    unittest.main()
