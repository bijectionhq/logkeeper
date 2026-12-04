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
        if argv[:2] == ("sh", "./gradlew"):
            return "integration tests"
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
REQUIRED_ARG = re.compile(
    r"\$\{(?:LOGKEEPER_SOURCE|LEAN_BIN|PROOF_OUTPUT):\?\}(?:/[\w-]+)?|"
    r"-Dxtdb\.native\.library=\$\{RTDB_NATIVE_LIBRARY:\?\}"
)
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
    r"(?:none|nothing(?: else)?(?: to (?:build|compile|run))?|(?:docs|documentation)(?: and (?:the )?"
    r"(?:spec|concepts table|proof task))? only|numbering only|no (?:rust )?packages(?: to check, clippy or test)?|"
    r"no (?:rust changed|code|source changes?)|no cargo check or test filters apply to this inventory-only edit|"
    r"no rust changed; no `?cargo`? check, clippy or test needed|nothing beyond the G4 code rows above|"
    r"(?:cargo check(?:/| and )test filters|check, clippy(?: and|,) test): (?:none|no packages)|"
    r"(?:text(?: and comments)?|PROOF-TASKS\.md(?: and VERIFY-DEBT\.md)?) only)"
    r"(?:\s*\([^()]*(?:\([^()]*\)[^()]*)*\))?[.!]?", re.IGNORECASE,
)
STATUS = re.compile(
    r"\s*\(?(?:built:\s*no|not built|not compiled|nothing (?:was compiled|to compile|to run)|"
    r"docs only|documentation only|no Rust packages (?:to check, clippy or test)?|no proof run|"
    r"not run|nothing (?:else )?to build(?: or run)?|nothing to compile|vocabulary lint only)\)?\b[.)]?",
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
        script_args = args[1:] if args[:1] == ["-n"] else args
        script = script_args[0] if script_args else ""
        if not safe_directory(script) or not (
            script.endswith(".sh") or script in {".githooks/pre-push", "./gradlew"}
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
        scoped = bool(args and args[0].startswith("-chdir="))
        directory = args[0].removeprefix("-chdir=") if scoped else "."
        operation = args[1:2] if scoped else args[:1]
        if not safe_directory(directory) or operation not in (["fmt"], ["validate"], ["test"]):
            return None
    elif executable == "verus":
        if not args or not any(arg.endswith(".rs") or arg.startswith("--") for arg in args):
            return None
    elif executable == "lean":
        if not any(arg.endswith(".lean") or arg.startswith("--") for arg in args):
            return None
    elif executable == "crate-graph":
        if not args or args[0] not in {"run", "check", "endgame", "diff"} or any(arg.endswith(":") for arg in args):
            return None
    else:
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
    r"`(cargo test [^`]+?)( --(?:lib|test [\w-]+(?: [\w:]+)*))`(?: with)?"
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
    text = re.sub(r"`(cargo test [^`]+)`", lambda m: separate_test_filters(m[1], m[0]), text)
    return WITH_FEATURES.sub(lambda m: f"`{m[1]}`; `{m[1]} {m[2]}`", text)


def test_scope(invocation: str) -> tuple[list[str], list[str], list[str]]:
    args = shlex.split(invocation)
    base = args[:2]
    filters = []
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
        else:
            filters.append(arg)
    return base, filters, harness


def test_filters(invocation: str, filters: list[str], *, keep_original: bool) -> str:
    """Use the preceding Cargo scope, replacing its filter for each named case."""
    base, _, harness = test_scope(invocation)
    variants = [f"`{invocation}`"] if keep_original else []
    variants.extend(f"`{shlex.join([*base, name, *harness])}`" for name in filters)
    return "; ".join(variants)


def separate_test_filters(invocation: str, original: str) -> str:
    if not command(invocation, "."):
        return original
    _, filters, _ = test_scope(invocation)
    return test_filters(invocation, filters, keep_original=False) if len(filters) > 1 else original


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
RTDB_TERRAFORM = re.compile(
    r"terraform fmt -check and terraform validate in (aws/terraform/[\w-]+)(; tftest)?"
)
RTDB_DEFERRED_CARGO = re.compile(
    r"cargo check \(((?:rtdb-[\w-]+, )*rtdb-[\w-]+) (--[\w-]+)\), "
    r"cargo test \((rtdb-[\w-]+) ([\w:]+); (rtdb-[\w-]+) scenarios ([\w:]+) and ([\w:]+)\)"
)
BIJECTION_CARGO_GROUP = re.compile(
    r"(cargo check[^,;]*), (cargo clippy[^,;]*?) and (cargo test) for((?: -p [\w-]+)+)"
)
BIJECTION_SAME_PACKAGES = re.compile(
    r"(cargo check)((?: -p [\w-]+)+)([^;]*); cargo clippy and cargo test for the same packages"
)


def expand_ledger(text: str, layout: str) -> str:
    """Expand repo-specific references only when the ledger gives their scope."""
    if layout == "logkeeper":
        if "Final pass:" in text and "ran on this commit" in text:
            text = "Final pass:" + text.split("Final pass:", 1)[1]
        text = text.replace("cargo build --manifest-path verification/measure (log-measure example)",
                            "`cargo build -p logkeeper --features key-home --example log-measure`")
        text = text.replace("the other tools/crate-graph tests", "the other `tools/crate-graph` tests")
        text = re.sub(r"Verus proof tasks? (SCALE-S[1-8]-[\w-]+)(?: and SCALE-S[1-8]-[\w-]+)?",
                      r"Verus \1", text)
        text = text.replace("test logkeeper-law and logkeeper (--all-features, tests/log orphan_gc and drop_and_keys, "
                            "tests/chaos_log.rs with and without key-home)",
                            "test logkeeper-law and logkeeper (--all-features); "
                            "`cargo test -p logkeeper --all-features --test log orphan_gc`; "
                            "`cargo test -p logkeeper --all-features --test log drop_and_keys`; "
                            "`cargo test -p logkeeper --features stream --test chaos_log`; "
                            "`cargo test -p logkeeper --features key-home --test chaos_log`")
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
        text = re.sub(r"(?:and )?the other `tools/crate-graph` tests",
                      "; `python3 -I -m unittest discover -s tools/crate-graph/tests -t tools/crate-graph`", text)
        text = re.sub(r"fuzz seeds build \(`fuzz/`\)", "`cargo fuzz build`", text)
        text = re.sub(
            r"(`cargo test -p logkeeper --test scale`) \(gating; with `--features stream` for the member-lookup test\)",
            r"\1; `cargo test -p logkeeper --features stream --test scale`", text,
        )
        text = re.sub(r"(?<![\w/])run\.py --static\b", "python3 verification/verus/run.py --static", text)
        text = text.replace("lake build; audit_axioms.py; --selftest",
                            "`cd verification/lean && lake build && python3 audit_axioms.py && python3 audit_axioms.py --selftest`")
        text = text.replace("cargo test -p logkeeper --test scale (gating, also with --features stream)",
                            "`cargo test -p logkeeper --test scale`; `cargo test -p logkeeper --features stream --test scale` (gating)")
    if layout == "bijection":
        text = re.sub(r"cargo check/clippy ([^;]+)", r"cargo check \1; cargo clippy \1", text)
        text = BIJECTION_CARGO_GROUP.sub(lambda m: "; ".join(f"`{m[i]}{m[4]}`" for i in (1, 2, 3)), text)
        text = BIJECTION_SAME_PACKAGES.sub(
            lambda m: f"`{m[1]}{m[2]}{m[3]}`; `cargo clippy{m[2]}`; `cargo test{m[2]}`", text,
        )
        text = re.sub(r"verification/verus/\s+check_bindings\.py", "verification/verus/check_bindings.py", text)
        for script, path in BIJECTION_SCRIPTS.items():
            text = re.sub(rf"(?<![\w/])(`?){re.escape(script)}( --[\w-]+)?\1(?=\W|$)",
                          lambda m: f"`python3 {path}{m[2] or ''}`", text)
        text = re.sub(r"stack build/cargo policy tests \(([^)]+)\)", r"\1", text)
        text = re.sub(r"(^|;\s*)`?verification/verus/check_bindings\.py`?", r"\1`python3 verification/verus/check_bindings.py`", text)
        text = text.replace("gate symbols w4", "`python3 verification/gate/symbols.py w4`")
        text = text.replace("rtdb example store_bench", "`cargo check -p rtdb --example store_bench`")
    if layout == "rtdb":
        text = RTDB_TERRAFORM.sub(lambda m: "; ".join([
            f"`terraform -chdir={m[1]} fmt -check`", f"`terraform -chdir={m[1]} validate`",
            *([f"`terraform -chdir={m[1]} test`"] if m[2] else []),
        ]), text)
        text = RTDB_DEFERRED_CARGO.sub(lambda m: "; ".join([
            f"`cargo check --locked {' '.join('-p ' + package for package in m[1].split(', '))} {m[2]}`",
            f"`cargo test --locked -p {m[3]} --lib {m[4]}`",
            *(f"`cargo test --locked -p {m[5]} --test scenarios {name}`" for name in (m[6], m[7])),
        ]), text)
        text = text.replace(
            "run the JVM binding tests that load `xtdb.rust-test`, `xtdb.rust.corpus` and `xtdb.rust.property-corpus` once Gradle is allowed",
            '`cargo +1.94.1 build --manifest-path rust/Cargo.toml --locked -p rtdb-ffi`; '
            '`sh ./gradlew "-Dxtdb.native.library=${RTDB_NATIVE_LIBRARY:?}" '
            ':bindings:xtdb-rust-bindings:test :bindings:xtdb-rust-bindings:integration-test --continue`',
        )
        text = PROOF_LOOP.sub(lambda m: "; ".join(
            f'{m[3]}verification/lean/{proof}.py --lean "${{LEAN_BIN:?}}" --output "${{PROOF_OUTPUT:?}}/{proof}"'
            for proof in m[2].split()
        ), text)
        text = text.replace("the full `verification/run.py` sweep", "`python3 verification/run.py`")
        text = re.sub(r"(?:`verification/run\.py`'s rust-system-time-replay case|verification/run\.py rust-system-time-replay)",
                      "`python3 verification/run.py --native-replay`", text)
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
        text = text.replace("the `config` integration test in each provider crate", "; ".join(
            f"`cargo test --locked -p rtdb-{provider} --test config`" for provider in ("s3", "gcs", "azure")
        ))
        text = text.replace("check flight-sql's `dst.rs` and adapter tests", (
            "`cargo check --locked -p rtdb-flight-sql --features dst --tests`; "
            "`cargo test --locked -p rtdb-flight-sql --features dst adapter`"
        ))
        node_suites = "; ".join([
            *(f"`cargo test --locked -p rtdb-node --features testing --test {target}`"
              for target in ("native", "series", "search", "ordered", "session")),
            "`cargo test --locked -p rtdb-pgwire --test protocol`",
        ])
        text = text.replace("the node suites `native`, `series`, `search`, `ordered` and `session` and the pgwire `protocol` suite",
                            node_suites)
        text = re.sub(r"^node suites on placed Multi \(eg-s5/sqlwrite\):", f"{node_suites}; node suites on placed Multi (eg-s5/sqlwrite):", text)
        text = re.sub(
            rf"`(cargo test [^`]+)` \(({FILTER_LIST})\)",
            lambda m: test_filters(m[1], INLINE.findall(m[2]), keep_original=True), text,
        )
        text = re.sub(r"(cargo test --locked -p rtdb-e2e --test scenarios) \((roll(?:, [\w-]+)+)\)",
                      lambda m: test_filters(m[1], m[2].split(", "), keep_original=False), text)
        text = re.sub(r"\b(cargo check --locked -p rtdb-storage --features remote --tests) and dependents",
                      r"`\1`; and dependents", text)
        text = re.sub(
            r"`(cargo check .+?)` \((rtdb-[\w-]+) with `(--features [\w,-]+)`\)",
            lambda m: f"`{m[1]} {m[3].replace('--features ', f'--features {m[2]}/')}`", text,
        )
        text = re.sub(
            r"`(cargo check (?:--locked )?)(-p [^`]+)`, the same for ((?:`rtdb-[\w-]+`(?:, | and )?)+) with `(--features [^`]+)`",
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
    if re.match(r"^`[^`]+` ran on the change\b|^crate-graph [^;]+ ran:|^ran `[^`]+`.*nothing else to run", text, re.IGNORECASE):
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
        if NO_DEBT.fullmatch(remaining.strip(" \t;,.")) or NO_DEBT.fullmatch(status_text.strip()):
            remaining = ""
    remaining = re.sub(r"\s+", " ", remaining).strip(" \t:;,.()")
    if commands:
        remaining = re.sub(r"^(?:[\s,;.:()]+|\b(?:and|then|run|check|deferred)\b)*", "", remaining, flags=re.IGNORECASE)
    return commands, remaining


CONTEXT = {
    "logkeeper": (
        r"intra-doc links in the new modules|`fuzz/` is outside the workspace|full Verus:|no new dead-code warnings|"
        r"comment-only changes|nothing (?:\(no Rust change\)|beyond the final pass)|at the final pass|in the final pass",
        r"(?:Codex lane, )?PROOF-TASKS|or whatever the `log_measure\.rs` example is named|"
        r"or the first build|the `compile_fail` doctest|it must also build `Logkeeper\.Streams\.Ideal`|"
        r"no `sorry`, `admit` or `axiom`|prints the NX1 rejection|the cross-database control still fails",
        r"new (?:S[67] specs|`listed_orphan_deletable` spec)|gating\b|none; the proof tasks owe|"
        r"the conformance run over `Log`|with control `reseal-drops-previous`|beacons run under debug assertions",
        r"kwire's dead-code allowance|fuzz/ is outside the workspace|(?:Intermediate commit: .*?)?Final pass\b|"
        r"sh --enforce endgame \(15 of 15 pass|15 of 15 pass|bindings and .*exit 0|"
        r"the seven tests above|verification/measure/log_measure\.rs|ran: ok|or let the first build|"
        r"for listed_orphan_deletable",
    ),
    "bijection": (
        r"rulings CM-|on the commit: the endgame policy|caller of `replay_copy`|hosting\.md, crate-graph-fixes evidence|"
        r"new evidence page|Cargo\.lock edited by hand|target: 0 build findings",
        r"`the_census_measures_key_classes`|`a_census_is_a_storage_baseline`",
        r"none for code|No Rust changed|endgame base zone|build 2 unchanged|none; \(implementation-only policy\)",
    ),
    "rtdb": (
        r"P\d+\b|(?:Flight|Managed workload|Scoped hold|Transaction writer|Timed Store|Feed change|Ranked IVF|"
        r"Retained Store) .*?(?:through serving|capability|binding|refusal|reopen|delivery|polling|through `StoreSurface`)",
        r"(?:The placed node[’']s|The direct Flight integration case).*currently ignored|new: `\w+`|"
        r"FORMAT \d+\b|the decode refusal\b|the decode-refusal test\b|decode refusal of format|negative control$|"
        r"-?\s*(?:refactor|tidy)\([^)]*\)|the refusal test\b|the conformance log-processor simulation",
        r"(?:`?Cargo\.lock`?|the Cargo\.lock entry) (?:was )?(?:edited|written) by hand|manifests and lock|"
        r"the workspace lockfile and proof paths were updated|(?:cargo check/test filters: none|docs and harness only)|"
        r"compiles only once the Logkeeper pin|bisect skips it with the pin|`rtdb_cell::testing` still imports|"
        r"`rtdb-replication` still names|cell, edge, multi and e2e .*do not compile|expect `node/tests/native\.rs",
        r"no longer ignored|for the renamed tests|the db token-authority tests|the `decide::tests` and the lifecycle gate tests|"
        r"`the_unit_envelope_format` moved|the key, explicit-cursor and predicate replay tests among them|"
        r"the `compile_fail`|the search-run cases among them included|the e2e (?:compaction|erasure) scenarios|"
        r"the_root_encoding_keeps_the_field_order, fork_child, restore, group_counts",
        r"the Java-date filters supersede|Logkeeper 0fa632e2 has every hook|covered by the above|"
        r"Rust (?:filters|checks and tests deferred) in VERIFY-DEBT\.md|Cargo commands are in VERIFY-DEBT\.md|"
        r"passed; Rust|judged on `no longer holds`|the MEMBER_TTL bound|compiled once, its final services fix never ran|"
        r"with a PostgreSQL 17 server|`verification/run\.py` was not run|Run the once P24 lands",
        r"the phase reset needed no code change|the eight `rtdb\.store/|the transport tests now build|"
        r"the new test counts its incident|the lineage case assumes|nothing reads it until|the counter is process-wide|"
        r"(?:this is )?behaviour-preserving|every `ObjectStore` now implements|no production `Versioned` caller|"
        r"register revisions are publications|the `Unsealed` and `KeyringRetired` incidents|"
        r"pg-source and kafka-connect still build|the classic replication-driven connect_source test|"
        r"(?:the §7 )?what-if of `tools/crate-graph/modgraph\.py`|the `PREDICATE_SPENT` fail-closed test|"
        r"the raw-key decode refusal|the `decide::tests`|the decode expects D′'s root cut",
        r"at the final SHA pair|passes\b|see P7 in `PROOF-TASKS\.md`|the Verus side is PROOF-TASKS P16|"
        r"proofs: P\d+|Six Verus areas deregistered|the seal-evidence rules pass|"
        r"Flight custody occurrence confirmation through `Custody`|checked only|for the changed destroy path|"
        r"for the new `ApplicationPlacement::segment`|the revocation tests|no-build order|"
        r"(?:test filters|cargo checks and targeted wake, reseal and handoff tests) in VERIFY-DEBT\.md|"
        r"(?:bisect skip|bisect skips)\b|needs the Logkeeper pin with|nothing built|"
        r"`docs\(ordered-index\): specify Arrow IPC on every store` updates the spec",
        r"All 80 tests were ported|Park and wake are covered by|the fixture \(`tests/support/placed\.rs`\)|"
        r"fragments relies on the resource factory|`LogCell::compact_all` is exercised|"
        r"the multi-node routing|a code read shows no local-apply path|`verification/run\.py` was\b|"
        r"`latest_erase_through` stays deleted|`a_fresh_snapshot_after_a_stream_reinsert_of_an_erased_id_reads_it_as_present` assumes|"
        r"the what-if of `tools/crate-graph/modgraph\.py`|for any test that still `put`s a sealed family|"
        r"`bind_source` and `unbind_source` are defined ahead of service|the race test `two_issuers_racing_on_one_leaf|"
        r"badab51ca1 deleted the impl|the decode refusal over the bumped floor",
        r"node suites on placed Multi \(eg-s5/sqlwrite\):|proof P\d+\b",
    ),
}


def note_kind(text: str, remaining: str, layout: str, section: str, has_commands: bool) -> str | None:
    """Classify annotations separately from commands and unresolved wording."""
    if any(PREFIX.match(span) or re.match(r"(?:--test|--features|-p)\s", span) for span in INLINE.findall(remaining)):
        return None
    if layout == "logkeeper" and section.startswith("Lean final pass:") and not has_commands:
        if re.match(r"^`(?:Logkeeper\.Ideal\.Example\.run|kinv_step|inv_keys|terminal_seal_requires)`", text):
            return "Lean repair notes"
    if layout == "logkeeper" and remaining == "owner directive: no builds":
        return "Historical verification constraint"
    if layout == "bijection" and re.match(
        r"(?:Visibility|Paths|Callers|Tests|K1's core|Orphan rule|RTDB's reply admissions|Store dropped|Proof text|Doc links)\b", text,
    ):
        return "Compile and source review notes"
    if layout == "rtdb":
        if re.match(r"Bisect:|[0-9a-f]{10} does not compile on its own", remaining) and "bisect" in remaining.lower():
            return "Bisection constraint"
        if re.match(r"Clippy `-D warnings` fails|[lm]\) (?:SESSION-CLAIM-NARROW|ORDERED-INC)|"
                    r"Disposal pacing and the node clock: checked|Bijection-side changes since|Resolved (?:by deletion|\()|"
                    r"Held (?:row admission|access path) correspondence and mutation controls: historical", remaining):
            return "Historical result or limitation"
        if re.match(r"(?:flight-sql|node) suites on placed Multi", remaining) and re.search(r"ignored until|#\[ignore\]", remaining):
            return "Ignored tests and prerequisites"
        if re.fullmatch(r"see VERIFY-DEBT sources-\d+|none; PROOF-TASKS text only", remaining):
            return "Ledger and proof references"
        if re.search(r"^cargo check/test filters: none .*See P26 in `PROOF-TASKS\.md`", remaining, re.IGNORECASE):
            return "Ledger and proof references"
        if re.match(r"^S2 \(`skipped-txs/`\)|^`66a664fca3` seal_terminal proto: no serving side yet", remaining):
            return "Historical result or limitation"
    if has_commands and any(re.match(pattern, remaining, re.IGNORECASE) for pattern in CONTEXT.get(layout, ())):
        return "Check context"
    return None
