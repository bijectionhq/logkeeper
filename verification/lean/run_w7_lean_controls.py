#!/usr/bin/env python3
"""Require the W7 Lean proofs to reject the mutations from D.5."""

import argparse
from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parent
STAMP = Path("Logkeeper/Time/Stamp.lean")
KEEPER = Path("Logkeeper/Kernel/Keeper.lean")
RESTORE = Path("Logkeeper/Liveness/Restore.lean")


@dataclass(frozen=True)
class Control:
    name: str
    source: Path
    before: str
    after: str
    proof: Path
    theorem: str


CONTROLS = (
    Control("NT1/f-stamps", STAMP, "f + 1 ≤ members.length", "f ≤ members.length",
            STAMP, "stamp_bound_sound"),
    Control("NT1/duplicate-keeper", STAMP, "(members.map Prod.fst).Nodup ∧ ",
            "True ∧ ", STAMP, "stamp_bound_sound"),
    Control("NK10", KEEPER, "if ¬joinAdmits ctx.class then reply life .unauthorized else",
            "if ctx.class = .repairer ∨ ¬joinAdmits ctx.class then reply life .unauthorized else",
            RESTORE, "fresh_spare_admits_custody"),
    Control("NK13", KEEPER, "  promised = none ∨ promised = some b ∨\n    match b.tenure, guard with",
            "  promised = some b ∨\n    match b.tenure, guard with",
            RESTORE, "fresh_spare_admits_custody"),
)


def theorem_lines(source, name):
    lines = source.splitlines()
    start = next(index for index, line in enumerate(lines, 1)
                 if line.startswith(f"theorem {name} "))
    end = next((index for index, line in enumerate(lines[start:], start + 1)
                if line and not line[0].isspace()), len(lines) + 1)
    return range(start, end)


def shadow_module(sandbox, lean_path, source):
    build = next(path for path in lean_path if (path / source.with_suffix(".olean")).is_file())
    package = source.parts[0]

    def omit_mutated_artifacts(directory, names):
        if Path(directory) == build / source.parent:
            return [name for name in names if name.startswith(f"{source.stem}.")]
        return []

    # Lean resolves each package from one search-path entry. Link the other
    # artifacts from the baseline so imports still find the whole package.
    shutil.copytree(build / package, sandbox / package, copy_function=os.symlink,
                    ignore=omit_mutated_artifacts, dirs_exist_ok=True)


def run_control(lake, lean_path, control):
    source = (ROOT / control.source).read_text(encoding="utf-8")
    if source.count(control.before) != 1:
        raise ValueError(f"{control.name}: expected one mutation site in {control.source}")

    with tempfile.TemporaryDirectory(prefix="w7-lean-control-") as directory:
        sandbox = Path(directory)
        mutated = sandbox / control.source
        mutated.parent.mkdir(parents=True)
        mutated.write_text(source.replace(control.before, control.after, 1), encoding="utf-8")
        command = [lake, "env"]
        proof = sandbox / control.proof
        if proof != mutated:
            shadow_module(sandbox, lean_path, control.source)
            search = os.pathsep.join(map(str, (sandbox, *lean_path)))
            command += ["env", f"LEAN_PATH={search}"]
        command += ["lean", f"--root={sandbox}"]
        if proof != mutated:
            subprocess.run([*command, "-o", str(mutated.with_suffix(".olean")), str(mutated)],
                           cwd=ROOT, check=True)
            proof.parent.mkdir(parents=True, exist_ok=True)
            proof.write_bytes((ROOT / control.proof).read_bytes())

        result = subprocess.run([*command, str(proof)], cwd=ROOT, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        named = theorem_lines(proof.read_text(encoding="utf-8"), control.theorem)
        first_error = re.search(r"^(.+):(\d+):\d+: error\b", result.stdout, re.MULTILINE)
        if (result.returncode != 1 or first_error is None
                or Path(first_error[1]).resolve() != proof.resolve()
                or int(first_error[2]) not in named):
            raise ValueError(f"{control.name}: expected the first Lean error in {control.theorem}\n"
                             f"{result.stdout}")
        print(f"{control.name}: rejected at {control.theorem}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", default=str(Path.home() / ".elan/bin/lake"))
    args = parser.parse_args()
    try:
        subprocess.run([args.lake, "build", "Logkeeper.Liveness.Restore", "Logkeeper.Time.Stamp"],
                       cwd=ROOT, check=True)
        search = subprocess.check_output([args.lake, "env", "printenv", "LEAN_PATH"],
                                         cwd=ROOT, text=True).strip()
        lean_path = tuple(Path(path) for path in search.split(os.pathsep))
        for control in CONTROLS:
            run_control(args.lake, lean_path, control)
    except (OSError, subprocess.CalledProcessError, StopIteration, ValueError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
