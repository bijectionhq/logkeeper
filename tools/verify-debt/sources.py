"""Read verification debt from committed Git objects and three ledger layouts."""

from dataclasses import dataclass
from pathlib import Path
import re
import subprocess

LEDGER = "VERIFY-DEBT.md"
FORMATS = ("logkeeper", "rtdb", "bijection")
SHA = re.compile(r"[0-9a-f]{7,64}")
CODE = re.compile(r"`([^`]+)`")
TABLE_TOKEN = re.compile(r"`[^`]*`|\\\||\|")
LIST = re.compile(r"^\s*(?:- |\d+\. )(.*)$")
VERIFY = re.compile(r"^Verify:[ \t]*(.*)$", re.IGNORECASE)
TRAILER_KEY = re.compile(r"^[A-Z][\w-]*:")


@dataclass(frozen=True)
class Commit:
    sha: str
    parents: tuple[str, ...]
    subject: str
    trailers: tuple[str, ...]


@dataclass(frozen=True)
class Row:
    line: int
    section: str
    label: str
    text: str
    references: tuple[str, ...] = ()
    cwd: str = "."


class GitError(ValueError):
    pass


def git(repo: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(repo), *args], capture_output=True, encoding="utf-8",
        errors="replace", check=False,
    )
    if result.returncode:
        raise GitError(result.stderr.strip() or f"git {args[0]} failed")
    return result.stdout


def revision(repo: Path, rev: str) -> str:
    return git(repo, "rev-parse", "--verify", "--end-of-options", f"{rev}^{{commit}}").strip()


def commits(repo: Path, since: str, head: str) -> list[Commit]:
    fields = git(
        repo, "log", "--no-notes", "--topo-order", "--reverse", "-z",
        "--format=%H%x00%P%x00%s%x00%b",
        f"{since}..{head}", "--",
    ).split("\0")
    return [
        Commit(sha, tuple(parents.split()), subject, verify_blocks(body))
        for sha, parents, subject, body in zip(fields[0::4], fields[1::4], fields[2::4], fields[3::4])
    ]


def verify_blocks(body: str) -> tuple[str, ...]:
    """Read Verify paragraphs even when a later paragraph has Git's trailers."""
    values = []
    current = None
    fenced = False
    for line in body.splitlines():
        if line.startswith(("```", "~~~")):
            fenced = not fenced
        match = VERIFY.fullmatch(line) if not fenced else None
        if match or not line.strip() or TRAILER_KEY.match(line) or fenced:
            if current is not None:
                values.append(" ".join(current).strip())
            current = None
        if match:
            current = [match[1].strip()]
        elif current is not None:
            current.append(line.strip())
    if current is not None:
        values.append(" ".join(current).strip())
    return tuple(values)


def ledger_attributions(repo: Path, since: str, head: str) -> dict[int, str]:
    """Only return lines changed inside the range; older lines are boundary debt."""
    result = git(repo, "blame", "--porcelain", f"{since}..{head}", "--", LEDGER)
    lines = {}
    boundary = set()
    sha = ""
    for line in result.splitlines():
        match = re.fullmatch(r"([0-9a-f]{40,64}) \d+ (\d+)(?: \d+)?", line)
        if match:
            sha, number = match.groups()
            lines[int(number)] = sha
        elif line == "boundary":
            boundary.add(sha)
    return {number: sha for number, sha in lines.items() if sha not in boundary}


def detect_format(ledger: str) -> str:
    if re.search(r"^## Per commit\s*$", ledger, re.MULTILINE):
        return "rtdb"
    if re.search(r"^\|.*\bChecks owed\b.*\|\s*$", ledger, re.MULTILINE):
        return "logkeeper"
    if re.search(r"^Commits?:", ledger, re.MULTILINE):
        return "bijection"
    raise ValueError("could not detect ledger format; pass --format")


def read_ledger(ledger: str, layout: str) -> list[Row]:
    rows = []
    section = ""
    references = ()
    cwd = "."
    block = []
    start = 0

    def flush():
        if not block:
            return
        value = " ".join(block)
        label = section
        refs = references
        if layout == "rtdb":
            first = re.match(r"^`(.+?)`(?=\s+\([^\n]*?\):|:)", value)
            if first and (SHA.fullmatch(first[1]) or ": " in first[1]):
                label = first[1]
                refs = (label,)
                remainder = value[first.end():].lstrip()
                if remainder.startswith("(") and (end := remainder.find("):")) != -1:
                    value = remainder[end + 2:].lstrip()
                else:
                    value = remainder.lstrip(": ")
        rows.append(Row(start, section, label, value, refs, cwd))
        block.clear()

    lines = ledger.splitlines()
    for index, line in enumerate(lines):
        number = index + 1
        if line.startswith("## "):
            flush()
            section = line[3:]
            cwd = "."
            references = ()
        elif layout == "logkeeper" and line.startswith("|"):
            flush()
            # Split on Markdown separators outside inline code and escaped pipes.
            fields = []
            begin = 0
            for token in TABLE_TOKEN.finditer(line):
                if token[0] == "|":
                    fields.append(line[begin:token.start()].strip())
                    begin = token.end()
            fields.append(line[begin:].strip())
            cells = fields[1:-1] if not fields[-1] else fields[1:]
            if len(cells) == 4:
                label, change, _, owed = cells
                if label in {"Commit", "SHA"} or re.fullmatch(r":?-+:?", label):
                    continue
                refs = (label.strip("`"), change.strip("`"), *CODE.findall(label))
                rows.append(Row(number, section, label.strip("`"), owed, refs))
            else:
                rows.append(Row(number, section, "Malformed table row", line))
        elif layout == "bijection" and re.match(r"^Commits?:", line):
            flush()
            metadata = [line]
            for continuation in lines[index + 1:]:
                if not continuation.strip() or LIST.match(continuation) or continuation.startswith("#"):
                    break
                metadata.append(continuation)
            references = tuple(CODE.findall(" ".join(metadata)))
        elif layout == "logkeeper" and (location := re.search(r"From `([^`]+)`, run:", line)):
            flush()
            cwd = location[1]
        elif (item := LIST.match(line)) and section and (
            not line[0].isspace() or not block
        ):
            flush()
            start = number
            block.append(item[1])
        elif block and line.strip() and (line[0].isspace() or layout == "bijection"):
            block.append(line.strip())
        else:
            flush()
    flush()
    return rows
