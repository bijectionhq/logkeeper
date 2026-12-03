#!/usr/bin/env python3
"""Verify that history mutations break the named Lean theorems."""

import argparse
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


HERE = Path(__file__).resolve().parent
MERKLE = Path("Logkeeper/Attest/Merkle.lean")
CHAIN = Path("Logkeeper/Attest/Chain.lean")
ENTRY = Path("Logkeeper/Kernel/Entry.lean")


def check_control(lake, name, source, before, after, target, declaration, theorem):
    with tempfile.TemporaryDirectory(prefix="logkeeper-attest-control-") as directory:
        root = Path(directory)
        shutil.copytree(HERE / "Logkeeper", root / "Logkeeper")
        for file in ("lakefile.toml", "lake-manifest.json", "lean-toolchain", "Logkeeper.lean"):
            shutil.copyfile(HERE / file, root / file)

        mutation = root / source
        original = mutation.read_text(encoding="utf-8")
        if original.count(before) != 1:
            raise SystemExit(f"{name}: expected one mutation anchor in {source}")
        mutation.write_text(original.replace(before, after, 1), encoding="utf-8")

        lines = (root / target).read_text(encoding="utf-8").splitlines()
        start = next((index for index, line in enumerate(lines, 1)
                      if line.startswith(declaration)), None)
        if start is None:
            raise SystemExit(f"{name}: missing theorem {theorem} in {target}")
        stop = next((index for index, line in enumerate(lines[start:], start + 1)
                     if line.startswith(("/--", "end ", "theorem ", "def "))), len(lines) + 1)

        module = ".".join(target.with_suffix("").parts)
        result = subprocess.run(
            [lake, "build", module], cwd=root, text=True,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
        )
        diagnostics = re.findall(r"^error: (.+\.lean):(\d+):\d+:", result.stdout, re.MULTILINE)
        if result.returncode != 1 or not diagnostics or any(
            not path.endswith(target.as_posix()) or not start <= int(line) < stop
            for path, line in diagnostics
        ):
            raise SystemExit(f"{name}: expected a proof error in {theorem}\n{result.stdout}")
        print(f"{name} rejected at {theorem}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", default=str(Path.home() / ".elan/bin/lake"))
    args = parser.parse_args()
    check_control(
        args.lake, "NV15", MERKLE,
        "| .node left right => 1 :: encodeNode (left, right)",
        "| .node left right => 0 :: encodeNode (left, right)",
        MERKLE, "theorem mth_injective {hash : List UInt8 → Digest}", "Merkle.Encoded.mth_injective",
    )
    # Relax admission while keeping the theorem's required per-zone bound fixed.
    check_control(
        args.lake, "NA2/L2", ENTRY,
        "Distinct after ∧ DomainOK after g.params.f",
        "Distinct after ∧ DomainOK after (g.params.f + 1)",
        CHAIN, "theorem domains_verified ", "HV13 domains_verified",
    )


if __name__ == "__main__":
    main()
