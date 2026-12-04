#!/usr/bin/env python3
"""Check the built Lean package for nonstandard axioms and boundary imports."""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


HERE = Path(__file__).resolve().parent
PROOF_KEYWORD = re.compile(r"\b(?:admit|axiom|sorry|sorryAx)\b")

LEAN_AUDIT = """
open Lean Elab Command

private def auditImports (path : String) : CommandElabM (Array String) := do
  let input ← IO.FS.readFile path
  let (header, _, messages) ← Parser.parseHeader (Parser.mkInputContext input path)
  if messages.hasErrors then
    throwError "could not parse imports in {path}"
  return (HeaderSyntax.imports header (includeInit := false)).map (·.module.toString)

private def auditDeclarations (modules : Array String) : CommandElabM Nat := do
  let env := (← getEnv).setExporting false
  let allowed := [``propext, ``Classical.choice, ``Quot.sound]
  let mut count := 0
  for (name, info) in env.constants.toList do
    let some idx := env.getModuleIdxFor? name | continue
    let mod := env.header.moduleNames[idx.toNat]!
    unless modules.contains mod.toString do continue
    if let .axiomInfo _ := info then
      logError m!"{mod}: axiom declaration {name}"
    else
      let unexpected := (← collectAxioms name).filter (!allowed.contains ·)
      unless unexpected.isEmpty do
        logError m!"{mod}: {name} depends on {unexpected}"
    if let .thmInfo _ := info then
      count := count + 1
  return count
"""

LEAN_SOURCE_AUDIT = """import Lean
open Lean Elab

private partial def proofTokens : Syntax → Array (Syntax × String)
  | stx@(.atom _ token) => if ["admit", "axiom", "sorry"].contains token then #[(stx, token)] else #[]
  | stx@(.ident _ _ (.str _ "sorryAx") _) => #[(stx, "sorryAx")]
  | .node _ _ args => args.flatMap proofTokens
  | _ => #[]

unsafe def main (args : List String) : IO UInt32 := do
  let [path] := args | throw (IO.userError "expected one Lean source path")
  initSearchPath (← findSysroot)
  enableInitializersExecution
  let input ← IO.FS.readFile path
  let ctx := Parser.mkInputContext input path
  let (header, parserState, messages) ← Parser.parseHeader ctx
  let mod ← moduleNameOfFileName path (some ".")
  let (env, messages) ← processHeader header {} messages ctx (mainModule := mod)
  let state ← IO.processCommands ctx parserState (Command.mkState env messages {})
  let mut failed := false
  for (stx, token) in state.commands.flatMap proofTokens do
    let pos := ctx.fileMap.toPosition (stx.getPos?.getD 0)
    IO.eprintln s!"{path}:{pos.line}:{pos.column + 1}: prohibited Lean token {token}"
    failed := true
  for message in state.commandState.messages.toList do
    if message.severity == .error then
      IO.eprintln (← message.toString)
      failed := true
  return if failed then 1 else 0
"""


def under(name, branch):
    return name == branch or name.startswith(branch + ".")


def import_violations(imports):
    # The section 0 model is self-contained: it imports only the Lean core and itself.
    for module, dependencies in imports.items():
        if under(module, "Logkeeper.Ideal"):
            for dependency in dependencies:
                if under(dependency, "Logkeeper") and not under(dependency, "Logkeeper.Ideal"):
                    yield f"Ideal boundary violation: {module} → {dependency}"


def audit_built_modules(lake, modules, sources_to_parse):
    lines = ["import Lean", *(f"import {name}" for name in modules), LEAN_AUDIT,
             "run_cmd do", "  let sources : Array (String × String) := #["]
    sources = (f"    ({json.dumps(name)}, {json.dumps(path.as_posix(), ensure_ascii=False)})"
               for name, path in modules.items())
    lines.extend([",\n".join(sources), "  ]", "  for (name, path) in sources do",
                  "    let deps ← auditImports path",
                  "    IO.println (Json.compress (toJson (name, deps)))",
                  "  IO.println (← auditDeclarations (sources.map Prod.fst))"])

    with tempfile.TemporaryDirectory(prefix="logkeeper-axioms-") as temp:
        if sources_to_parse:
            source_script = Path(temp) / "SourceAudit.lean"
            source_script.write_text(LEAN_SOURCE_AUDIT, encoding="utf-8")
            for path in sources_to_parse:
                subprocess.run([lake, "env", "lean", "--run", source_script, path], cwd=HERE, check=True)
        script = Path(temp) / "Audit.lean"
        script.write_text("\n".join(lines) + "\n", encoding="utf-8")
        result = subprocess.run([lake, "env", "lean", script], cwd=HERE,
                                capture_output=True, text=True, check=False)
    if result.returncode:
        raise SystemExit(result.stdout + result.stderr)
    *rows, total = result.stdout.splitlines()
    return dict(json.loads(row) for row in rows), int(total)


def check_ideal_import_control(lake):
    with tempfile.TemporaryDirectory(prefix="logkeeper-axioms-nx1-") as directory:
        root = Path(directory)
        for file in ("lakefile.toml", "lake-manifest.json", "lean-toolchain", "audit_axioms.py"):
            shutil.copyfile(HERE / file, root / file)
        # A stand-in for a module outside the model that an Ideal module must not import.
        ideal = root / "Logkeeper/Ideal"
        ideal.mkdir(parents=True)
        (root / "Logkeeper/Outside.lean").write_text("def controlOutside : Nat := 0\n", encoding="utf-8")
        (root / "Logkeeper.lean").write_text("import Logkeeper.Outside\n", encoding="utf-8")
        (ideal / "NX1.lean").write_text("import Logkeeper.Outside\n", encoding="utf-8")

        subprocess.run([lake, "build"], cwd=root, check=True)
        result = subprocess.run(
            [sys.executable, "audit_axioms.py", "--lake", lake], cwd=root,
            text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
        )
        expected = "Ideal boundary violation: Logkeeper.Ideal.NX1 → Logkeeper.Outside"
        if result.returncode != 1 or result.stdout.strip() != expected:
            raise SystemExit(f"NX1: expected {expected}\n{result.stdout}")
        print(f"NX1 rejected by audit_axioms.py: {expected}")


def check_cold_terminal_control(lake):
    with tempfile.TemporaryDirectory(prefix="logkeeper-cold-terminal-") as directory:
        root = Path(directory)
        for file in ("lakefile.toml", "lake-manifest.json", "lean-toolchain", "Logkeeper.lean"):
            shutil.copyfile(HERE / file, root / file)
        shutil.copytree(HERE / "Logkeeper", root / "Logkeeper")

        model = root / "Logkeeper/Ideal/System.lean"
        source = model.read_text(encoding="utf-8")
        guard = "  | .done expectedEnd => expectedEnd = through\n"
        if source.count(guard) != 1:
            raise SystemExit("expected one exact-end guard for a cold terminal seal")
        model.write_text(source.replace(guard, "  | .done _ => True\n"), encoding="utf-8")

        proof = (root / "Logkeeper/Ideal/Term.lean").read_text(encoding="utf-8")
        check = "      have hexact : expectedEnd = through := hnext\n"
        if proof.count(check) != 1:
            raise SystemExit("expected one proof of the cold terminal request's exact end")
        line = proof[:proof.index(check)].count("\n") + 1
        result = subprocess.run(
            [lake, "build"], cwd=root, text=True, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, check=False,
        )
        mismatch = rf"^.*Logkeeper/Ideal/Term\.lean:{line}:\d+:.*type mismatch"
        if result.returncode == 0 or not re.search(mismatch, result.stdout, re.MULTILINE | re.IGNORECASE):
            raise SystemExit(f"expected a type mismatch at terminal_seal_requires_cold\n{result.stdout}")
        print("Cold terminal seal without an exact end rejected at terminal_seal_requires_cold")


def check_listed_orphan_version_control(lake):
    with tempfile.TemporaryDirectory(prefix="logkeeper-listed-orphan-") as directory:
        root = Path(directory)
        for file in ("lakefile.toml", "lake-manifest.json", "lean-toolchain", "Logkeeper.lean"):
            shutil.copyfile(HERE / file, root / file)
        shutil.copytree(HERE / "Logkeeper", root / "Logkeeper")

        model = root / "Logkeeper/Ideal/System.lean"
        source = model.read_text(encoding="utf-8")
        guard = "  expected < wonAt + 1\n"
        if source.count(guard) != 1:
            raise SystemExit("expected one strict listed orphan version guard")
        model.write_text(source.replace(guard, "  True\n"), encoding="utf-8")

        proof = (root / "Logkeeper/Ideal/Keys.lean").read_text(encoding="utf-8")
        check = "  have hlt : expected < wonAt + 1 := hbefore\n"
        if proof.count(check) != 1:
            raise SystemExit("expected one strict version check in ListedWalk.uninstalled")
        line = proof[:proof.index(check)].count("\n") + 1
        result = subprocess.run(
            [lake, "build"], cwd=root, text=True, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, check=False,
        )
        mismatch = rf"^.*Logkeeper/Ideal/Keys\.lean:{line}:\d+:.*type mismatch"
        if result.returncode == 0 or not re.search(mismatch, result.stdout, re.MULTILINE | re.IGNORECASE):
            raise SystemExit(f"expected a type mismatch at ListedWalk.uninstalled\n{result.stdout}")
        print("Listed cleanup without a strict version guard rejected at ListedWalk.uninstalled")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", default=str(Path.home() / ".elan/bin/lake"))
    parser.add_argument("--selftest", action="store_true", help="run the Lean negative controls")
    args = parser.parse_args()
    if args.selftest:
        check_ideal_import_control(args.lake)
        check_cold_terminal_control(args.lake)
        check_listed_orphan_version_control(args.lake)
        return
    library = [HERE / "Logkeeper.lean", *sorted((HERE / "Logkeeper").rglob("*.lean"))]
    standalone = sorted(set(HERE.glob("*.lean")) - set(library))
    # Lean parses possible matches so comments and strings are harmless and
    # anonymous examples are checked too, including terms inside interpolations.
    candidates = [path.relative_to(HERE) for path in library + standalone
                  if PROOF_KEYWORD.search(path.read_text(encoding="utf-8"))]
    relative_paths = [path.relative_to(HERE) for path in library]
    modules = {".".join(path.with_suffix("").parts): path for path in relative_paths}
    imports, theorems = audit_built_modules(args.lake, modules, candidates)
    violations = list(import_violations(imports))
    if violations:
        raise SystemExit("\n".join(violations))
    print(f"Lean axiom audit passed for {theorems} theorems in {len(modules)} modules")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
