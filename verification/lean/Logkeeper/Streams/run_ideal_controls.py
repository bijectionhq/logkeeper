#!/usr/bin/env python3
"""Check that the IDEAL projection proof rejects cross-database replay."""

import argparse
from pathlib import Path
import re
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", default=str(Path.home() / ".elan/bin/lake"))
    args = parser.parse_args()

    module = Path(__file__).resolve().with_name("Ideal.lean")
    source = module.read_text(encoding="utf-8")
    update = "  upd state entry.database entry.after\n"
    if source.count(update) != 1:
        raise SystemExit("expected one replay update")

    proof_start = source[:source.index("theorem Entry.apply_other")].count("\n") + 1
    proof_end = source[:source.index("def replay")].count("\n") + 1
    with tempfile.TemporaryDirectory(prefix="logkeeper-streams-control-") as temporary:
        control = Path(temporary) / "CrossDatabase.lean"
        leak = "  fun _ => upd state entry.database entry.after entry.database\n"
        control.write_text(source.replace(update, leak), encoding="utf-8")
        result = subprocess.run(
            [args.lake, "env", "lean", str(control)],
            cwd=module.parents[2],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            check=False,
        )

    errors = re.findall(r"CrossDatabase\.lean:(\d+):\d+: error:", result.stdout)
    if result.returncode == 0 or not any(proof_start <= int(line) < proof_end for line in errors):
        raise SystemExit(f"expected the leakage control to fail at Entry.apply_other\n{result.stdout}")
    print("Cross-database replay rejected at Entry.apply_other")


if __name__ == "__main__":
    main()
