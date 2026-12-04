#!/usr/bin/env python3
"""Check statically that every Verus and link binding still resolves.

A rename or move must not silently break a proof: this check reads the area
manifests, the proof roots and the link registries, and fails with a precise
message when any of them names a file, module, item or mutation text that no
longer exists. It runs neither Verus, Lean nor cargo and takes well under a
second. `run.py` runs it first; `.githooks/pre-push` runs it before a push.

    python3 -I verification/verus/check_bindings.py [--root CHECKOUT]
"""

import argparse
import json
from pathlib import Path
import re
import sys


AREAS = Path(__file__).resolve().parent
sys.path.insert(0, str(AREAS))
from run import PATH_ATTRIBUTE, SHIPPED_SOURCES  # noqa: E402  (the runner's own rules)


# A string literal, a line comment or a block comment; comments are blanked before item lookups.
LEXEME = re.compile(r'"(?:[^"\\]|\\.)*"|//[^\n]*|/\*.*?\*/', re.S)
MODULE = re.compile(
    r'(?:#\[\s*path\s*=\s*"([^"]+)"\s*\]\s*)?(?:#\[[^\]]*\]\s*)*'
    r'(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;'
)
INCLUDE = re.compile(r'\binclude(?:_str|_bytes)?!\s*\(\s*"([^"]+)"\s*\)')
USE = re.compile(r'\buse\s+(?:super|crate)::(\w+)(?:::([^;]*))?;', re.S)
ITEM_KINDS = r"(?:fn|struct|enum|type|trait|union|const|static)"


def code(text):
    """Blank comments, keeping strings, offsets and line breaks."""
    return LEXEME.sub(lambda m: m[0] if m[0].startswith('"') else re.sub(r"[^\n]", " ", m[0]), text)


def definitions(text, name, kinds=ITEM_KINDS):
    return len(re.findall(rf"(?<![\w$]){kinds}\s+{re.escape(name)}(?!\w)", code(text)))


class Checker:
    def __init__(self, root):
        self.root = Path(root).resolve()
        self.errors = []
        self.texts = {}

    def fail(self, message):
        self.errors.append(message)

    def rel(self, path):
        path = Path(path).resolve()
        return path.relative_to(self.root).as_posix() if path.is_relative_to(self.root) else str(path)

    def read(self, relative, context):
        """The text of a checkout-relative file, or None after recording why it is missing."""
        if relative not in self.texts:
            path = self.root / relative
            self.texts[relative] = path.read_text(encoding="utf-8") if path.is_file() else None
        if self.texts[relative] is None:
            self.fail(f"{context}: missing file {relative}")
        return self.texts[relative]

    def exactly_once(self, text, find, context):
        count = text.count(find) if find else 0
        if not find:
            self.fail(f"{context}: empty find text")
        elif count != 1:
            self.fail(f"{context}: find text occurs {count} times, expected exactly once: {find!r}")
        return count == 1

    def defined_once(self, relative, name, context, kinds=ITEM_KINDS):
        text = self.read(relative, context)
        if text is None:
            return
        count = definitions(text, name, kinds)
        if count != 1:
            what = "fn" if kinds == "fn" else "item"
            self.fail(f"{context}: {what} `{name}` is defined {count} times in {relative}, expected exactly once")

    # ---- Verus areas -------------------------------------------------------------------------

    def modules(self, relative, is_root, sources):
        """Resolve each `mod`, `#[path]` and `include!` in a harness file; return the root's modules."""
        text = self.read(relative, "harness")
        if text is None or relative in sources:
            return {}
        sources.add(relative)
        stripped = code(text)
        directory = (self.root / relative).parent
        found = {}
        for path, name in MODULE.findall(stripped):
            if path:
                target = directory / path
            elif is_root:
                target = next((t for t in (directory / f"{name}.rs", directory / name / "mod.rs") if t.is_file()),
                              directory / f"{name}.rs")
            else:
                self.fail(f"{relative}: `mod {name};` has no #[path]; the runner copies only proof-area files "
                          f"and #[path] targets, so name its file with #[path]")
                continue
            if not target.is_file():
                self.fail(f"{relative}: module `{name}` points at a missing file {self.rel(target)}")
                continue
            found[name] = self.rel(target)
            self.modules(found[name], False, sources)
        # The runner follows every #[path] attribute, including any on non-module items.
        for path in set(PATH_ATTRIBUTE.findall(stripped)) - {path for path, _ in MODULE.findall(stripped)}:
            if not (directory / path).is_file():
                self.fail(f"{relative}: #[path = \"{path}\"] points at a missing file {self.rel(directory / path)}")
        for path in INCLUDE.findall(stripped):
            target = directory / path
            if not target.is_file():
                self.fail(f"{relative}: include of \"{path}\" points at a missing file {self.rel(target)}")
            elif target.suffix == ".rs":
                self.modules(self.rel(target), False, sources)
        return found

    def imports(self, relative, modules):
        """Each `use super::module::item` in a harness file names a declared module and a defined item."""
        text = self.read(relative, "harness")
        if text is None:
            return
        for module, tail in USE.findall(code(text)):
            context = f"{relative}: use super::{module}"
            if module not in modules:
                self.fail(f"{context}: proof.rs declares no module `{module}`")
                continue
            tail = (tail or "").strip()
            names = [part.strip() for part in tail.strip("{}").split(",")] if tail.startswith("{") else [tail]
            for name in names:
                name = name.split(" as ")[0].strip()
                if name and name not in {"*", "self"} and "::" not in name:
                    self.defined_once(modules[module], name, context)

    def area(self, manifest):
        area = manifest.parent
        name = area.name
        try:
            config = json.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            self.fail(f"{name}: cannot read area.json: {error}")
            return
        proof = self.rel(area / "proof.rs")
        laws = self.rel(area / "laws.rs")
        sources = set()
        # Every .rs file in the area is part of the harness, as in run.py's snapshot.
        modules = self.modules(proof, True, sources)
        for path in sorted(area.rglob("*.rs")):
            self.modules(self.rel(path), False, sources)
        if self.read(laws, name) is None:
            return
        for path in sorted(area.rglob("*.rs")):
            self.imports(self.rel(path), modules)

        flags = config.get("flags", [])
        for index, flag in enumerate(flags):
            if flag == "--verify-module":
                module = flags[index + 1] if index + 1 < len(flags) else None
                if module not in modules:
                    self.fail(f"{name}: --verify-module {module} names no module declared in {proof}")

        controls = config.get("controls") or {}
        if not controls:
            self.fail(f"{name}: area.json declares no controls")
        for control_name, control in controls.items():
            context = f"{name}: control {control_name}"
            edits = control.get("mutate") or []
            if not edits:
                self.fail(f"{context}: no mutate edits")
            if not any(edit.get("file", "").startswith(SHIPPED_SOURCES) for edit in edits):
                self.fail(f"{context}: edits no shipped file under {', '.join(SHIPPED_SOURCES)}")
            mutated = {}
            for number, edit in enumerate(edits, 1):
                file = edit.get("file", "")
                edit_context = f"{context}: edit {number} on {file}"
                text = mutated.get(file) or self.read(file, edit_context)
                if text is None:
                    continue
                if file not in sources:
                    self.fail(f"{edit_context}: file is not part of the harness (not reached from {proof})")
                if edit.get("find") == edit.get("replace"):
                    self.fail(f"{edit_context}: find and replace are equal")
                # The runner applies a control's edits in order, each to the previous result.
                if self.exactly_once(text, edit.get("find", ""), edit_context):
                    mutated[file] = text.replace(edit["find"], edit.get("replace", ""), 1)
            if not control.get("expect"):
                self.fail(f"{context}: no expected diagnostic")
            for expect in control.get("expect") or []:
                file, function = expect.get("file", ""), expect.get("function", "")
                expect_context = f"{context}: expected diagnostic in {file}"
                if self.read(file, expect_context) is None:
                    continue
                if file not in sources:
                    self.fail(f"{expect_context}: file is not part of the harness (not reached from {proof})")
                self.defined_once(file, function, expect_context, "fn")

    # ---- Link registries ---------------------------------------------------------------------

    def link(self, link):
        resolver = str(AREAS.parent / "link")
        sys.path.insert(0, resolver)
        try:
            from translate import declarations  # the link runner's own Rust resolver
        finally:
            sys.path.remove(resolver)
        rows = re.compile(r"^\| `([^ `]+\.rs)` \| `(\w+)` \| (.+) \| (.+) \|$", re.M)

        def functions(relative, context):
            text = self.read(relative, context)
            return None if text is None else declarations(text)[1]

        for inventory in [link / "inventory.md", *sorted((link / "areas").glob("*/inventory.md"))]:
            if not inventory.is_file():
                continue
            for path, symbol, _, _ in rows.findall(inventory.read_text(encoding="utf-8")):
                context = f"{self.rel(inventory)}: row {symbol}"
                found = functions(path, context)
                if found is not None and symbol not in found:
                    self.fail(f"{context}: fn `{symbol}` is not defined in {path}")
        for area in sorted({p.parent for p in (link / "areas").glob("*/specs.json")}):
            name = f"link area {area.name}"
            try:
                specs = json.loads((area / "specs.json").read_text(encoding="utf-8"))
                controls = json.loads((area / "controls.json").read_text(encoding="utf-8"))
            except (OSError, ValueError) as error:
                self.fail(f"{name}: cannot read its registry: {error}")
                continue
            for path, types in specs.pop("types", {}).items():
                for type_name in types:
                    context = f"{name}: specs.json type {type_name}"
                    text = self.read(path, context)
                    if text is not None and not definitions(text, type_name, r"(?:struct|enum|type|union)"):
                        self.fail(f"{context}: type `{type_name}` is not defined in {path}")
            for path, names in specs.items():
                found = functions(path, f"{name}: specs.json")
                for function in names if found is not None else ():
                    if function not in found:
                        self.fail(f"{name}: specs.json: fn `{function}` is not defined in {path}")
            for control in controls:
                context = f"{name}: control {control.get('name')}"
                text = self.read(control.get("file", ""), context)
                if text is None:
                    continue
                if "isolate" in control:
                    # An isolated control edits one Lean declaration; the find text must at least exist.
                    if control.get("find", "") not in text or not control.get("find"):
                        self.fail(f"{context}: find text does not occur in {control['file']}")
                    continue
                for edit in control.get("edits", [control]):
                    if self.exactly_once(text, edit.get("find", ""), f"{context} on {control['file']}"):
                        text = text.replace(edit["find"], edit.get("replace", ""), 1)

    def run(self):
        manifests = sorted((self.root / "verification/verus").glob("*/area.json"))
        if not manifests:
            self.fail("no Verus areas found under verification/verus")
        for manifest in manifests:
            self.area(manifest)
        link = self.root / "verification/link"
        if (link / "areas").is_dir():
            self.link(link)
        return self.errors


def check(root):
    return Checker(root).run()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=AREAS.parents[1], help="checkout root (default: this checkout)")
    args = parser.parse_args(argv)
    errors = check(args.root)
    if errors:
        print("Verus static binding check FAILED:", file=sys.stderr)
        for error in dict.fromkeys(errors):
            print(f"  {error}", file=sys.stderr)
        return 1
    areas = len(list((args.root / "verification/verus").glob("*/area.json")))
    print(f"Verus static binding check: {areas} areas and the link registry resolve")
    return 0


if __name__ == "__main__":
    sys.exit(main())
