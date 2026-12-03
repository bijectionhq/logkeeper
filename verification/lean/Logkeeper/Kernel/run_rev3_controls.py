#!/usr/bin/env python3
"""Reject SPEC revision 3 protocol mutations at the Lean theorem that depends on each."""

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import subprocess
import tempfile


KERNEL = Path(__file__).resolve().parent
REV3 = KERNEL / "Rev3"
LEAN = KERNEL.parents[1]
MODULES = ("Entry", "Keeper", "System", "VirtualLog", "ReadBridge")


@dataclass(frozen=True)
class Control:
    ident: str
    law: str
    source: str
    before: str
    after: str
    rejection: str
    occurrence: int = 0


CONTROLS = (
    Control(
        "R3_CLAIM_QUIET",
        "P1/L1",
        "Keeper",
        "else if ¬quietAdmits s.promised b rel ctx.caller.node ctx.idleMs s.params.quietMs then",
        "else if False then",
        "promise_admits_iff",
    ),
    Control(
        "R3_CLAIM_RELEASE",
        "OD-SP5",
        "Keeper",
        "| some (some to) => to = node",
        "| some (some _) => True",
        "released_for_other_refused",
    ),
    Control(
        "R3_Q_CELL",
        "P1/R-BREAK-4",
        "Keeper",
        "else if g.params.quietMs < ctx.qCellMs then reply life (.quietFloor ctx.qCellMs)",
        "else if False then reply life (.quietFloor ctx.qCellMs)",
        "join_enforces_q_cell",
    ),
    Control(
        "R3_FLOOR_ADMITS",
        "L1/FloorAdmits",
        "Keeper",
        "def floorAdmits (g : Genesis) (b : Ballot) : Prop :=\n  g.epochFloor ≤ b.epoch",
        "def floorAdmits (_ : Genesis) (_ : Ballot) : Prop :=\n  True",
        "promise_enforces_epoch_floor",
    ),
    Control(
        "R3_CUSTODY_SCOPE",
        "OD-SP11",
        "Entry",
        "next.config = p.config ∧ (p.tenure = some .custody → scopesKept p.genesis next)",
        "next.config = p.config ∧ True",
        "custody_extend_preserves_scopes",
    ),
    Control(
        "R3_CUSTODY_DATA",
        "OD-SP11",
        "Entry",
        "p.terminal = none ∧ p.released = false ∧ p.tenure ≠ some .custody",
        "p.terminal = none ∧ p.released = false ∧ True",
        "custody_no_record",
    ),
    Control(
        "R3_RELEASE_IRREVOCABLE",
        "OD-SP5/T9",
        "Entry",
        "p.epoch = some epoch ∧ p.terminal = none ∧ p.released = false",
        "p.epoch = some epoch ∧ p.terminal = none ∧ True",
        "no_entry_after_release",
    ),
    Control(
        "R3_EXTEND_FORK",
        "SPEC-5.7",
        "Entry",
        "next.fork = g.fork ∧",
        "True ∧",
        "extendHop_properties",
    ),
    Control(
        "R3_MOVER_FLOOR",
        "I4/CONTRACT-4",
        "Entry",
        "| some prev => b.epoch = prev.epochFloor ∧ inScope caller prev.writerScope",
        "| some prev => True ∧ inScope caller prev.writerScope",
        "mover_confined_to_epoch_floor",
    ),
    Control(
        "R3_READ_FLOOR",
        "T3/38324253",
        "ReadBridge",
        "if page.floor ≤ supportedFloor then .ok page else .unavailable",
        "if True then .ok page else .unavailable",
        "rev3_read_admitted",
    ),
    Control(
        "R3_FORGET_UNARCHIVED",
        "T5/EA3'",
        "Keeper",
        "s.genesis.base ≤ through ∧ through < s.floor ∧ through ≤ facts.archived",
        "s.genesis.base ≤ through ∧ through < s.floor ∧ True",
        "forget_leaves_requires_archive_t5",
    ),
    Control(
        "R3_MASKING_QUORUM",
        "CONTRACT-5a",
        "System",
        "min reportedHead (samples.foldl max 0)",
        "min reportedHead 0",
        "quorum_last_masking_sound",
    ),
)

DECLARATION = re.compile(
    r"^(?:(?:private|protected) )?(?:theorem|def|abbrev|structure|inductive)\s+(\S+)"
)


def mutate(source, control):
    matches = tuple(re.finditer(re.escape(control.before), source))
    if not matches or (not control.occurrence and len(matches) != 1):
        raise SystemExit(
            f"{control.ident}: expected exactly one matching source fragment (found {len(matches)})"
        )
    index = max(0, control.occurrence - 1)
    if index >= len(matches):
        raise SystemExit(f"{control.ident}: requested source occurrence is missing")
    match = matches[index]
    return source[: match.start()] + control.after + source[match.end() :]


def program(sources, control=None):
    text = [
        "import Logkeeper.Kernel.Entry",
        "import Logkeeper.Kernel.Quorum",
        "import Logkeeper.Kernel.Keeper",
    ]
    origins = [("", ""), ("", ""), ("", "")]
    for module, raw in sources.items():
        name = ""
        if control is not None and module == control.source:
            raw = mutate(raw, control)
        for line in raw.splitlines():
            if line.startswith("import "):
                continue
            if declaration := DECLARATION.match(line):
                name = declaration[1]
            text.append(line)
            origins.append((module, name))
    return "\n".join(text) + "\n", origins


def errors(lake, path, source):
    path.write_text(source)
    checked = subprocess.run(
        (str(lake), "env", "lean", "--json", str(path)),
        cwd=LEAN,
        text=True,
        capture_output=True,
        timeout=120,
        check=False,
    )
    diagnostics = []
    for line in checked.stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("severity") == "error":
            diagnostics.append((event["pos"]["line"], event["data"]))
    if checked.returncode and not diagnostics:
        raise SystemExit(
            f"Lean failed before elaboration:\n{checked.stdout}{checked.stderr}"
        )
    return diagnostics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", type=Path, default=Path.home() / ".elan/bin/lake")
    parser.add_argument(
        "--control", action="append", choices=[control.ident for control in CONTROLS]
    )
    args = parser.parse_args()
    sources = {module: (REV3 / f"{module}.lean").read_text() for module in MODULES}
    with tempfile.TemporaryDirectory(prefix="logkeeper-rev3-controls.") as scratch:
        file = Path(scratch) / "Rev3Controls.lean"
        baseline, _ = program(sources)
        if diagnostics := errors(args.lake, file, baseline):
            raise SystemExit(f"baseline failed:\n{diagnostics}")
        for control in CONTROLS:
            if args.control and control.ident not in args.control:
                continue
            source, origins = program(sources, control)
            diagnostics = errors(args.lake, file, source)
            for line, _ in diagnostics:
                if origins[line - 1][1] == control.rejection:
                    print(
                        f"{control.ident} rejected at {control.law} ({control.rejection})",
                        flush=True,
                    )
                    break
            else:
                found = [(origins[line - 1], data) for line, data in diagnostics]
                raise SystemExit(
                    f"{control.ident}: expected failure at {control.rejection}; got {found}"
                )


if __name__ == "__main__":
    main()
