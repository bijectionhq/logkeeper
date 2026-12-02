#!/usr/bin/env python3
"""Check outcome refinement and that spec mutations break the named proofs."""

from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

LEAN = Path(__file__).resolve().parents[2]
MODULES = Path("Logkeeper") / "Contract"


@dataclass(frozen=True)
class Control:
    module: str
    original: str
    mutation: str
    prerequisites: tuple[str, ...]
    proof: str
    declaration: str


CONTROLS = {
    "NC.L1": Control(
        "Spec", "epoch = current ∧ sameHolder = false",
        "epoch = current ∧ sameHolder = true ∧ sameHolder = false",
        ("Types", "Spec"), "Laws", "@[simp] theorem sealRefuses_holder",
    ),
    "NC.L2": Control(
        "Spec", "(head + 1 < position ∨ position = 0)", "(head < head ∨ position = 0)",
        ("Types", "Spec"), "Laws", "theorem recordRefusals_bounds",
    ),
    "NC.L3": Control(
        "Spec", "floor := Scalar.floorAfterTrim live.floor through", "floor := through + 1",
        ("Types", "Spec"), "Laws", "theorem trim_success",
    ),
    "NC.L4": Control("Spec", "(s.ended.toList.map (fun size => .exact (.ended size))) ++",
                     "([] : List Refusal) ++", ("Types", "Spec"), "Laws", "theorem put_facts"),
    "NC.L5": Control("Spec", "(old ≠ r)", "(old.2 ≠ r.2)",
                     ("Types", "Spec"), "Laws", "theorem put_facts"),
    "NC.L6": Control(
        "Spec", "1 < count ∧ maxBatchBytes < total", "maxBatchBytes < total",
        ("Types", "Spec", "Laws", "History", "Check", "Guarantees", "Refinement"),
        "Witness", "-- A lone record can exceed the batch byte limit.",
    ),
    "NC.L7": Control("Spec", "| .live l => shadowBounds l v.head v.floor v.ended &&",
                     "| .live l => true &&", ("Types", "Spec"), "Laws", "theorem views_sound"),
    "NC.L8": Control(
        "History", "if call.result.unknown then\n      if Spec.argOk",
        "if call.result.unknown || (match call.result with | .err (.fenced ..) => true | _ => false) then\n      if Spec.argOk",
        ("Types", "Spec", "Laws", "History"), "Guarantees", "theorem definitely_refused_atom",
    ),
}


def lean(root, module, *, save):
    source = MODULES / (module + ".lean")
    absolute = shutil.which("lean") or Path.home() / ".elan" / "bin" / "lean"
    command = [str(absolute), "-DwarningAsError=true"]
    if save:
        command += ["-o", str(source.with_suffix(".olean"))]
    return subprocess.run(
        [*command, str(source)], cwd=root, env={**os.environ, "LEAN_PATH": str(root)},
        text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
    )


def proof_line_range(text, prefix):
    lines = text.splitlines()
    start = next(index for index, line in enumerate(lines, 1) if line.startswith(prefix))
    if prefix.startswith("--"):
        return range(start + 1, start + 3)
    stop = next(
        (index for index, line in enumerate(lines[start:], start + 1)
         if re.match(r"^(?:@\[[^]]+\] )?(?:(?:private )?(?:theorem|def|structure|inductive) |end )", line)),
        len(lines) + 1,
    )
    return range(start, stop)


def run_control(name, case):
    with tempfile.TemporaryDirectory(prefix="logkeeper-contract-control-") as directory:
        root = Path(directory)
        shutil.copytree(LEAN / MODULES, root / MODULES)
        shutil.copyfile(LEAN / "lean-toolchain", root / "lean-toolchain")
        file = root / MODULES / (case.module + ".lean")
        original = file.read_text()
        if original.count(case.original) != 1:
            raise ValueError(f"{name}: expected one mutation anchor in {case.module}")
        file.write_text(original.replace(case.original, case.mutation, 1))
        for prerequisite in case.prerequisites:
            outcome = lean(root, prerequisite, save=True)
            if outcome.returncode:
                raise ValueError(f"{name}: unexpected failure in {prerequisite}\n{outcome.stdout}")
        outcome = lean(root, case.proof, save=False)
        source = MODULES / (case.proof + ".lean")
        named_lines = proof_line_range((root / source).read_text(), case.declaration)
        error_lines = [int(line) for line in re.findall(
            rf"^{re.escape(str(source))}:(\d+):\d+: error", outcome.stdout, flags=re.MULTILINE
        )]
        if outcome.returncode == 0 or not any(line in named_lines for line in error_lines):
            raise ValueError(f"{name}: expected a failure in {case.declaration}\n{outcome.stdout}")
        print(f"{name} rejected at {case.declaration}")


def main():
    try:
        lake = os.environ.get("LAKE") or shutil.which("lake") or Path.home() / ".elan/bin/lake"
        subprocess.run(
            [str(lake), "env", "lean", "../contract/OutcomeClassify.lean"], cwd=LEAN, check=True,
        )
        for name, case in CONTROLS.items():
            run_control(name, case)
    except (OSError, ValueError, StopIteration, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
