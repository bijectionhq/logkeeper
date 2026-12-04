"""Translate recognizable ledger wording into argument vectors."""

from dataclasses import dataclass, replace
from pathlib import PurePosixPath
import re
import shlex

PHASES = (
    "lint and gates", "check", "clippy", "unit tests", "integration tests",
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
            operation = argv[1]
            if operation in {"check", "clippy"}:
                return operation
            if operation in {"metadata", "deny", "tree"}:
                return "lint and gates"
            if operation == "fuzz" or operation == "test" and re.search(r"chaos|\bfuzz", joined):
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
CARGO = r"cargo\s+(?:check|clippy|test|build|doc|fuzz|metadata|deny|tree|update)\b"
RUNNER = r"(?:python3?(?=\s)|sh(?=\s)|bash(?=\s)|(?:/[\w./-]+/\.elan/bin/)?lake(?=\s)|lean(?=\s)|tlc(?=\s)|java(?=\s)|verus(?=\s)|just(?=\s)|crate-graph(?=\s)|terraform(?=\s)|dev/[\w./-]+\.sh)"
PREFIX = re.compile(rf"(?<![\w./-])(?:{ENV_NAME}=[^\s]+\s+)*(?:{CARGO}|{RUNNER}|cd\s+)")
# Bare commands end at prose punctuation. Quoted code still goes through shlex and validation.
BARE_END = re.compile(r"\s*&&\s*|;|[()]|,(?=\s|$)|\.(?=\s|$)|\s+and\s+(?=(?:cargo|python3|lake)\s)")
INLINE = re.compile(r"`([^`]+)`")
OPS = re.compile(r"\b(check|clippy|test)\b", re.IGNORECASE)
NO_DEBT = re.compile(
    r"^(?:none\b|nothing\b|docs only\b|documentation only\b|no (?:rust )?packages\b|"
    r"no rust changed\b|no code\b|no source changes?\b|"
    r"check, clippy(?: and|,) test: (?:none|no packages)\b)", re.IGNORECASE,
)
STATUS = re.compile(
    r"\s*\(?(?:built:\s*no|not built|not compiled|nothing (?:was compiled|to compile|to run)|"
    r"docs only|documentation only|no Rust packages (?:to check, clippy or test)?|vocabulary lint only)\)?\b[.)]?",
    re.IGNORECASE,
)


def cargo(argv: list[str]) -> tuple[str, ...] | None:
    if len(argv) < 2:
        return None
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
    if verb not in {"check", "clippy", "build", "doc", "metadata", "test", "tree", "update"}:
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
            known_directory = script.startswith(("verification/", "tools/", "dev/")) or cwd.startswith("verification/")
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
    if re.match(r"(?:verification|tools|dev)/[\w./-]+\.py(?:\s|$)", text):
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
    if not clean or not (
        PACKAGE.match(clean) or OPS.match(clean) or clean.startswith("cargo ")
    ):
        return [], text
    commands = []
    packages = []
    # Semicolons inside parentheses belong to their feature/target annotation.
    remaining = []
    for clause in re.split(r";\s*(?![^()]*\))", clean):
        operation_text = re.sub(r"\b(?:for|including) (?:check and clippy|check, clippy and test)\b", "", clause)
        operations = list(dict.fromkeys(match.lower() for match in OPS.findall(operation_text)))
        names = list(dict.fromkeys(PACKAGE.findall(clause)))
        if names:
            packages = names
        if not operations or not packages:
            remaining.append(clause)
            continue
        for operation in operations:
            args = ["cargo", operation]
            for package in packages:
                args += ["-p", package]
            if re.search(r"all[- ]features", clause):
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
    r"`(cargo test [^`]+ --test [\w-]+)`((?:,\s*|\s+and\s+)`--test [\w-]+`"
    r"(?:(?:,\s*(?:and\s+)?|\s+and\s+)`--test [\w-]+`)*)"
)
WITH_FEATURES = re.compile(
    r"`(cargo check [^`]+)`(?:, the same with| with and without) `(--features [^`]+)`"
)
WITH_REPEAT = re.compile(r"`(cargo test [^`]+)`\s+\(?[x×](\d+)\)?")


def expand_rtdb(text: str) -> str:
    """Expand modifiers beside the Cargo invocation they refer to."""
    text = WITH_FILTERS.sub(
        lambda m: "; ".join(f"`{m[1]} {name}`" for name in INLINE.findall(m[2])), text,
    )
    text = WITH_TARGETS.sub(
        lambda m: "; ".join([f"`{m[1]}`", *(
            f"`{m[1].rsplit(' --test ', 1)[0]} {target}`" for target in INLINE.findall(m[2])
        )]), text,
    )
    return WITH_FEATURES.sub(lambda m: f"`{m[1]}`; `{m[1]} {m[2]}`", text)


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


def normalize(text: str, cwd: str = ".") -> tuple[list[Command], str]:
    """Return executable steps plus unresolved prose for review."""
    if re.match(r"^`[^`]+` ran on the change\b|^ran `[^`]+`.*nothing else to run", text, re.IGNORECASE):
        return [], ""
    status_text = re.sub(r"(?:;\s*)?\bbuilt:\s*no\s*$", "", text, flags=re.IGNORECASE)
    if re.search(r"\bcargo (?:check|clippy|test)\s+-", status_text):
        commands, remaining = package_list(status_text, cwd)
        if commands:
            return commands, remaining
    else:
        shorthand, remaining = cargo_shorthand(status_text, cwd)
        if shorthand:
            return shorthand, remaining
    shorthand = re.fullmatch(r"\s*Verus(?: areas?)?\s+`?([\w-]+)`?\s*[.;]?", text, re.IGNORECASE)
    if shorthand and shorthand[1] not in {"proof", "proofs"}:
        return [Command(("python3", "verification/verus/run.py", shorthand[1]), cwd)], ""
    shorthand = re.fullmatch(r"\s*TLC\s+`?([\w./-]+\.cfg)`?\s*[.;]?", text)
    if shorthand and safe_directory(shorthand[1]):
        cfg = shorthand[1]
        return [Command(("tlc", "-config", cfg, str(PurePosixPath(cfg).with_suffix(".tla"))), cwd)], ""
    expanded = expand_rtdb(status_text)
    commands, remaining = explicit(expanded, cwd)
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
        if NO_DEBT.match(remaining) and not PREFIX.search(remaining):
            remaining = ""
    remaining = re.sub(r"\s+", " ", remaining).strip(" \t:;,.()")
    if commands and remaining in {"and", "then", "then run"}:
        remaining = ""
    return commands, remaining
