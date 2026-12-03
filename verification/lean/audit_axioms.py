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


def forbidden_path(module, imports, forbidden, via=None):
    paths = [(module,)]
    seen = {module, via}
    while paths:
        path = paths.pop()
        for dependency in imports.get(path[-1], []):
            if dependency in seen:
                continue
            next_path = (*path, dependency)
            if forbidden(dependency):
                return " → ".join(next_path)
            seen.add(dependency)
            paths.append(next_path)
    return None


def import_violations(imports):
    for module, dependencies in imports.items():
        if under(module, "Logkeeper.Contract"):
            for dependency in dependencies:
                if not any(under(dependency, name) for name in ("Std", "Logkeeper.Contract")):
                    yield f"{module} may only import Std and other Contract modules ({dependency})"
        if under(module, "Logkeeper.Kernel"):
            forbidden = ("Logkeeper.Attest.Crypto", "Logkeeper.Takeover.Clock",
                         "Logkeeper.Liveness", "Logkeeper.Time")
            path = forbidden_path(module, imports, lambda name: any(under(name, x) for x in forbidden))
            if path:
                yield f"Kernel boundary violation: {path}"
        if under(module, "Logkeeper.Attest"):
            path = forbidden_path(module, imports, lambda name: under(name, "Logkeeper.Kernel"),
                                  via="Logkeeper.Kernel.Interface")
            if path:
                yield f"Attest must import the kernel through Kernel.Interface: {path}"
        if any(under(module, branch) for branch in ("Logkeeper.Takeover", "Logkeeper.Liveness")):
            path = forbidden_path(module, imports, lambda name: under(name, "Logkeeper.Attest.Crypto"))
            if path:
                yield f"Takeover or Liveness boundary violation: {path}"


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


def check_kernel_import_control(lake):
    with tempfile.TemporaryDirectory(prefix="logkeeper-axioms-nx1-") as directory:
        root = Path(directory)
        for file in ("lakefile.toml", "lake-manifest.json", "lean-toolchain", "audit_axioms.py"):
            shutil.copyfile(HERE / file, root / file)
        crypto = Path("Logkeeper/Attest/Crypto.lean")
        (root / crypto).parent.mkdir(parents=True)
        shutil.copyfile(HERE / crypto, root / crypto)
        (root / "Logkeeper.lean").write_text("import Logkeeper.Attest.Crypto\n", encoding="utf-8")
        kernel = root / "Logkeeper/Kernel"
        kernel.mkdir()
        (kernel / "NX1.lean").write_text("import Logkeeper.Attest.Crypto\n", encoding="utf-8")

        subprocess.run([lake, "build"], cwd=root, check=True)
        result = subprocess.run(
            [sys.executable, "audit_axioms.py", "--lake", lake], cwd=root,
            text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
        )
        expected = "Kernel boundary violation: Logkeeper.Kernel.NX1 → Logkeeper.Attest.Crypto"
        if result.returncode != 1 or result.stdout.strip() != expected:
            raise SystemExit(f"NX1: expected {expected}\n{result.stdout}")
        print(f"NX1 rejected by audit_axioms.py: {expected}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", default=str(Path.home() / ".elan/bin/lake"))
    parser.add_argument("--selftest", action="store_true", help="run the NX1 forbidden-import control")
    args = parser.parse_args()
    if args.selftest:
        check_kernel_import_control(args.lake)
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
