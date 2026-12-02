#!/usr/bin/env python3
"""Run a Logkeeper kernel workstream gate and write its evidence."""

import argparse
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import time

from gates import Command, GATES, ROOT, command_list


WAVE = Path(__file__).resolve().parent
HEAVY = Path.home() / "code/lk-kernel-wave/heavy.sh"
TEST_SUMMARY = re.compile(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; "
                          r"\d+ ignored; (\d+) measured", re.MULTILINE)
PASSED_TEST = re.compile(r"^test (\S+) \.\.\. ok$", re.MULTILINE)
VERUS_CONTROL = re.compile(r"^(\w+) ([\w-]+): \d+ verified, [1-9]\d* expected diagnostic\(s\)$", re.MULTILINE)


def git(*args):
    return subprocess.check_output(("git", *args), cwd=ROOT, text=True).strip()


def expand(value, sha, logs):
    if value == "$SHA":
        return sha
    if logs is not None and value.startswith("$GATE_LOGS/"):
        return str(logs / value.removeprefix("$GATE_LOGS/"))
    if value in ("$RTDB_ROOT", "$LOGKEEPER_RTDB_GATE"):
        return os.environ.get(value[1:]) or value
    return value


def invocation(command, sha, logs=None):
    argv = tuple(expand(arg, sha, logs) for arg in command.argv)
    if command.heavy and HEAVY.is_file():
        argv = (str(HEAVY), *argv)
    env = tuple((key, expand(value, sha, logs)) for key, value in command.env)
    return argv, expand(command.cwd, sha, logs), env


def describe(argv, cwd, env):
    assignments = tuple(f"{key}={value}" for key, value in env)
    command = shlex.join((*assignments, *argv))
    return command if cwd == "." else f"cd {shlex.quote(cwd)} && {command}"


def verdict(command, code, output):
    if code != command.exit_code:
        return f"expected exit {command.exit_code}, got {code}"
    if command.output is not None and not re.search(command.output, output, re.MULTILINE):
        return f"missing expected output {command.output!r}"
    if command.cargo_test:
        # Binaries and doctests may legitimately contain no tests. The command
        # must still actually run at least one test, even if some suites are empty.
        summaries = TEST_SUMMARY.findall(output)
        if not any(int(count) for summary in summaries for count in summary):
            return "Cargo ran zero tests or emitted no test summary"
    if command.required_tests:
        passed = {name.rsplit("::", 1)[-1] for name in PASSED_TEST.findall(output)}
        missing = [test for test in command.required_tests if test not in passed]
        if missing:
            return f"required tests did not pass: {', '.join(missing)}"
    if command.required_controls:
        rejected = {(area, word) for area, name in VERUS_CONTROL.findall(output)
                    for word in re.split(r"[-_]", name.upper())}
        missing = [f"{area}/{name}" for area, name in command.required_controls if (area, name) not in rejected]
        if missing:
            return f"required controls did not report their declared failures: {', '.join(missing)}"
    return ""


def execute(argv, cwd, env, command, log):
    env = {**os.environ, **dict(env)}
    # Keep libtest text predictable even when the caller normally forces color.
    env["CARGO_TERM_COLOR"] = "never"
    try:
        if command.heavy and shutil.disk_usage(Path.home()).free < 30 * 1024**3:
            raise OSError("less than 30 GiB free under the home directory")
        with log.open("wb") as output:
            with subprocess.Popen(argv, cwd=ROOT / cwd, env=env, stdin=subprocess.DEVNULL,
                                  stdout=output, stderr=subprocess.STDOUT,
                                  start_new_session=True) as process:
                try:
                    return process.wait(timeout=command.timeout), ""
                except (KeyboardInterrupt, subprocess.TimeoutExpired) as error:
                    try:
                        os.killpg(process.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait()
                    if isinstance(error, KeyboardInterrupt):
                        raise
                    return process.returncode, f"timed out after {command.timeout}s"
    except OSError as error:
        log.write_text(f"{error}\n", encoding="utf-8")
        return None, str(error)


def cell(value):
    return str(value).replace("|", "\\|").replace("\n", " ")


def write_evidence(path, label, sha, logs, status, rows, dirty):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, delete=False) as report:
        report.write(f"# {label} gate\n\n"
                     f"- Commit: `{sha}`\n"
                     f"- Host: `{socket.gethostname().split('.')[0]}`\n"
                     f"- Result: **{status}**\n"
                     f"- Logs: `{logs.relative_to(ROOT)}/`\n")
        if dirty:
            report.write("- Worktree had local changes at gate start.\n")
        report.write("\n| Command | Exit | Duration | Outcome | Log |\n"
                     "| --- | ---: | ---: | --- | --- |\n")
        for display, code, duration, problem, log in rows:
            exit_code = "—" if code is None else code
            report.write(f"| `{cell(display)}` | {exit_code} | {duration:.2f} s | "
                         f"{cell(problem) or 'pass'} | `{log.name}` |\n")
    Path(report.name).replace(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workstream", choices=GATES)
    parser.add_argument("step", nargs="?", default="")
    parser.add_argument("--list", action="store_true", help="print the resolved commands without running them")
    args = parser.parse_args()
    steps = GATES[args.workstream]
    if args.step not in steps:
        parser.error(f"steps for {args.workstream}: {', '.join(step or '(default)' for step in steps)}")
    commands = command_list(args.workstream, args.step)
    sha = git("rev-parse", "HEAD")
    if args.list:
        for command in commands:
            argv, cwd, env = invocation(command, sha)
            print(describe(argv, cwd, env))
        return 0

    label = "-".join(part for part in (args.workstream, args.step) if part)
    evidence = WAVE / "evidence" / f"{label}.md"
    dirty = git("status", "--porcelain")
    log_parent = WAVE / ".results" / args.workstream / sha
    log_parent.mkdir(parents=True, exist_ok=True)
    logs = Path(tempfile.mkdtemp(prefix=f"{label}-", dir=log_parent))
    rows = []
    status = "interrupted"
    try:
        for index, command in enumerate(commands, 1):
            argv, cwd, env = invocation(command, sha, logs)
            display = describe(argv, cwd, env)
            log = logs / f"{index:02}.log"
            print(f"[{index}/{len(commands)}] {display}", flush=True)
            started = time.monotonic()
            code, problem = execute(argv, cwd, env, command, log)
            duration = time.monotonic() - started
            problem = problem or verdict(command, code, log.read_text(encoding="utf-8", errors="replace"))
            rows.append((display, code, duration, problem, log))
            print(f"  {problem or 'pass'} ({duration:.2f} s) — {log.relative_to(ROOT)}", flush=True)
            if problem and command.prerequisite:
                break
        if git("rev-parse", "HEAD") != sha:
            status = "failed (HEAD changed during the gate)"
        else:
            status = "failed" if any(row[3] for row in rows) else "passed"
    except KeyboardInterrupt:
        pass
    finally:
        write_evidence(evidence, label, sha, logs, status, rows, dirty)
        print(f"{label}: {status}; evidence: {evidence.relative_to(ROOT)}", flush=True)
    return 0 if status == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
