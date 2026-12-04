"""Translate recognizable ledger wording into argument vectors."""

from dataclasses import dataclass, replace
from pathlib import PurePosixPath
import re
import shlex

PHASES = (
    "preparation", "lint and gates", "check", "clippy", "unit tests", "integration tests",
    "chaos and fuzz", "proofs", "e2e",
)


@dataclass(frozen=True)
class Command:
    argv: tuple[str, ...]
    cwd: str = "."
    env: tuple[str, ...] = ()
    repeat: int = 1

    @property
    def phase(self) -> str:
        argv = self.argv
        joined = " ".join(argv).lower()
        if argv[0] == "cargo":
            operation = argv[2] if argv[1].startswith("+") else argv[1]
            if operation in {"check", "clippy"}:
                return operation
            if operation in {"metadata", "deny", "tree"}:
                return "lint and gates"
            if operation == "update":
                return "preparation"
            if operation == "fuzz" or operation in {"test", "run"} and re.search(r"chaos|\bfuzz", joined):
                return "chaos and fuzz"
            if operation == "test":
                if re.search(r"\be2e\b|--test scenarios\b", joined):
                    return "e2e"
                if "--lib" in argv or "--doc" in argv:
                    return "unit tests"
                return "integration tests"
            return "check"
        if argv[0] in {"lake", "lean", "tlc", "java", "verus"}:
            return "proofs"
        if "--static" not in argv and (
            self.cwd.startswith("verification/") or "verification/" in joined
        ) and "check_bindings.py" not in joined:
            return "proofs"
        if "e2e" in joined:
            return "e2e"
        return "lint and gates"


SWITCHES = set("""
    --all --workspace --locked --offline --frozen --all-targets --all-features --no-default-features
    --lib --tests --examples --doc --bins --benches --release --no-run --no-deps --quiet -q -v
""".split())
VALUES = set("""
    --package --exclude --features --test --example --bin --bench --manifest-path --target --profile
    --jobs --target-dir --format-version --invert --depth --precise
""".split())
ALIASES = {"-F": "--features", "-j": "--jobs", "-p": "--package", "-i": "--invert"}
WORD = re.compile(r"[\w./:@+,=%-]+", re.ASCII)
REQUIRED_ARG = re.compile(r"\$\{(LOGKEEPER_SOURCE|LEAN_BIN|PROOF_OUTPUT):\?\}(/[\w-]+)?")
ENV_NAME = r"(?:RUST_MIN_STACK|RUST_BACKTRACE|RUST_LOG|BIJECTION_LOCAL_EXECUTION|VERUS_Z3_PATH|PYTHONDONTWRITEBYTECODE)"
PACKAGE = re.compile(r"\b(?:logkeeper(?:-[\w-]+)?|rtdb-[\w-]+|keyhome)\b", re.ASCII)
CARGO = r"cargo\s+(?:\+[\w.-]+\s+)?(?:check|clippy|test|build|doc|fuzz|metadata|deny|tree|update|run)\b"
RUNNER = r"(?:python3?(?=\s)|sh(?=\s)|bash(?=\s)|(?:/[\w./-]+/\.elan/bin/)?lake(?=\s)|lean(?=\s)|tlc(?=\s)|java(?=\s)|verus(?=\s)|just(?=\s)|crate-graph(?=\s)|terraform(?=\s)|dev/[\w./-]+\.sh)"
PREFIX = re.compile(rf"(?<![\w./-])(?:{ENV_NAME}=[^\s]+\s+)*(?:{CARGO}|{RUNNER}|cd\s+)")
# Bare commands end at prose punctuation. Quoted code still goes through shlex and validation.
BARE_END = re.compile(r"\s*&&\s*|;|[()]|,(?=\s|$)|\.(?=\s|$)|\s+and\s+(?=(?:cargo|python3|lake)\s)")
INLINE = re.compile(r"`([^`]+)`")
OPS = re.compile(r"\b(check|clippy|test)\b", re.IGNORECASE)
NO_DEBT = re.compile(
    r"(?:none|nothing(?: else)? to (?:build|compile|run)|(?:docs|documentation)(?: and (?:the )?"
    r"(?:spec|concepts table|proof task))? only|numbering only|no (?:rust )?packages(?: to check, clippy or test)?|"
    r"no (?:rust changed|code|source changes?)|no cargo check or test filters apply to this inventory-only edit|"
    r"(?:cargo check/test filters|check, clippy(?: and|,) test): (?:none|no packages))"
    r"(?:\s*\([^()]*(?:\([^()]*\)[^()]*)*\))?[.!]?", re.IGNORECASE,
)
STATUS = re.compile(
    r"\s*\(?(?:built:\s*no|not built|not compiled|nothing (?:was compiled|to compile|to run)|"
    r"docs only|documentation only|no Rust packages (?:to check, clippy or test)?|vocabulary lint only)\)?\b[.)]?",
    re.IGNORECASE,
)


def cargo(argv: list[str]) -> tuple[str, ...] | None:
    if len(argv) < 2:
        return None
    if re.fullmatch(r"\+[\w.-]+", argv[1]):
        normalized = cargo([argv[0], *argv[2:]])
        return (argv[0], argv[1], *normalized[1:]) if normalized else None
    verb = argv[1]
    if verb == "fuzz":
        if len(argv) >= 3 and argv[2] in {"run", "build", "list", "coverage"}:
            return tuple(argv)
        return None
    if verb == "deny":
        return tuple(argv) if argv[2:3] == ["check"] else None
    switches = set()
    options = {}
    filters = []
    iterator = iter(argv[2:])
    harness = []
    for token in iterator:
        if token == "--":
            harness = [token, *iterator]
            break
        key, equals, attached = token.partition("=")
        key = ALIASES.get(key, key)
        if not equals and key in SWITCHES:
            switches.add("--workspace" if key == "--all" else key)
        elif key in VALUES:
            value = attached if equals else next(iterator, "")
            if not WORD.fullmatch(value) or value.startswith("-"):
                return None
            options.setdefault(key, []).append(value)
        elif verb == "test" and WORD.fullmatch(token) and not token.startswith("-"):
            filters.append(token)
        else:
            return None
    if verb not in {"check", "clippy", "build", "doc", "metadata", "test", "tree", "update", "run"}:
        return None
    result = ["cargo", verb, *sorted(switches)]
    for key, values in sorted(options.items()):
        if key == "--features":
            result += [key, ",".join(sorted(set(",".join(values).split(","))))]
        else:
            for value in sorted(set(values)):
                result += ["-p" if key == "--package" else key, value]
    return tuple(result + filters + harness)


def safe_directory(value: str) -> bool:
    return bool(WORD.fullmatch(value) and not value.startswith(("-", "/")) and ".." not in PurePosixPath(value).parts)


def command(text: str, cwd: str) -> Command | None:
    # Sending metadata output to /dev/null has no bearing on the check.
    text = re.sub(r"\s*>\s*/dev/null$", "", text) if text.startswith("cargo metadata ") else text
    try:
        argv = shlex.split(text)
    except ValueError:
        return None
    if not argv or not all(WORD.fullmatch(arg) or REQUIRED_ARG.fullmatch(arg) for arg in argv):
        return None
    env = []
    while argv and re.fullmatch(rf"{ENV_NAME}=.+", argv[0]):
        env.append(argv.pop(0))
    if not argv:
        return None
    executable = re.sub(r"^/[\w./-]+/\.elan/bin/lake$", "lake", argv[0])
    argv[0] = executable
    args = argv[1:]
    if executable == "cargo":
        normalized = cargo(argv)
        if not normalized:
            return None
        argv = normalized
    elif executable in {"python", "python3"}:
        if args[:2] in (["-I", "-m"], ["-B", "-m"]) or args[:1] == ["-m"]:
            module_index = args.index("-m") + 1
            if args[module_index:module_index + 1] != ["unittest"]:
                return None
        else:
            script = next((arg for arg in args if not arg.startswith("-")), "")
            known_directory = script.startswith(("verification/", "tools/", "dev/", "rust/release/", "rust/conformance/"))
            known_directory = known_directory or cwd.startswith("verification/")
            known_script = script.endswith(".py") or script == "tools/crate-graph/crate-graph"
            if not (safe_directory(script) and known_directory and known_script):
                return None
        argv = ("python3", *args)
    elif executable in {"sh", "bash"}:
        if not args or not safe_directory(args[0]) or not (
            args[0].endswith(".sh") or args[0] == ".githooks/pre-push"
        ):
            return None
    elif executable.startswith("dev/") and executable.endswith(".sh") and safe_directory(executable):
        argv = ("sh", executable, *args)
    elif executable == "java":
        if "tlc2.TLC" not in args or "-config" not in args:
            return None
    elif executable == "tlc":
        if "-config" not in args or not any(arg.endswith(".cfg") for arg in args):
            return None
    elif executable == "lake":
        if args[:1] not in (["build"], ["env"]):
            return None
    elif executable == "just":
        if not args or args[0].startswith("-"):
            return None
    elif executable == "terraform":
        directory = args[0].removeprefix("-chdir=") if args and args[0].startswith("-chdir=") else "."
        operation = args[1:2] if directory != "." else args[:1]
        if not safe_directory(directory) or operation not in (["fmt"], ["validate"]):
            return None
    elif executable not in {"lean", "verus", "crate-graph"}:
        return None
    return Command(tuple(argv), cwd, tuple(env))


def code_command(text: str, cwd: str) -> Command | None:
    if re.match(r"(?:verification|tools|dev)/[\w./-]+\.py\s+-", text):
        text = f"python3 {text}"
    return command(text, cwd)


def split_clauses(text: str) -> list[str]:
    """Split semicolons and command chains outside quoted code or argument strings."""
    pattern = r"`[^`]*`|(?<!\w)'[^']*'|\"[^\"]*\"|&&|;"
    clauses = []
    start = 0
    for token in re.finditer(pattern, text):
        if token[0] in {"&&", ";"}:
            clauses.append(text[start:token.start()])
            start = token.end()
    return [*clauses, text[start:]]


def explicit(text: str, cwd: str) -> tuple[list[Command], str]:
    commands = []
    remainder = []
    scoped = False
    original_cwd = cwd
    for clause in split_clauses(text):
        clause_remainder = []
        for index, chunk in enumerate(INLINE.split(clause)):
            candidate = chunk.strip()
            if index % 2:
                # A code span can contain a whole shell chain.
                if "&&" in candidate or candidate.startswith("cd "):
                    nested, leftover = explicit(candidate, cwd)
                    commands.extend(nested)
                    clause_remainder.append(leftover)
                elif item := code_command(candidate, cwd):
                    commands.append(item)
                else:
                    clause_remainder.append(f"`{chunk}`")
                continue
            position = 0
            while match := PREFIX.search(chunk, position):
                clause_remainder.append(chunk[position:match.start()])
                end = BARE_END.search(chunk, match.end())
                stop = end.start() if end else len(chunk)
                if match[0] == "dev/lint-vocabulary.sh":
                    stop = match.end()
                raw = chunk[match.start():stop].strip().rstrip(".,)")
                position = max(stop, match.end())
                if raw.startswith("cd ") and safe_directory(raw[3:]):
                    cwd = str(PurePosixPath(cwd) / raw[3:])
                    scoped = chunk[:match.start()].rstrip().endswith("(")
                elif not re.search(r"\b(?:no|without|neither)\s*$", chunk[:match.start()], re.IGNORECASE) and (
                    item := command(raw, cwd)
                ):
                    commands.append(item)
                else:
                    clause_remainder.append(raw)
            clause_remainder.append(chunk[position:])
        remainder.append("".join(clause_remainder))
        if scoped and clause.rstrip().endswith(")"):
            cwd = original_cwd
            scoped = False
    return commands, "; ".join(remainder)


def cargo_shorthand(text: str, cwd: str) -> tuple[list[Command], str]:
    """Expand package-based check/clippy/test lists used by Logkeeper's split lanes."""
    clean = text.replace("`", "").strip()
    if not clean or not (PACKAGE.match(clean) or OPS.match(clean)):
        return [], text
    commands = []
    packages = []
    # Semicolons inside parentheses belong to their feature/target annotation.
    remaining = []
    for original in re.split(r";\s*(?![^()]*\))", text):
        clause = original.replace("`", "")
        operation_text = re.sub(r"\b(?:for|including) (?:check and clippy|check, clippy and test)\b", "", clause)
        operations = list(dict.fromkeys(match.lower() for match in OPS.findall(operation_text)))
        names = list(dict.fromkeys(PACKAGE.findall(clause)))
        if names:
            packages = names
        if not operations or not packages or re.search(CARGO, clause):
            remaining.append(original)
            continue
        for operation in operations:
            args = ["cargo", operation]
            for package in packages:
                args += ["-p", package]
            if re.search(r"all[- ](?:targets and )?features", clause):
                args += ["--all-features"]
            if re.search(r"all[- ]targets", clause) and (
                operation != "test" or not re.search(r"for check and clippy", clause)
            ):
                args += ["--all-targets"]
            variants = [()]
            if "with tls" in clause or "with and without tls" in clause:
                variants = [("--features", "tls"), ("--no-default-features",)]
            for flags in variants:
                commands.append(cargo_step([*args, *flags], cwd))
            if operation == "test" and "including deploy_config" in clause:
                commands.append(cargo_step([*args, "--test", "deploy_config"], cwd))
    return commands, "; ".join(remaining)


def cargo_step(args: list[str], cwd: str) -> Command:
    argv = cargo(args)
    assert argv is not None, args
    return Command(argv, cwd)


FILTER = r"`[\w:]+`"
FILTER_LIST = rf"{FILTER}(?:(?:,\s*(?:and\s+)?|\s+and\s+){FILTER})*"
WITH_FILTERS = re.compile(
    rf"`(cargo test [^`]+)`\s+(?:filtered to|with) ({FILTER_LIST})(?:\s+separately)?"
)
WITH_TARGETS = re.compile(
    r"`(cargo test [^`]+?)( --(?:lib|test [\w-]+))`(?: with)?"
    r"((?:(?:,\s*(?:and\s+)?|\s+(?:and\s+)?)`--test [\w-]+(?: [\w:]+)?`)+)"
    r"(?: separately)?"
)
ONLY_TARGETS = re.compile(r"`(cargo test [^`]+)` with ((?:`--test [\w-]+`(?:,\s*(?:and\s+)?|\s+and\s+)?)+) separately")
WITH_FEATURES = re.compile(
    r"`(cargo check [^`]+)`(?:, the same with| with and without) `(--features [^`]+)`"
)
WITH_REPEAT = re.compile(r"`(cargo test [^`]+)`\s+\(?[x×](\d+)\)?")
BARE_FILTERS = re.compile(
    rf"`(cargo test [^`]+)`\s+(?:,\s*)?(?:and the |filters |the )?"
    rf"({FILTER_LIST})(?:\s+filter(?:s)?|\s+separately)(?!\w)"
)
PLAIN_TARGETS = re.compile(r"`(cargo test [^`]+ --test [\w-]+)`\s+filters ({})".format(FILTER_LIST))
ADJACENT_FILTERS = re.compile(
    rf"`(cargo test [^`]+)`((?:(?:,\s*(?:and\s+)?|\s+and\s+)(?:the )?{FILTER})+)(?:\s+filters?)?"
    r"(?=[.;,]|$)"
)
PACKAGE_FLAGS = re.compile(
    r"`(cargo check(?: --locked)?) -p [^`]+`((?:(?:,\s*|\s+and\s+)`-p [^`]+`)+)"
)


def expand_rtdb(text: str) -> str:
    """Expand modifiers beside the Cargo invocation they refer to."""
    text = PLAIN_TARGETS.sub(lambda m: f"`{m[1]}` with {m[2]}", text)
    text = WITH_FILTERS.sub(
        lambda m: test_filters(m[1], INLINE.findall(m[2]), keep_original=False), text,
    )
    text = WITH_TARGETS.sub(
        lambda m: "; ".join([f"`{m[1]}{m[2]}`", *(
            f"`{m[1]} {target}`" for target in INLINE.findall(m[3])
        )]), text,
    )
    text = ONLY_TARGETS.sub(lambda m: "; ".join(f"`{m[1]} {target}`" for target in INLINE.findall(m[2])), text)
    text = BARE_FILTERS.sub(lambda m: test_filters(m[1], INLINE.findall(m[2]), keep_original=True), text)
    text = ADJACENT_FILTERS.sub(lambda m: test_filters(m[1], INLINE.findall(m[2]), keep_original=True), text)
    text = PACKAGE_FLAGS.sub(lambda m: "; ".join([
        m[0][:m.start(2) - m.start()], *(f"`{m[1]} {flags}`" for flags in INLINE.findall(m[2])),
    ]), text)
    return WITH_FEATURES.sub(lambda m: f"`{m[1]}`; `{m[1]} {m[2]}`", text)


def test_filters(invocation: str, filters: list[str], *, keep_original: bool) -> str:
    """Use the preceding Cargo scope, replacing its filter for each named case."""
    args = shlex.split(invocation)
    base = args[:2]
    harness = []
    iterator = iter(args[2:])
    for arg in iterator:
        if arg == "--":
            harness = [arg, *iterator]
            break
        if arg.startswith("-"):
            base.append(arg)
            if ALIASES.get(arg, arg) in VALUES:
                base.append(next(iterator, ""))
    variants = [f"`{invocation}`"] if keep_original else []
    variants.extend(f"`{shlex.join([*base, name, *harness])}`" for name in filters)
    return "; ".join(variants)


def package_list(text: str, cwd: str) -> tuple[list[Command], str]:
    """Distribute explicit Cargo invocations over the packages in a Bijection entry."""
    match = re.match(r"^((?:`cargo [^`]+`(?:[, ]+| and )?)+)\s*for\s+(.+)", text)
    if not match:
        return [], text
    steps, leftover = explicit(match[1], cwd)
    names = re.match(r"(`[^`]+`(?:,\s*`[^`]+`)*)", match[2])
    if not names or not steps or re.sub(r"\band\b", "", leftover).strip(" ,;"):
        return [], text
    packages = INLINE.findall(names[1])
    if not all(re.fullmatch(r"[\w-]+", package) for package in packages):
        return [], text
    args = [arg for package in packages for arg in ("-p", package)]
    return [cargo_step([*step.argv, *args], cwd) for step in steps], match[2][names.end():].strip(" ,.;")


PROOF_LOOP = re.compile(
    r"(`?)for proof in ([\w ]+); do (BIJECTION_LOCAL_EXECUTION=owner-authorized PYTHONDONTWRITEBYTECODE=1 "
    r'python3 )"verification/lean/\$proof\.py" --lean "\$\{LEAN_BIN:\?\}" '
    r'--output "\$\{PROOF_OUTPUT:\?\}/\$proof" \|\| exit; done\1'
)
LEAN_PASS = (
    Command(("lake", "build"), "verification/lean"),
    Command(("python3", "audit_axioms.py"), "verification/lean"),
    Command(("python3", "audit_axioms.py", "--selftest"), "verification/lean"),
    Command(("python3", "Logkeeper/Streams/run_ideal_controls.py"), "verification/lean"),
)
BIJECTION_SCRIPTS = {
    "check_ownership.py": "verification/inventory/check_ownership.py",
    "evidence_fresh.py": "verification/gate/evidence_fresh.py",
    "stalerefs.py": "verification/gate/stalerefs.py",
    "test_rule_contract.py": "tools/stack/build/cargo/test_rule_contract.py",
    "test_config.py": "tools/stack/build/cargo/test_config.py",
}
RTDB_PYTHON_TESTS = {
    "test_matrix_plan.py": "rust/release",
    "test_verify_matrix.py": "rust/release",
    "test_build.py": "rust/release",
    "test_run_clients.py": "rust/conformance",
}
RTDB_SCENARIOS = {
    "the across-roll e2e scenario": "a_session_reads_on_across_a_roll_on_its_node",
    "the erasure scenario with its fork child": "an_erased_entity_reads_absent_at_every_cut_in_the_issuer_and_a_fork_child",
    "Joint M4 e2e": "",
    "the e2e scenarios": "",
    "run the scenarios": "",
}
RTDB_NATIVE_FILTERS = re.compile(rf"the node native ({FILTER_LIST}) filters")


def expand_ledger(text: str, layout: str) -> str:
    """Expand repo-specific references only when the ledger gives their scope."""
    if layout == "logkeeper":
        text = text.replace("Lean `Step.endCold`", "`cd verification/lean && lake build Logkeeper.Ideal.Term`")
        text = text.replace("the reference conformance run (`the_reference_log_conforms`) and `logkeeper`'s tests over `MemoryLog`",
                            "`cargo test -p logkeeper-testkit --all-features the_reference_log_conforms`; "
                            "`cargo test -p logkeeper --all-features --test log`")
        text = text.replace(
            "test logkeeper-law (`segment::tests`), `tests/log` (`orphan_gc`, `drop_and_keys`), "
            "`tests/chaos_log.rs` with and without `key-home`",
            "`cargo test -p logkeeper-law segment::tests`; `cargo test -p logkeeper --test log orphan_gc`; "
            "`cargo test -p logkeeper --test log drop_and_keys`; `cargo test -p logkeeper --features stream --test chaos_log`; "
            "`cargo test -p logkeeper --features key-home --test chaos_log`",
        )
        text = text.replace(
            "test the same packages (`--all-features`), `tests/chaos_log.rs` with and without `key-home`",
            "test the same packages (`--all-features`); `cargo test -p logkeeper --features stream --test chaos_log`; "
            "`cargo test -p logkeeper --features key-home --test chaos_log`",
        )
        text = re.sub(
            r"(?:the )?Verus(?: proof)?(?: area)? (?:`?(?:log_rules|SCALE-S[1-8]-[\w-]+)`?|(?=\(Codex lane, PROOF-TASKS))"
            r"(?:, `SCALE-S[1-8]-[\w-]+`)*",
            "`python3 verification/verus/run.py log_rules` ", text,
        )
        text = text.replace("and the other `tools/crate-graph` tests",
                            "; `python3 -I -m unittest discover -s tools/crate-graph/tests -t tools/crate-graph`")
        text = re.sub(r"fuzz seeds build \(`fuzz/`\)", "`cargo fuzz build`", text)
        text = re.sub(
            r"(`cargo test -p logkeeper --test scale`) \(gating; with `--features stream` for the member-lookup test\)",
            r"\1; `cargo test -p logkeeper --features stream --test scale`", text,
        )
    if layout == "bijection":
        for script, path in BIJECTION_SCRIPTS.items():
            text = re.sub(rf"`{re.escape(script)}( --[\w-]+)?`", lambda m: f"`python3 {path}{m[1] or ''}`", text)
        text = re.sub(r"stack build/cargo policy tests \(([^)]+)\)", r"\1", text)
        text = text.replace("`verification/verus/check_bindings.py`", "`python3 verification/verus/check_bindings.py`")
    if layout == "rtdb":
        text = PROOF_LOOP.sub(lambda m: "; ".join(
            f'{m[3]}verification/lean/{proof}.py --lean "${{LEAN_BIN:?}}" --output "${{PROOF_OUTPUT:?}}/{proof}"'
            for proof in m[2].split()
        ), text)
        text = re.sub(r"\b(?:full `verification/run.py` sweep|`verification/run.py`'s rust-system-time-replay case)",
                      lambda m: "`python3 verification/run.py" + (" --native-replay`" if "replay case" in m[0] else "`"), text)
        text = text.replace("the change-feed and view-cache shell gates",
                            "`python3 verification/rtdb/shell_gate.py change-feed view-cache`")
        text = RTDB_NATIVE_FILTERS.sub(lambda m: "; ".join(
            f"`cargo test --locked -p rtdb-node --features testing --test native {name}`" for name in INLINE.findall(m[1])
        ), text)
        for wording, name in RTDB_SCENARIOS.items():
            suffix = f" {name}" if name else ""
            count = r"(?= ×\d+)" if wording != "the erasure scenario with its fork child" else ""
            text = re.sub(re.escape(wording) + count, f"`cargo test --locked -p rtdb-e2e --test scenarios{suffix}`", text)
        text = re.sub(r"the e2e scenario filters (?=`cargo test)", "", text)
        text = re.sub(
            r"`(cargo check .+?)` \((rtdb-[\w-]+) with `(--features [\w,-]+)`\)",
            lambda m: f"`{m[1]} {m[3].replace('--features ', f'--features {m[2]}/')}`", text,
        )
        text = re.sub(
            rf"`(cargo check (?:--locked )?)(-p [^`]+)`, the same for ({FILTER_LIST}) with `(--features [^`]+)`",
            lambda m: (f"`{m[1]}{m[2]}`; `{m[1]}"
                       f"{' '.join('-p ' + name for name in INLINE.findall(m[3]))}"
                       f"{' --tests' if '--tests' in m[2] else ''} {m[4]}`"), text,
        )
        text = re.sub(
            r"`cargo check (--locked )?-p rtdb-db -p rtdb-multi -p rtdb-e2e --tests` \(and the `LostEnd` doctest\)",
            r"`cargo check \1-p rtdb-db -p rtdb-multi -p rtdb-e2e --tests`; `cargo test \1-p rtdb-db --doc LostEnd`", text,
        )
        for script, directory in RTDB_PYTHON_TESTS.items():
            text = text.replace(f"`{script}`", f"`python3 {directory}/{script}`")
        text = re.sub(r"the Python release matrix, build and packaged provenance unit tests in ", "", text)
        text = re.sub(r"`cargo update --offline -p logkeeper-contract`(?= after seeding)", "an offline Cargo update", text)
    return text


def normalize(text: str, cwd: str = ".", layout: str = "") -> tuple[list[Command], str]:
    """Return executable steps plus unresolved prose for review."""
    if re.match(r"^`[^`]+` ran on the change\b|^ran `[^`]+`.*nothing else to run", text, re.IGNORECASE):
        return [], ""
    if layout == "logkeeper" and text.strip() == "the Lean final pass below":
        return list(LEAN_PASS), ""
    text = expand_ledger(text, layout)
    status_text = re.sub(r"(?:;\s*)?\bbuilt:\s*no\s*$", "", text, flags=re.IGNORECASE)
    commands, remaining = package_list(status_text, cwd)
    if not commands:
        commands, remaining = cargo_shorthand(status_text, cwd)
    if commands:
        status_text = remaining
    shorthand = re.fullmatch(r"\s*Verus(?: areas?)?\s+`?([\w-]+)`?\s*[.;]?", text, re.IGNORECASE)
    if shorthand and shorthand[1] not in {"proof", "proofs"}:
        return [Command(("python3", "verification/verus/run.py", shorthand[1]), cwd)], ""
    shorthand = re.fullmatch(r"\s*TLC\s+`?([\w./-]+\.cfg)`?\s*[.;]?", text)
    if shorthand and safe_directory(shorthand[1]):
        cfg = shorthand[1]
        return [Command(("tlc", "-config", cfg, str(PurePosixPath(cfg).with_suffix(".tla"))), cwd)], ""
    expanded = expand_rtdb(status_text)
    extracted, remaining = explicit(expanded, cwd)
    commands.extend(extracted)
    for match in WITH_REPEAT.finditer(expanded):
        step = command(match[1], cwd)
        if step in commands and step.phase == "e2e" and int(match[2]) > 1:
            commands[commands.index(step)] = replace(step, repeat=int(match[2]))
            remaining = re.sub(rf"\(?[x×]{match[2]}\b\)?", "", remaining, count=1)
    if commands:
        remaining = STATUS.sub("", remaining)
        remaining = re.sub(
            r"(?:^|[;,:])\s*(?:then run|then|run|and|deferred|negative control|failing test)\s*(?=$|[;,:])",
            "", remaining, flags=re.IGNORECASE,
        )
    else:
        remaining = STATUS.sub("", status_text)
        if NO_DEBT.fullmatch(remaining.strip(" \t;,.")):
            remaining = ""
    remaining = re.sub(r"\s+", " ", remaining).strip(" \t:;,.()")
    if commands and re.fullmatch(r"(?:[\s,;.:()]+|\b(?:and|then|run|check|deferred)\b)*", remaining, re.IGNORECASE):
        remaining = ""
    return commands, remaining
