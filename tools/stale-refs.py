#!/usr/bin/env python3
"""Find references to removed Logkeeper modules in source and documentation."""

import re
import subprocess
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
RETIRED_PATH = re.compile(
    r"\b(?:logkeeper::stream::|logkeeper_contract::next::|"
    r"(?:src/stream|contract/src/next)/)[A-Za-z_][A-Za-z_0-9/]*"
)


def main():
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "*.md", "*.rs"], cwd=ROOT, text=True
    ).split("\0")
    hits = 0
    for path in sorted(set(tracked) - {""}):
        file = ROOT / path
        if not file.is_file():
            continue
        for line, text in enumerate(file.read_text(encoding="utf-8").splitlines(), 1):
            if RETIRED_PATH.search(text):
                print(f"{path}:{line}: {text.strip()}")
                hits += 1
    print(f"stale refs: {hits} retired module references")
    return int(hits != 0)


if __name__ == "__main__":
    raise SystemExit(main())
