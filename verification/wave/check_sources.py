#!/usr/bin/env python3
"""Check the source restrictions in kernel README D.2 and G.4a."""

import argparse
from collections import Counter
from pathlib import Path
import re
import subprocess

from gates import LEAN, NO_FIXED_QUORUM, ROOT, WORD_START


KEEPER = ROOT / "src/stream/keeper"
REPAIR_PASS = ROOT / "src/stream/repair/pass.rs"
LAUNCH = "5eb283e80cf22c00eff5db01e2a5175368c92bfd"
FUNCTION = re.compile(r"^\s*(?:(?:pub(?:\([^)]*\))?|async|const|unsafe)\s+)*fn\s+(\w+)")


def enforce(matches):
    if matches:
        raise SystemExit("\n".join(matches))


def durability_sends():
    matches = []
    for file in ("engine.rs", "gate.rs", "plan.rs"):
        function = None
        for number, line in enumerate((KEEPER / file).read_text().splitlines(), 1):
            if declaration := FUNCTION.match(line):
                function = declaration[1]
            if re.search(r"\b(done|reply)\.send\s*\(", line):
                if function not in {"execute", "run_plan"}:
                    matches.append(f"{file}:{number}:{line}")
    enforce(matches)


def repair_size():
    count = sum(bool(line.strip()) and not line.lstrip().startswith("//")
                for line in REPAIR_PASS.read_text().splitlines())
    print(f"{REPAIR_PASS.relative_to(ROOT)}: {count} nonblank, non-comment lines (maximum 300)")
    if count > 300:
        raise SystemExit(1)


def grep(pattern, paths, revision=None):
    args = ("git", "grep", "-E", pattern, *((revision,) if revision else ()), "--", *paths)
    result = subprocess.run(args, cwd=ROOT, text=True, stdout=subprocess.PIPE, check=False)
    if result.returncode not in (0, 1):
        raise SystemExit(result.returncode)
    prefix = f"{revision}:" if revision else ""
    return Counter(line.removeprefix(prefix) for line in result.stdout.splitlines())


def switch_quorums():
    # S leaves legacy code alongside the new path. Reject each fixed-size
    # expression introduced since launch. R checks the whole source tree.
    paths = ("src", "history", "contract", f"{LEAN}/Logkeeper/Kernel")
    enforce(list((grep(NO_FIXED_QUORUM, paths) - grep(NO_FIXED_QUORUM, paths, LAUNCH)).elements()))


def history_shells():
    files = ("src/stream/writer/history.rs", "src/stream/writer/certify.rs", "src/stream/writer/authority.rs",
             "src/stream/writer/verify.rs")
    pattern = rf"{WORD_START}(ed25519|ed25519_dalek|merkle)::|{WORD_START}(signature|key)\.verify[[:space:]]*\("
    enforce(list((grep(pattern, files) - grep(pattern, files, LAUNCH)).elements()))


def contract_shells():
    files = ("contract/src/reference.rs", "contract/src/file.rs", "contract/src/next")
    pattern = rf"{WORD_START}fn[[:space:]]+(decide|permits|effects|arg_ok|holds|decide_(seal|put|trim|end|create))[[:space:]]*\("
    enforce(list((grep(pattern, files) - grep(pattern, files, LAUNCH)).elements()))


CHECKS = {
    "durability-sends": durability_sends, "repair-size": repair_size, "switch-quorums": switch_quorums,
    "history-shells": history_shells, "contract-shells": contract_shells,
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("check", choices=CHECKS)
    CHECKS[parser.parse_args().check]()


if __name__ == "__main__":
    main()
