import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from plan import make_plan, quote_command, shell, window
from sources import Commit, git, revision


class PlanTests(unittest.TestCase):
    def test_reads_committed_ledger_and_groups_deduplicated_commands(self):
        with tempfile.TemporaryDirectory() as root:
            repo = Path(root) / "repo with spaces"
            repo.mkdir()
            git(repo, "init", "-q")
            git(repo, "config", "user.name", "Fixture")
            git(repo, "config", "user.email", "fixture@example.invalid")
            git(repo, "config", "core.hooksPath", "/dev/null")
            ledger = repo / "VERIFY-DEBT.md"
            ledger.write_text(
                "| SHA | Change | Checks run | Checks owed |\n|---|---|---|---|\n"
                "| Old debt | Earlier work | `cargo check` | Try the old scenario manually |\n"
                "| Documentation | Usage notes | Built: no | none (documentation only) |\n",
                encoding="utf-8",
            )
            git(repo, "add", ledger.name)
            git(repo, "commit", "-qm", "Baseline", "-m", "Verify: cargo check -p before-range")
            since = revision(repo, "HEAD")
            git(repo, "commit", "--allow-empty", "-qm", "First change", "-m",
                "Verify: cargo test -p logkeeper --lib proof; cargo check -p logkeeper --all-features")
            first = revision(repo, "HEAD")
            with ledger.open("a", encoding="utf-8") as file:
                file.write(f"| `{first[:8]}` | First change | `cargo test -p done` | "
                           "`cargo check --all-features --package=logkeeper`; manual evidence review |\n")
            git(repo, "add", ledger.name)
            git(repo, "commit", "-qm", "Second change", "-m",
                "Verify: cargo check --all-features -p logkeeper; cargo clippy -p logkeeper")
            head = revision(repo, "HEAD")
            ledger.write_text("uncommitted data", encoding="utf-8")
            output = Path(root) / "reports"
            subprocess.run([
                sys.executable, "-I", str(Path(__file__).with_name("plan.py")), "--repo", str(repo),
                "--since", since, "--output-dir", str(output), "--emit-sh",
            ], check=True, capture_output=True)
            report = json.loads((output / "verify-plan.json").read_text())
            self.assertEqual(report["commits_scanned"], 2)
            # The ledger row naming the first change supersedes that commit's own Verify: trailer.
            self.assertEqual([group["phase"] for group in report["groups"]], ["check", "clippy"])
            first_group = report["groups"][0]
            self.assertEqual(first_group["range"], {"base": since, "tip": head, "commits": [first, head]})
            step, = first_group["steps"]
            self.assertEqual(step["sources"], ["ledger:5", f"verify:{head}:1"])
            self.assertEqual([entry["commit"] for entry in report["superseded_trailers"]], [first])
            self.assertEqual(report["sources"]["ledger:5"]["attribution"], "ledger reference")
            self.assertEqual({note["source"] for note in report["unparsed"]}, {"ledger:3", "ledger:5"})
            self.assertEqual(report["no_check_owed"], ["ledger:4"])
            md = (output / "verify-plan.md").read_text()
            self.assertIn("Unparsed entries", md)
            self.assertIn("manual evidence review", md)
            self.assertNotIn("uncommitted data", md)
            self.assertNotIn("before-range", md)
            self.assertTrue((output / "verify-plan.sh").stat().st_mode & 0o100)
            self.assertEqual(make_plan(repo, head, head, None)["commits_scanned"], 0)
            rtdb = make_plan(repo, since, head, "rtdb")
            self.assertTrue(all(step["cwd"] == "rust" for group in rtdb["groups"] for step in group["steps"]))

    def test_a_ledger_row_naming_a_commit_supersedes_its_verify_trailer(self):
        with tempfile.TemporaryDirectory() as root:
            repo = Path(root)
            git(repo, "init", "-q")
            git(repo, "config", "user.name", "Fixture")
            git(repo, "config", "user.email", "fixture@example.invalid")
            git(repo, "config", "core.hooksPath", "/dev/null")
            ledger = repo / "VERIFY-DEBT.md"
            ledger.write_text("| SHA | Change | Checks run | Checks owed |\n|---|---|---|---|\n", encoding="utf-8")
            git(repo, "add", ledger.name)
            git(repo, "commit", "-qm", "Baseline")
            since = revision(repo, "HEAD")
            git(repo, "commit", "--allow-empty", "-qm", "Move the test", "-m",
                "Verify: cargo test -p removed-crate --lib moved_test")
            moved = revision(repo, "HEAD")
            git(repo, "commit", "--allow-empty", "-qm", "Unnamed change", "-m", "Verify: cargo check -p kept")
            with ledger.open("a", encoding="utf-8") as file:
                file.write(f"| `{moved[:8]}` | Move the test | Built: no | `cargo test -p new-crate --lib moved_test` |\n")
            git(repo, "add", ledger.name)
            git(repo, "commit", "-qm", "Re-point the owed test")
            head = revision(repo, "HEAD")
            plan = make_plan(repo, since, head, None)
            argvs = {tuple(step["argv"]) for group in plan["groups"] for step in group["steps"]}
            self.assertIn(("cargo", "test", "--lib", "-p", "new-crate", "moved_test"), argvs)
            self.assertIn(("cargo", "check", "-p", "kept"), argvs)
            self.assertFalse(any("removed-crate" in argv for argv in argvs))
            entry, = plan["superseded_trailers"]
            self.assertEqual((entry["commit"], entry["rows"]), (moved, ["ledger:3"]))

    def test_a_retired_ledger_command_is_a_note_not_review_prose(self):
        with tempfile.TemporaryDirectory() as root:
            repo = Path(root)
            git(repo, "init", "-q")
            git(repo, "config", "user.name", "Fixture")
            git(repo, "config", "user.email", "fixture@example.invalid")
            git(repo, "config", "core.hooksPath", "/dev/null")
            (repo / "VERIFY-DEBT.md").write_text(
                "## Per commit\n\n"
                "- `fix(a): one` (lane): built: no. Run `cargo test --locked -p kept one`, "
                "retired: code deleted in 0123456789 (coordinator 2026-12-07).\n"
                "- `fix(b): two` (lane): built: no. Run retired: code deleted in abcdef1234 (coordinator 2026-12-07).\n",
                encoding="utf-8",
            )
            git(repo, "add", "VERIFY-DEBT.md")
            git(repo, "commit", "-qm", "Ledger")
            head = revision(repo, "HEAD")
            plan = make_plan(repo, head, head, "rtdb")
            argvs = [list(step["argv"]) for group in plan["groups"] for step in group["steps"]]
            self.assertEqual(argvs, [["cargo", "test", "--locked", "-p", "kept", "one"]])
            self.assertEqual(plan["unparsed"], [])
            self.assertEqual(plan["no_check_owed"], [])
            self.assertEqual([note["kind"] for note in plan["notes"]], ["retired", "retired"])
            self.assertEqual(plan["notes"][1]["text"], "retired: code deleted in abcdef1234 (coordinator 2026-12-07)")

    def test_shell_quotes_required_variables_and_keeps_other_dollars_literal(self):
        command = quote_command({"env": (), "argv": ["printf", "%s", "${PROOF_OUTPUT:?}/fold", "$(ignored)"]})
        self.assertEqual(command, "printf %s \"${PROOF_OUTPUT:?}/fold\" '$(ignored)'")

    def test_window_contains_both_sides_of_a_merge(self):
        history = {
            "left": Commit("left", ("base",), "Left", ()),
            "right": Commit("right", ("base",), "Right", ()),
            "merge": Commit("merge", ("left", "right"), "Merge", ()),
        }
        self.assertEqual(window(("left", "right"), history, "base", "merge"), {
            "base": "base", "tip": "merge", "commits": ("left", "right"),
        })

    def test_shell_logs_each_step_and_stops_on_first_failure(self):
        with tempfile.TemporaryDirectory() as root:
            repo = Path(root) / "repo with 'quotes'"
            (repo / "subdir").mkdir(parents=True)
            plan = {"repo": str(repo), "unparsed": [], "groups": [{"steps": [
                {"number": 1, "argv": ["printf", "%s\\n", "literal $(ignored)"], "env": [], "cwd": "subdir", "repeat": 2},
                {"number": 2, "argv": ["false"], "env": [], "cwd": ".", "repeat": 1},
                {"number": 3, "argv": ["printf", "must not run"], "env": [], "cwd": ".", "repeat": 1},
            ]}]}
            output = Path(root) / "logs"
            result = subprocess.run(["sh", "-s", "--", str(output)], input=shell(plan), text=True, capture_output=True)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("Step 002 failed", result.stderr)
            log_dir, = output.iterdir()
            log = (log_dir / "001.log").read_text()
            self.assertIn(str(repo / "subdir"), log)
            self.assertIn("attempt 2 of 2\nliteral $(ignored)", log)
            self.assertEqual(sorted(file.name for file in log_dir.iterdir()), ["001.log", "002.log"])
