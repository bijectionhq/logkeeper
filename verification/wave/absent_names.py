#!/usr/bin/env python3
"""Check the retired paths and source names listed in kernel README section E."""

import argparse
from fnmatch import fnmatchcase
import re
import subprocess

from gates import ROOT


STREAM = "src/stream/*"
KEEPER = "src/stream/keeper/*"
WRITER = "src/stream/writer/*"
REPAIR = ("src/stream/repair.rs", "src/stream/repair/*")
HISTORY = "history/src/*"
CONTRACT = "contract/src/*"
LEAN = "verification/lean/Logkeeper/*"
TLA = "verification/119-stream-journal/*"
TJ = "verification/target-journal.md"
RUST = (STREAM, HISTORY, CONTRACT)


def paths(*patterns):
    return patterns, None


def text(pattern, *in_files):
    return in_files, re.compile(pattern, re.MULTILINE)


def names(symbols, *in_files):
    return text(r"\b(?:" + "|".join(map(re.escape, symbols.split())) + r")\b", *in_files)


# Shared terms live in the scope that historically used them. For example,
# `Checkpoint` also names a retained durability mechanism and `head` is a new verb.
RETIRED = {
    "E1": (paths("src/stream/timed.rs", "src/stream/keeper/timed*", "src/stream/writer/timed.rs",
                 "src/stream/transport/timed_original.rs"),
           names("Timed StageOriginal LKSTAGED timed_original_capacity", *RUST)),
    "E2": (names("rtdb_image service_scope", STREAM),
           names("deployment cell", "src/stream/transport/timed_original.rs")),
    "E3": (paths("src/stream/clock.rs", "src/stream/writer/clock.rs"),
           names("SampleClock QuorumClock clock_queries", *RUST)),
    "E4": (paths("src/stream/writer/opening.rs", "history/src/opening*", "contract/src/key.rs",
                 "verification/opening-range/RangeTransfer.tla"),
           names("open_keyed namespace_genesis StreamKey OpeningClaim binding_bytes", *RUST),
           text(r"\bGenesis::keyed\b|\bfn keyed\(", HISTORY, CONTRACT)),
    "E5": (names("MarkReplay ReplayBookmark trim_with_bookmark mark_replay bookmark", *RUST),),
    "E6": (names("observed_head published_prefix published_head confirm_writer_head ObservedHead HeadShare", *RUST),
           text(r"\bfn head\(\s*&self\s*,\s*\w+\s*:\s*StreamId\s*\)", CONTRACT, WRITER)),
    "E7": (names("Close Delete CloseSelection close_selected close_at delete_stream Deleted tombstone", *RUST),
           text(r"\bfn (?:close|delete)\(\s*&self\s*,\s*\w+\s*:\s*StreamId\s*[,)]", CONTRACT, WRITER)),
    "E8": (names("deletions rotating_deletions erased", KEEPER, WRITER),),
    "E9": (names("verified_failure_domains preserves_failure_domains", *RUST),),
    "E10": (names("verified_ensemble", *RUST),),
    "E11": (names("SealPolicy with_seal_policy", *RUST),),
    "E12": (text(r"\bHistory::consistency\b|\bfn consistency\(", WRITER),
            names("Consistency", "src/stream/kwire/*", "src/stream/wire.rs")),
    "E13": (text(r"\b(?:struct|enum|type) Checkpoint\b", HISTORY),),
    "E14": (paths("src/stream/keeper/restore.rs"), names("Damaged Restore restore_damaged Restorations", KEEPER),
            text(r"\b(?:stream\.damaged|scrub_marks)\b", KEEPER)),
    "E15": (names("QUARANTINE LKQUAR01", KEEPER),),
    "E16": (paths("src/stream/keeper/admission.rs"),
            names("may_admit valid_reconfigure", KEEPER),
            text(r"\bStatement::Admission\b|\bround::admission\b|\badmission\s*:", *RUST),
            text(r"\bfn probe\(", "src/stream/writer/reconfigure.rs")),
    "E17": (text(r"\bStatement::(?:Head|Link)\b|logkeeper/link-commit", *RUST),
            names("may_sign_head may_sign_link", *RUST)),
    "E18": (names("check_epoch", HISTORY, WRITER),
            text(r"\bstruct Leaf\b[^}]*\b(?:stream|at|writer_epoch|timing)\s*:", HISTORY)),
    "E19": (text(r"\bLinkKind::(?:Enroll|Retire)\b|\bWriter::(?:enroll|retire)\b", *RUST),
            names("journal_link", *RUST)),
    "E20": (text(r"\bstruct Member\b[^}]*\battestation\s*:", HISTORY),),
    "E21": (text(r"\b(?:Refusal|Chosen)::Stale\b|\bchain::stale\b|\bStream::learn\b", *RUST),
            text(r"\b(?:struct|enum) Seal\b[^}]*\bchain_head\s*:", *RUST)),
    "E22": (names("current_fence", STREAM), names("Check", "src/stream/kwire/*", "src/stream/wire.rs")),
    "E23": (paths("src/stream/writer/recovery.rs", "src/stream/proposer/recovery.rs"),
            names("Election Recovery SyncLane", WRITER, "src/stream/proposer/*")),
    "E24": (paths("src/stream/writer/decision.rs"),),
    "E25": (names("publication_cut sync_head_valid cut_link", *RUST),
            text(r"\(\s*head\s*,\s*chain_head\s*\)", STREAM)),
    "E26": (text(r"\bsleep\(\s*(?:Duration::from_millis\()?20\b", "src/stream/writer/reconfigure.rs"),),
    "E27": (text(r"\bSlot::(?:First|Second|Third)\b|\[(?:KeeperId|Member);\s*3\]|\bQUORUM\s*=\s*2\b|\bMAX_SHARES\s*:\s*\w+\s*=\s*3\b", *RUST),
            names("CERTIFICATE_SIGNERS", *RUST), text(r"\bFin\s+3\b", LEAN)),
    "E28": (names("rebalance HealthyMove", STREAM),),
    "E29": (names("ATTEMPTS repair_stream idleness", *REPAIR),
            text(r"\bwriter\s*:\s*(?:Arc<)?Writer\b", *REPAIR)),
    "E30": (names("idle_after_secs", STREAM, "deploy/*"),),
    "E31": (names("stream_quota_bytes", *RUST, "deploy/*"),),
    "E32": (paths("contract/src/state.rs"), text(r"\bModel::(?:step|matches)\b", CONTRACT)),
    "E33": (text(r"\bthrough\s*==\s*u64::MAX\b|\bFull\s*\{[^}]*\bfloor\b", *RUST),),
    "E34": (text(r"\bF_FULLFSYNC\b[^}]*\.or_else\(", KEEPER),
            names("Fsync", "deploy/*")),  # Testing builds retain Fsync.
    "E35": (text(r"\bCreate\s*\{[^}]*\broster\b|\bJoin\s*\{[^}]*\bauthority\b", STREAM),),
    "E36": (text(r"\bStatement::Admission\b", *RUST),),
    "E37": (paths("verification/118-holds-vs-grace/*"), text(r"^#+ .*Writer takeover\b", TJ)),
    "E38": (paths("verification/lean/Logkeeper/Legacy/*", "verification/lean/Logkeeper/StreamReplacement.lean"),
            text(r"\bKernel\.Step\b", "verification/lean/Logkeeper/JournalRefinement.lean"),
            text(r"\breplacement\b", "verification/119-stream-journal/run.py",
                 "verification/119-stream-journal/StreamJournal.tla")),
    "E39": (names("RoundPublicationOrder round_publication_events publication_events", LEAN, "verification/link/*"),),
    "E40": (paths("verification/119-stream-journal/WALBridge.lean"),),
    "E41": (text(r"\bRun one repairer\b", TJ),),
    "E42": (paths("history/src/grant.rs", "src/stream/writer/grants.rs", "verification/119-stream-journal/OrderedGrants.tla",
                  "verification/119-stream-journal/RecoveryBallot.tla"),
            names("WriterGrant GrantChange GrantTransition Stabilize Grant Prepare", *RUST)),
    "E43": (names("FinishPublication recover_published_prefix historical_published_cut read_historical_record", *RUST),),
    "E44": (names("new_proposer", WRITER),),
    "E45": (names("may_create", KEEPER), text(r"\bmay_discard\(\s*member_of_tip\b", KEEPER),
            text(r"\bverify_authority\(", "src/stream/keeper/kernel.rs", "src/stream/keeper/engine.rs")),
}


def tracked_files():
    output = subprocess.check_output(("git", "ls-files", "-z"), cwd=ROOT, text=True)
    return tuple(file for file in output.split("\0") if file and (ROOT / file).is_file())


def violations(files):
    sources = {}
    for number, checks in RETIRED.items():
        for patterns, pattern in checks:
            for file in files:
                if not any(fnmatchcase(file, path) for path in patterns):
                    continue
                if pattern is None:
                    yield f"{number} {file}"
                    continue
                if file not in sources:
                    sources[file] = (ROOT / file).read_text(encoding="utf-8", errors="replace")
                source = sources[file]
                for match in pattern.finditer(source):
                    line = source.count("\n", 0, match.start()) + 1
                    yield f"{number} {file}:{line} {match[0].splitlines()[0]}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list", action="store_true", help="list the checks without inspecting the working tree")
    if parser.parse_args().list:
        for number, checks in RETIRED.items():
            print(f"{number} {len(checks)} check(s)")
        return 0
    matches = tuple(violations(tracked_files()))
    if matches:
        print("\n".join(matches))
        return 1
    print(f"{len(RETIRED)} retirement entries checked")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
