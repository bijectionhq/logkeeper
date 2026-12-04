from pathlib import Path
import tempfile
import unittest

from sources import commits, detect_format, git, ledger_attributions, read_ledger, revision, verify_blocks

FIXTURES = Path(__file__).with_name("fixtures")


def fixture(layout):
    return (FIXTURES / f"{layout}.md").read_text(encoding="utf-8")


class LedgerTests(unittest.TestCase):
    def test_detect_all_formats(self):
        for layout in ("logkeeper", "rtdb", "bijection"):
            with self.subTest(layout=layout):
                self.assertEqual(detect_format(fixture(layout)), layout)

    def test_logkeeper_uses_checks_owed_and_preserves_lean_directory(self):
        rows = read_ledger(fixture("logkeeper"), "logkeeper")
        fixture_row = next(row for row in rows if row.label == "0b4db883")
        self.assertIn("cargo check -p logkeeper-net --no-default-features", fixture_row.text)
        self.assertNotIn("run.py --static", fixture_row.text)
        audit = next(row for row in rows if "propext" in row.text)
        self.assertEqual(audit.cwd, "verification/lean")
        self.assertIn("Classical.choice", audit.text)

    def test_rtdb_preserves_per_commit_subject_and_regression_context(self):
        rows = read_ledger(fixture("rtdb"), "rtdb")
        row = next(row for row in rows if row.label.startswith("e2e:"))
        self.assertEqual(row.references, (row.label,))
        self.assertTrue(row.text.startswith("run `cargo check"))
        self.assertIn("Failing test:", rows[-1].text)
        self.assertEqual(rows[-1].section, "Regressions")

    def test_rtdb_subject_with_inline_code(self):
        row, = read_ledger(
            "## Per commit\n- `tidy(bindings): the JVM tests alias the native namespace as `native`` "
            "(eg-s6/b2): not run; run the JVM binding tests.", "rtdb",
        )
        self.assertEqual(row.label, "tidy(bindings): the JVM tests alias the native namespace as `native`")
        self.assertEqual(row.text, "not run; run the JVM binding tests.")

    def test_bijection_multiline_commit_metadata(self):
        rows = read_ledger(fixture("bijection"), "bijection")
        row = next(row for row in rows if "cargo test -p host --lib native::usage" in row.text)
        self.assertEqual(row.references, ("Wire the storage census into Host's restore and maintenance (RG-342)",))
        self.assertIn("native::maintenance", row.text)
        self.assertIn("84cf78b63f3", rows[-1].references)

    def test_table_code_and_escaped_pipes_do_not_split_columns(self):
        row, = read_ledger(r"| SHA123 | `a | b` | a \| b | `cargo check` |", "logkeeper")
        self.assertEqual(row.text, "`cargo check`")

    def test_commit_range_and_blame_ignore_working_tree(self):
        with tempfile.TemporaryDirectory() as path:
            repo = Path(path)
            git(repo, "init", "-q")
            git(repo, "config", "user.name", "Fixture")
            git(repo, "config", "user.email", "fixture@example.invalid")
            git(repo, "config", "core.hooksPath", "/dev/null")
            ledger = repo / "VERIFY-DEBT.md"
            ledger.write_text("old\n", encoding="utf-8")
            git(repo, "add", ledger.name)
            git(repo, "commit", "-qm", "Base")
            base = revision(repo, "HEAD")
            ledger.write_text("old\nnew\n", encoding="utf-8")
            git(repo, "add", ledger.name)
            git(repo, "commit", "-qm", "Update", "-m", "Verify: first\nVerify: second\n continued")
            head = revision(repo, "HEAD")
            ledger.write_text("local only\n", encoding="utf-8")
            commit, = commits(repo, base, head)
            self.assertEqual((commit.sha, commit.parents, commit.subject), (head, (base,), "Update"))
            self.assertEqual(commit.trailers, ("first", "second continued"))
            self.assertEqual(ledger_attributions(repo, base, head), {2: head})

    def test_reads_verify_paragraphs_before_a_coauthor_trailer(self):
        body = (
            "```\nVerify: example only\n```\n\n"
            "Verify: terraform fmt -check and terraform validate in aws/terraform/rtdb-cluster;\n"
            "tftest; built: no\n\nCo-Authored-By: Codex\n"
        )
        self.assertEqual(verify_blocks(body), (
            "terraform fmt -check and terraform validate in aws/terraform/rtdb-cluster; tftest; built: no",
        ))
