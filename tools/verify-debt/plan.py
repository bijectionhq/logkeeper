#!/usr/bin/env python3
"""Plan the final verification pass using Git history and VERIFY-DEBT.md."""

import argparse
from dataclasses import asdict, dataclass, field, replace
import json
from pathlib import Path
import re
import shlex
import sys

# Python's isolated mode leaves the script directory off the import path.
sys.path.insert(0, str(Path(__file__).resolve().parent))

from commands import PHASES, REQUIRED_ARG, Command, normalize, note_kind
from sources import (
    FORMATS, LEDGER, SHA, Commit, Row, commits, detect_format, git, ledger_attributions,
    read_ledger, revision,
)


RETIRED = re.compile(r"retired: code deleted in [0-9a-f]{7,40} \(coordinator \d{4}-\d{2}-\d{2}\)")


@dataclass(frozen=True)
class Source:
    label: str
    text: str
    commits: tuple[str, ...]
    attribution: str
    line: int | None = None
    section: str = ""
    references: tuple[str, ...] = ()


@dataclass
class Step:
    command: Command
    sources: list[str] = field(default_factory=list)


def subject_key(subject: str) -> str:
    return " ".join(subject.casefold().replace("’", "'").strip("` .").split())


def ledger_source(row: Row, history: list[Commit], blame: str | None) -> Source:
    subjects = [subject_key(ref) for ref in row.references if not SHA.fullmatch(ref)]
    hashes = [ref for ref in row.references if SHA.fullmatch(ref)]
    matching = {commit.sha for commit in history if any(commit.sha.startswith(ref) for ref in hashes)}
    for ref in subjects:
        exact = [commit.sha for commit in history if subject_key(commit.subject) == ref]
        if not exact and len(ref) >= 25:
            exact = [commit.sha for commit in history if any(
                subject_key(commit.subject).startswith(ref + suffix) for suffix in (",", ";", " (")
            )]
        if len(exact) == 1:
            matching.update(exact)
    if matching:
        owed = tuple(commit.sha for commit in history if commit.sha in matching)
        attribution = "ledger reference"
    elif hashes:
        owed = ()
        attribution = "unmatched ledger reference"
    elif blame:
        owed = (blame,)
        attribution = "ledger line history"
    else:
        owed = ()
        attribution = "no in-range attribution"
    return Source(row.label, row.text, owed, attribution, row.line, row.section, row.references)


def window(owed: tuple[str, ...], history: dict[str, Commit], since: str, head: str) -> dict | None:
    if not owed:
        return None

    def ancestor(base: str, tip: str) -> bool:
        pending = [tip]
        seen = set()
        while pending:
            sha = pending.pop()
            if sha == base:
                return True
            if sha in history and sha not in seen:
                seen.add(sha)
                pending.extend(history[sha].parents)
        return False

    # For a linear range, use the parent before the first owed commit and the
    # last owed commit. Fall back to the requested bounds for merged histories.
    first, last = owed[0], owed[-1]
    parents = history[first].parents
    candidate = parents[0] if parents else since
    base = candidate if all(ancestor(candidate, sha) for sha in owed) else since
    tip = last if all(ancestor(sha, last) for sha in owed) else head
    return {"base": base, "tip": tip, "commits": owed}


def make_plan(repo: Path, since: str, head: str, layout: str | None) -> dict:
    repo = Path(git(repo, "rev-parse", "--show-toplevel").strip())
    since, head = revision(repo, since), revision(repo, head)
    if git(repo, "merge-base", since, head).strip() != since:
        raise ValueError("--since must be an ancestor of the selected tip")
    ledger = git(repo, "show", f"{head}:{LEDGER}")
    layout = layout or detect_format(ledger)
    history = commits(repo, since, head)
    history_by_sha = {commit.sha: commit for commit in history}
    blame = ledger_attributions(repo, since, head) if history else {}
    sources = {}
    steps = {}
    unparsed = []
    no_check_owed = []
    notes = []

    def add(source_id: str, source: Source, cwd: str = "."):
        # A command the ledger retired in place is recorded as a note, not left for review as prose.
        retired = RETIRED.findall(source.text)
        commands, left = normalize(RETIRED.sub("", source.text), cwd, layout)
        sources[source_id] = asdict(source)
        if retired:
            notes.append({"source": source_id, "kind": "retired", "text": "; ".join(dict.fromkeys(retired))})
            left = re.sub(r"^(?:[\s,;.:()]|\b(?:and|then|run)\b)*$", "", left, flags=re.IGNORECASE)
        if not commands and not left and retired:
            return
        if not commands and not left:
            no_check_owed.append(source_id)
            return
        if left:
            kind = note_kind(source.text, left, layout, source.section, bool(commands))
            if kind:
                notes.append({"source": source_id, "kind": kind, "text": left})
            else:
                reason = "additional text needs review" if commands else "no recognized command"
                unparsed.append({"source": source_id, "reason": reason, "text": left})
        for command in commands:
            if layout == "rtdb" and command.argv[0] == "cargo" and command.cwd == ".":
                manifest = command.argv.index("--manifest-path") + 1 if "--manifest-path" in command.argv else None
                if manifest is None or not command.argv[manifest].startswith("rust/"):
                    command = replace(command, cwd="rust")
            if layout == "logkeeper" and command.argv[0] == "cargo" and command.cwd == ".":
                if "logkeeper-fuzz" in command.argv:
                    command = replace(command, cwd="fuzz")
            if layout == "logkeeper" and command.argv[0] == "crate-graph":
                command = replace(command, argv=("python3", "-I", "tools/crate-graph/crate-graph", *command.argv[1:]))
            # Repeated e2e scenarios retain the largest number of owed runs.
            key = replace(command, repeat=1)
            step = steps.setdefault(key, Step(command))
            if command.repeat > step.command.repeat:
                step.command = command
            if source_id not in step.sources:
                step.sources.append(source_id)

    # A row that names a commit is the current word on that commit's debt: its commands supersede the
    # commit's own Verify: trailer, which may name packages, targets or tests the row has since re-pointed or retired.
    naming = {}
    for row in read_ledger(ledger, layout):
        source = ledger_source(row, history, blame.get(row.line))
        if source.attribution == "ledger reference":
            for sha in source.commits:
                naming.setdefault(sha, []).append(f"ledger:{row.line}")
        add(f"ledger:{row.line}", source, row.cwd)
    superseded = []
    for commit in history:
        if commit.sha in naming and commit.trailers:
            superseded.append({"commit": commit.sha, "subject": commit.subject, "rows": naming[commit.sha],
                               "trailers": list(commit.trailers)})
            continue
        for index, trailer in enumerate(commit.trailers, 1):
            add(f"verify:{commit.sha}:{index}", Source(commit.subject, trailer, (commit.sha,), "Verify trailer"))

    groups = []
    ranges = {}
    number = 0
    for phase in PHASES:
        for step in steps.values():
            if step.command.phase != phase:
                continue
            number += 1
            found = {sha for source_id in step.sources for sha in sources[source_id]["commits"]}
            owed = tuple(sha for sha in history_by_sha if sha in found)
            if owed not in ranges:
                ranges[owed] = window(owed, history_by_sha, since, head)
            group = {
                "phase": phase,
                "range": ranges[owed],
                "includes_unattributed_debt": any(not sources[source_id]["commits"] for source_id in step.sources),
            }
            # Only group adjacent steps to preserve the ledger's order inside a phase.
            if not groups or any(groups[-1][key] != value for key, value in group.items()):
                groups.append({**group, "steps": []})
            groups[-1]["steps"].append({"number": number, **asdict(step.command), "sources": step.sources})
    return {
        "repo": str(repo), "format": layout, "since": since, "head": head,
        "commits_scanned": len(history), "groups": groups, "sources": sources, "unparsed": unparsed,
        "no_check_owed": no_check_owed, "notes": notes, "superseded_trailers": superseded,
    }


def inline(value: str) -> str:
    fence = "`" * (1 + max((len(run) for run in re.findall(r"`+", value)), default=0))
    return f"{fence} {value} {fence}" if "`" in value else f"`{value}`"


def quote_command(step: dict) -> str:
    def quote(arg: str) -> str:
        return f'"{arg}"' if REQUIRED_ARG.fullmatch(arg) else shlex.quote(arg)

    args = [*(["env", *step["env"]] if step["env"] else []), *step["argv"]]
    return " ".join(map(quote, args))


def markdown(plan: dict) -> str:
    def source_name(source_id: str) -> str:
        source = plan["sources"][source_id]
        if source["line"] is not None:
            return f"{LEDGER}:{source['line']}"
        return f"{source['commits'][0][:12]} Verify #{source_id.rsplit(':', 1)[-1]}"

    lines = [
        "# Verification plan", "", f"Repository {inline(plan['repo'])}", "",
        f"History {inline(plan['since'] + '..' + plan['head'])} ({plan['commits_scanned']} commits)", "",
        f"Ledger layout {inline(plan['format'])}", "",
        "Commit windows bound the attributed debt. The JSON report includes each source and its attribution.", "",
    ]
    for group in plan["groups"]:
        phase = group["phase"].capitalize()
        commit_range = group["range"]
        heading = "no in-range attribution"
        if commit_range:
            heading = f"{commit_range['base'][:12]}..{commit_range['tip'][:12]}"
        lines += [f"## {phase} ({heading})", ""]
        if commit_range:
            candidates = ", ".join(inline(sha[:12]) for sha in commit_range["commits"])
            lines += [f"Commits cited or inferred from ledger history {candidates}.", ""]
        if commit_range and group["includes_unattributed_debt"]:
            lines += ["This group also has debt without an in-range attribution.", ""]
        for step in group["steps"]:
            value = inline(quote_command(step))
            if step["cwd"] != ".":
                value += f" from {inline(step['cwd'])}"
            if step["repeat"] > 1:
                value += f" ×{step['repeat']}"
            source_names = ", ".join(inline(source_name(source_id)) for source_id in step["sources"])
            lines.append(f"{step['number']}. {value} ({source_names})")
        lines.append("")
    lines += ["## Check notes and prerequisites", ""]
    for note in plan["notes"]:
        lines.append(f"- {inline(source_name(note['source']))} ({note['kind']}) {inline(note['text'])}")
    if not plan["notes"]:
        lines.append("None.")
    lines += ["", "## No check owed", ""]
    for source_id in plan["no_check_owed"]:
        lines.append(f"- {inline(source_name(source_id))} {inline(plan['sources'][source_id]['text'])}")
    if not plan["no_check_owed"]:
        lines.append("None.")
    lines += ["", "## Superseded Verify trailers", ""]
    for entry in plan.get("superseded_trailers", []):
        rows = ", ".join(inline(f"{LEDGER}:{row.split(':', 1)[1]}") for row in entry["rows"])
        lines.append(f"- {inline(entry['commit'][:12])} {inline(entry['subject'])} (superseded by {rows})")
    if not plan.get("superseded_trailers"):
        lines.append("None.")
    lines += ["", "## Unparsed entries", ""]
    for note in plan["unparsed"]:
        location = inline(source_name(note["source"]))
        label = plan["sources"][note["source"]]["label"]
        label_text = f" {inline(label)}" if label else ""
        lines.append(f"- {location}{label_text} ({note['reason']}) {inline(note['text'])}")
    if not plan["unparsed"]:
        lines.append("None.")
    return "\n".join(lines) + "\n"


SHELL_RUNNER = '''
log_dir=${1:-verify-plan-logs}
mkdir -p -- "$log_dir"
log_dir=$(cd -- "$log_dir" && pwd)
log_dir=$(mktemp -d "$log_dir/run.XXXXXX")
printf '%s\\n' "Logs in $log_dir"

run_step() {
    number=$1 cwd=$2 repeat=$3
    shift 3
    log=$log_dir/$number.log
    printf '%s\\n' "[$number] $* ($log)"
    if (
        cd -- "$repo/$cwd" || exit "$?"
        printf '%s\\n' "cwd: $PWD" "command: $*"
        attempt=1
        while [ "$attempt" -le "$repeat" ]; do
            printf '%s\\n' "attempt $attempt of $repeat"
            "$@" || exit "$?"
            attempt=$((attempt + 1))
        done
    ) >"$log" 2>&1; then
        return 0
    else
        status=$?
        printf '%s\\n' "Step $number failed (exit $status). See $log" >&2
        return "$status"
    fi
}
'''


def shell(plan: dict) -> str:
    lines = ["#!/bin/sh", "set -eu", f"repo={shlex.quote(plan['repo'])}", SHELL_RUNNER]
    if plan["unparsed"]:
        lines.append(f"# Review the {len(plan['unparsed'])} unparsed entries in the Markdown or JSON plan.")
    if plan.get("notes"):
        lines.append("# Consult the plan for prerequisites and expected outcomes before running these steps.")
    for group in plan["groups"]:
        for step in group["steps"]:
            args = shlex.join([f"{step['number']:03}", step["cwd"], str(step["repeat"])])
            lines.append(f"run_step {args} {quote_command(step)}")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True, type=Path, help="Git repository or worktree")
    parser.add_argument("--since", required=True, help="exclusive start revision for the trailer history")
    parser.add_argument("--head", default="HEAD", help="tip revision for the ledger and history (default HEAD)")
    parser.add_argument("--format", choices=FORMATS, help="ledger format (default auto-detect)")
    parser.add_argument("--output-dir", type=Path, default=Path("."), help="report directory (default current directory)")
    parser.add_argument("--emit-sh", nargs="?", const=Path("verify-plan.sh"), type=Path, metavar="PATH",
                        help="write an optional runner under the report directory or at an absolute path")
    args = parser.parse_args()
    try:
        plan = make_plan(args.repo, args.since, args.head, args.format)
        args.output_dir.mkdir(parents=True, exist_ok=True)
        md = args.output_dir / "verify-plan.md"
        data = args.output_dir / "verify-plan.json"
        if args.emit_sh:
            runner = args.output_dir / args.emit_sh
            if len({file.resolve() for file in (md, data, runner)}) != 3:
                raise ValueError("the script path must differ from the report paths")
            runner.write_text(shell(plan), encoding="utf-8")
            runner.chmod(runner.stat().st_mode | 0o111)
        md.write_text(markdown(plan), encoding="utf-8")
        data.write_text(json.dumps(plan, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    except (OSError, ValueError) as error:
        parser.exit(1, f"plan.py: {error}\n")
    print(f"Wrote {md} and {data} ({len(plan['unparsed'])} unparsed entries)")
    if args.emit_sh:
        print(f"Wrote {runner}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
