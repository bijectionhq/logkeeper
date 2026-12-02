#!/usr/bin/env python3
"""Replay golden or exported Logkeeper contract histories through the Lean oracle."""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

LEAN = Path(__file__).resolve().parent
GOLDEN = LEAN.parent / "contract" / "golden"


def inputs(args):
    if args.golden:
        for directory, expected in (("good", True), ("bad", False)):
            paths = sorted((GOLDEN / directory).glob("*.jsonl"))
            if not paths:
                raise ValueError(f"no {directory} histories in {GOLDEN}")
            yield from ((path, expected) for path in paths)
    else:
        paths = args.histories
        if not paths and (export := os.environ.get("LOGKEEPER_CONTRACT_HISTORIES")):
            paths = [Path(export)]
        if not paths:
            raise ValueError("pass JSONL paths or set LOGKEEPER_CONTRACT_HISTORIES")
        yield from ((path, None) for path in paths)


def cases(args):
    for path, golden in inputs(args):
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if not line.strip():
                continue
            label = f"{path}:{number}"
            try:
                payload = json.loads(line)
            except ValueError as exc:
                raise ValueError(f"{label}: {exc}") from exc
            if not isinstance(payload, dict):
                raise ValueError(f"{label}: expected a JSON object")
            verdict = payload.get("verdict", golden)
            if type(verdict) is not bool:
                raise ValueError(f"{label}: missing Boolean verdict")
            if golden is not None and verdict != golden:
                raise ValueError(f"{label}: verdict disagrees with the golden directory")
            yield label, line, verdict


def oracle(args):
    if args.checker:
        return [str(args.checker.resolve())]
    lake = shutil.which("lake") or Path.home() / ".elan" / "bin" / "lake"
    # The lane gate builds Logkeeper.Contract immediately before replay. Run
    # the same executable source through Lean using those proof artifacts.
    source = LEAN / "Logkeeper" / "Contract"
    compiled = LEAN / ".lake" / "build" / "lib" / "lean" / "Logkeeper" / "Contract" / "Check.olean"
    inputs = [source / f"{module}.lean" for module in ("Types", "Spec", "History", "Check")]
    if not compiled.is_file() or compiled.stat().st_mtime < max(file.stat().st_mtime for file in inputs):
        wave = Path.home() / "code" / "lk-kernel-wave" / "heavy.sh"
        build = [str(lake), "build", "Logkeeper.Contract.Check"]
        if wave.is_file():
            build.insert(0, str(wave))
        subprocess.run(build, cwd=LEAN, check=True, stdout=sys.stderr)
    return [str(lake), "env", "lean", "--run", "contract_check.lean"]


def control_cases():
    source = GOLDEN.parent / "controls.py"
    spec = importlib.util.spec_from_file_location("contract_controls", source)
    controls = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(controls)
    return list(controls.control_cases())


def replay(checker, cases, name):
    run = subprocess.run(
        checker,
        cwd=LEAN,
        input="".join(line + "\n" for _, line, _ in cases),
        text=True,
        stdout=subprocess.PIPE,
        check=False,
    )
    output = run.stdout.splitlines()
    if len(output) != len(cases):
        raise ValueError(f"{name} returned {len(output)} verdicts for {len(cases)} histories")
    failures = 0
    for (label, line, expected), row in zip(cases, output, strict=True):
        actual = json.loads(row)
        if actual != {"accepted": expected}:
            print(f"{label}: {name} expected {expected}, returned {row}\n{line}", file=sys.stderr)
            failures += 1
    if failures or run.returncode:
        return False
    accepted = sum(verdict for _, _, verdict in cases)
    print(f"{name} matched {len(cases)} histories ({accepted} accepted, {len(cases) - accepted} rejected)")
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--golden", action="store_true", help="replay checked-in good and bad histories")
    mode.add_argument("--controls", action="store_true", help="replay paired single-row mutation controls")
    parser.add_argument("--checker", type=Path, help="use a prebuilt Lean oracle")
    parser.add_argument(
        "--rust-checker", type=Path, default=os.environ.get("LOGKEEPER_CONTRACT_RUST_CHECKER"),
        help="also check with this Rust JSONL oracle",
    )
    parser.add_argument("histories", nargs="*", type=Path, help="JSONL exports containing Rust verdicts")
    args = parser.parse_args()
    if (args.golden or args.controls) and args.histories:
        parser.error("explicit history paths are for differential replay")
    try:
        replays = control_cases() if args.controls else list(cases(args))
        if not replays:
            raise ValueError("no histories to replay")
        lean_ok = replay(oracle(args), replays, "Lean")
        rust_ok = (
            replay([str(args.rust_checker.resolve())], replays, "Rust")
            if args.rust_checker else True
        )
        return 0 if lean_ok and rust_ok else 1
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        print(exc, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
