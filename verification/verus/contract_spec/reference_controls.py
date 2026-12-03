#!/usr/bin/env python3
"""Run the same six production mutations against the in-memory reference suite."""

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile


AREA = Path(__file__).resolve().parent
ROOT = AREA.parents[2]
HEAVY = Path.home() / "code" / "lk-kernel-wave" / "heavy.sh"
SLOT = "LOGKEEPER_CONTRACT_REFERENCE_SLOT"
TEST = "conformance::next::tests::memory_reference_next_conforms"
REFERENCE_CONTROLS = (
    "R1-strict-seal-order",
    "R2-retry-ignores-epoch",
    "R3-lone-record-uses-batch-limit",
    "R4-trim-ignores-head",
    "R5-append-ignores-end",
    "R6-refused-mutation-commits",
)


def main():
    config = json.loads((AREA / "area.json").read_text())
    archive = subprocess.check_output(["git", "archive", "HEAD"], cwd=ROOT)
    env = os.environ.copy()
    env.pop("LOGKEEPER_CONTRACT_HISTORIES", None)
    target_base = Path(env.get("CARGO_TARGET_DIR") or tempfile.gettempdir())
    target_base.mkdir(parents=True, exist_ok=True)
    # A separate fingerprint directory prevents Cargo from reusing a test
    # binary built by a concurrent checkout of the unmutated workspace.
    with (
        tempfile.TemporaryDirectory(prefix="contract-source-controls-") as directory,
        tempfile.TemporaryDirectory(prefix="contract-control-target-", dir=target_base) as target,
    ):
        env["CARGO_TARGET_DIR"] = target
        command = ["cargo", "test", "--locked", "-p", "journal-contract", "--all-features",
                   "--", TEST, "--exact"]
        root = Path(directory)
        with tarfile.open(fileobj=io.BytesIO(archive)) as files:
            files.extractall(root, filter="data")
        for name in REFERENCE_CONTROLS:
            control = config["controls"][name]
            originals = {}
            try:
                for mutation in control["mutate"]:
                    path = root / mutation["file"]
                    source = path.read_text()
                    old, new = mutation["find"], mutation["replace"]
                    if source.count(old) != 1:
                        raise ValueError(f"{name}: production mutation did not match exactly once")
                    originals.setdefault(path, source)
                    path.write_text(source.replace(old, new, 1))
                output = subprocess.run(command, cwd=root, env=env, text=True, stdout=subprocess.PIPE,
                                        stderr=subprocess.STDOUT, check=False)
                if (output.returncode != 101 or "Compiling journal-contract" not in output.stdout or
                        f"test {TEST} ... FAILED" not in output.stdout):
                    raise RuntimeError(f"{name}: expected the named conformance failure\n{output.stdout}")
                print(f"{name}: rejected by {TEST}", flush=True)
            finally:
                for path, source in originals.items():
                    path.write_text(source)


if __name__ == "__main__":
    # Keep one wave slot for the six small mutations and their shared build.
    if HEAVY.is_file() and os.environ.get(SLOT) != "1":
        os.execv(HEAVY, [str(HEAVY), "env", f"{SLOT}=1", sys.executable, __file__])
    main()
