#!/usr/bin/env python3
"""Self-tests for check_bindings.py on tiny generated checkouts.

    python3 -I verification/verus/test_check_bindings.py
"""

import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_bindings import check  # noqa: E402


RULES = """pub fn admits(writer: bool, fenced: bool) -> bool {
    writer && !fenced
}

pub fn fenced_after(fenced: bool, fence: bool) -> bool {
    fenced || fence
}

pub enum Verdict { Keep, Drop }
"""

LAWS = """use super::rules::{admits, fenced_after, Verdict};
use vstd::prelude::*;

verus! {
fn admits_law() {}
}
"""

PROOF = """mod laws;
#[path = "../../../src/rules.rs"]
mod rules;
"""


def area(controls=None):
    return {
        "flags": ["--crate-type=lib", "--verify-module", "rules", "--verify-module", "laws"],
        "min_verified_functions": 2,
        "controls": controls or {
            "append-after-fence": {
                "mutate": [{"file": "src/rules.rs", "find": "writer && !fenced", "replace": "writer"}],
                "expect": [{"file": "src/rules.rs", "function": "admits",
                            "category": "postcondition not satisfied"}],
                "min_verified_functions": 1,
            },
        },
    }


class CheckBindings(unittest.TestCase):
    def checkout(self, files=None, manifest=None, link=None):
        root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="check-bindings-")))
        files = {
            "src/rules.rs": RULES,
            "verification/verus/demo/proof.rs": PROOF,
            "verification/verus/demo/laws.rs": LAWS,
            "verification/verus/demo/area.json": json.dumps(manifest or area()),
            **(files or {}),
        }
        for name, text in files.items():
            if text is not None:
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text)
        for name, data in (link or {}).items():
            path = root / "verification/link/areas/demo" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(data if isinstance(data, str) else json.dumps(data))
        return check(root)

    def assertFails(self, errors, *fragments):
        self.assertTrue(errors, "expected a failure")
        text = "\n".join(errors)
        for fragment in fragments:
            self.assertIn(fragment, text)

    def test_clean(self):
        self.assertEqual(self.checkout(), [])

    def test_clean_link_registry(self):
        link = {
            "specs.json": {"types": {"src/rules.rs": ["Verdict"]}, "src/rules.rs": {"admits": "Demo.admits"}},
            "controls.json": [{"name": "c", "theorem": "link_admits", "file": "src/rules.rs",
                               "find": "writer && !fenced", "replace": "writer"}],
        }
        self.assertEqual(self.checkout(link=link), [])

    def test_missing_file(self):
        # A move of the shipped source leaves proof.rs's #[path] dangling.
        errors = self.checkout({"src/rules.rs": None})
        self.assertFails(errors, "module `rules` points at a missing file src/rules.rs",
                         "control append-after-fence: edit 1 on src/rules.rs: missing file src/rules.rs")

    def test_find_matches_zero_times(self):
        errors = self.checkout({"src/rules.rs": RULES.replace("writer && !fenced", "writer & !fenced")})
        self.assertFails(errors, "find text occurs 0 times, expected exactly once: 'writer && !fenced'")

    def test_find_matches_twice(self):
        errors = self.checkout({"src/rules.rs": RULES + "\n// writer && !fenced\n"})
        self.assertFails(errors, "find text occurs 2 times, expected exactly once")

    def test_missing_function(self):
        # A rename of the proved function breaks both the import and the expected diagnostic.
        errors = self.checkout({"src/rules.rs": RULES.replace("fn admits(", "fn admits_append(")})
        self.assertFails(errors,
                         "use super::rules: item `admits` is defined 0 times in src/rules.rs",
                         "expected diagnostic in src/rules.rs: fn `admits` is defined 0 times")

    def test_duplicate_function(self):
        errors = self.checkout({"src/rules.rs": RULES + "pub fn admits() {}\n"})
        self.assertFails(errors, "fn `admits` is defined 2 times")

    def test_commented_out_function_does_not_count(self):
        errors = self.checkout({"src/rules.rs": RULES.replace("pub fn admits(", "// pub fn admits(\npub fn other(")})
        self.assertFails(errors, "fn `admits` is defined 0 times")

    def test_unknown_verify_module(self):
        errors = self.checkout({"verification/verus/demo/proof.rs": PROOF.replace("mod rules;", "mod law;")})
        self.assertFails(errors, "--verify-module rules names no module",
                         "use super::rules: proof.rs declares no module `rules`")

    def test_missing_include(self):
        errors = self.checkout({"verification/verus/demo/proof.rs": PROOF + 'include!("gone.rs");\n'})
        self.assertFails(errors, 'include of "gone.rs" points at a missing file verification/verus/demo/gone.rs')

    def test_link_missing_function_and_file(self):
        link = {
            "specs.json": {"src/rules.rs": {"gone": "Demo.gone"}, "src/moved.rs": {"admits": "Demo.admits"}},
            "controls.json": [],
        }
        self.assertFails(self.checkout(link=link),
                         "specs.json: fn `gone` is not defined in src/rules.rs",
                         "missing file src/moved.rs")


if __name__ == "__main__":
    unittest.main(verbosity=2)
