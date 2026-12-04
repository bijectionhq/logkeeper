#!/usr/bin/env python3
"""Find retired Logkeeper paths and API names in tracked Markdown and Rust comments."""

import re
import subprocess
from bisect import bisect_right
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]

# Pinned designs, reports, and cutover records. Keep their source-era vocabulary.
HISTORICAL_FILES = {
    "AGY-QUESTIONS.md",
    "docs/design-issues-2026-12-02.md",
    "docs/endgame/00-guarantees.md",
    "docs/endgame/1-readiness-and-simulation.md",
    "docs/endgame/2-log-segments-and-keeper-pool.md",
    "docs/endgame/3-storage-engine.md",
    "docs/endgame/4-liveness-routing-and-reads.md",
    "docs/endgame/5-security-tenancy-and-elastic-cells.md",
    "docs/endgame/README.md",
    "docs/endgame/SPEC-r4-authority.md",
    "verification/measure/HEAD-TO-HEAD-AUTH.md",
    "verification/measure/HEAD-TO-HEAD.md",
    "verification/measure/RESULTS.md",
    "verification/target-journal.md",
    "verification/writer-driven-endgame.md",
}
HISTORICAL_DIRECTORIES = ("docs/endgame/drafts/", "tools/crate-graph/")
STUDY_119 = {
    "verification/119-stream-journal/EXPECTED.md",
    "verification/119-stream-journal/README.md",
}

RETIRED = re.compile(
    r"(?<!futures::)(?<!futures_util::)\bstream::"
    r"|\bnext::|\bsigned_logkeeper::|\bjournal_contract::"
    r"|\blogkeeper_contract::log\b|\blogkeeper_history::kernel\b"
    r"|\b(?:src/stream|contract/src/next)(?:/|\b)"
    r"|\b(?:LogError|LogResult|LogApi|set_root_fetch)\b"
    r"|(?P<unavailable>\bUnavailable\b)"
    r"|\bNext::Cold\b|\bNext::End\s*\{"
    r"|\bEnd\s*\{[^{}]*?\b(?:successor|lost)\s*(?=[:,}])"
    r"|(?<!contract/)\btests/log\.rs\b|(?<!rust/crates/logkeeper/)\bsrc/log\.rs\b"
    r"|\b(?:keeper/src/core|reference|testkit/src/conformance/log)\.rs\b"
    r"|(?<!net/src/)\btransport\.rs\b|(?<!proto/src/)\bkwire/"
)
# The keeper wire, key home and RTDB adapter still use their own error variants.
CURRENT_UNAVAILABLE = re.compile(
    r"\b(?:SegRefusal|SegmentKeyError|DbLogError|keyhome::Error)::\s*$"
)
KEYHOME_UNAVAILABLE = re.compile(r"\bError::\s*$")

RUST_TOKEN = re.compile(
    r"(?P<comment>//[^\n]*|/\*)"  # Strings and character literals can contain comment delimiters.
    r'|r(?P<hashes>#{0,255})".*?"(?P=hashes)'
    r'|"(?:\\.|[^"\\])*"'
    r"|'(?:\\(?:u\{[\da-fA-F_]+\}|x[\da-fA-F]{2}|.)|[^'\\\n])'",
    re.DOTALL,
)
BLOCK_DELIMITER = re.compile(r"/\*|\*/")
NON_NEWLINE = re.compile(r"[^\n]")
HEADING = re.compile(r"^(#{2,6}) (.*)")
TABLE_SEPARATOR = re.compile(r"(?<!\\)\|")


def rust_comments(source):
    """Keep comments at their original offsets and blank everything else."""
    result = []
    offset = 0
    while token := RUST_TOKEN.search(source, offset):
        start, end = token.span()
        result.append(NON_NEWLINE.sub(" ", source[offset:start]))
        if token["comment"] == "/*":
            depth = 1
            for delimiter in BLOCK_DELIMITER.finditer(source, end):
                depth += 1 if delimiter[0] == "/*" else -1
                if depth == 0:
                    end = delimiter.end()
                    break
            else:
                end = len(source)
        fragment = source[start:end]
        if token["comment"]:
            # Treat comment leaders as whitespace so a split field list still matches.
            fragment = "  " + re.sub(r"(?m)^(\s*)\*", r"\1 ", fragment[2:])
            if fragment.startswith(("  /", "  !")):
                fragment = "   " + fragment[3:]
            result.append(fragment)
        else:
            result.append(NON_NEWLINE.sub(" ", fragment))
        offset = end
    result.append(NON_NEWLINE.sub(" ", source[offset:]))
    return "".join(result)


def markdown_text(path, source):
    """Blank historical sections and the old-name columns of migration tables."""
    top = sub = detail = ""
    for line in source.splitlines(keepends=True):
        heading = HEADING.match(line)
        if heading:
            level, title = heading.groups()
            if level == "##":
                top, sub, detail = title, "", ""
            elif level == "###":
                sub, detail = title, ""
            elif level == "####":
                detail = title

        table_columns = 0
        historical = False
        if path == "VERIFY-DEBT.md":
            historical = line.lstrip().startswith("|")
        elif path == "docs/endgame/DECISIONS.md":
            historical = bool(top)
        elif path == "docs/endgame/CODEX-TASKS.md":
            historical = top == "Later (do not start yet)" or bool(re.match(r"G(?:[1-9]|10) ", top))
        elif path == "docs/CRATE-GRAPH.md":
            historical = (
                bool(re.match(r"[0-9]\. ", top))
                or sub.startswith(("10.5 ", "10.6 ", "10.8 "))
                or (sub.startswith("10.9 ") and detail == "Historical RTDB import snapshot")
            )
            if sub.startswith("10.9 "):
                # The defining-paths table includes an old module and old item names.
                table_columns = 2 if len(TABLE_SEPARATOR.split(line)) == 5 else 1
        elif path == "docs/endgame/API-v1.md":
            historical = top.startswith("7. ") or sub.startswith(("8.1 ", "8.2 "))
            if top.startswith("1. ") or sub.startswith("5.1 "):
                table_columns = 1

        if historical:
            yield NON_NEWLINE.sub(" ", line)
        elif table_columns and line.startswith("|"):
            separators = list(TABLE_SEPARATOR.finditer(line))
            if len(separators) > table_columns:
                end = separators[table_columns].start()
                yield " " * end + line[end:]
            else:
                yield line
        else:
            yield line


def main():
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "*.md", "*.rs"], cwd=ROOT, text=True
    ).split("\0")
    hits = 0
    for path in sorted(set(tracked) - {""}):
        file = ROOT / path
        if (
            path in HISTORICAL_FILES
            or path.startswith(HISTORICAL_DIRECTORIES)
            or file.name.startswith("CHANGELOG")
            or not file.is_file()
        ):
            continue
        source = file.read_text(encoding="utf-8")
        if path.endswith(".rs"):
            live = rust_comments(source)
        else:
            live = "".join(markdown_text(path, source))
        newlines = [match.start() for match in re.finditer("\n", source)]
        for match in RETIRED.finditer(live):
            if match["unavailable"] and (
                path in STUDY_119 or CURRENT_UNAVAILABLE.search(live, 0, match.start())
                or (
                    path.startswith("keyhome/")
                    and KEYHOME_UNAVAILABLE.search(live, 0, match.start())
                )
            ):
                continue
            line = bisect_right(newlines, match.start())
            end = newlines[line] if line < len(newlines) else len(source)
            start = newlines[line - 1] + 1 if line else 0
            print(f"{path}:{line + 1}: {source[start:end].strip()}")
            hits += 1
    print(f"stale refs: {hits} live {'hit' if hits == 1 else 'hits'}")
    return int(hits != 0)


if __name__ == "__main__":
    raise SystemExit(main())
