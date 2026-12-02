#!/usr/bin/env python3
"""Run Study 119 and reject failures outside their designated checks."""

import argparse
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT.parent))
from check_journal_wire import main as check_wire
from study_tools import (
    check_lean_mutation,
    check_lean_theorems,
    check_tla,
    command_in,
)

LEAN = ROOT.parent / "lean"
LAKE = Path.home() / ".elan/bin/lake"
STUDY_117 = ROOT.parent / "117-shared-wal"
JAVA = Path("/Users/sachaichbiah/cycle3/jdk/Contents/Home/bin/java")
TLC = Path("/Users/sachaichbiah/cycle3/tools/formal/tla-1.7.4/tla2tools.jar")

RULES = (
    "CreateGuard", "SealOrder", "SealHolder", "SyncPromise", "SyncRetainsCommit",
    "SyncComplete", "AppendPromise", "AppendSynced", "AppendCondition", "AppendRetry",
    "TrimEpoch", "TrimCommit", "CheckPure", "ReadFloor", "ReadExact", "DeleteTerminal",
)
PROTOCOL = (
    "KeeperBounds", "CommittedPrefix", "QuorumCommit", "ServedSeal", "WinnerRank", "HeadLinearizable",
    "RecoverableAfterLoss", "BothSurvivorsAfterRepair", "LearnerExcluded", "ReplyDurable", "ExactDemux",
)
WAL = ("ReplyDurable", "ExactDemux")
RECONFIGURE = ("NoFork", "HeadsConsistent", "SurvivorCertifiedCommitted", "TwoCopiesAfterChange",
               "JoinerHoldsHistory")
TAKEOVER = ("NoFork", "NoCommittedFenced", "TwoCopiesAfterChange")
ENDGAME = ("reconfigure", "takeover")
ENDGAME_TIMEOUT = 3600
BASELINES = {
    "rules": (*RULES, "KeeperBounds"),
    "rank": ("WinnerRank",),
    "protocol": (*RULES, *PROTOCOL),
    "wal": WAL,
    "handoff": (*RULES, "DelayedAppendAlreadyCommitted"),
    "retention": (*RULES, "KeeperBounds", "RetentionReadCommitted"),
    "capacity": (*RULES, "KeeperBounds", "DiscardSafe", "CapacityDuplicate"),
    "replacement": (*RULES, "KeeperBounds", "StaleRouteRefused", "OneEnsembleAuthority",
                    "LearnerAfterSurvivors", "LearnerCannotAppend", "PublishedOnSurvivors",
                    "ReplacementDurability", "ReplacementCommittedPrefix",
                    "ReplacementFencesOldAppends", "ReplacementReadExact"),
    "reconfigure": RECONFIGURE,
    "takeover": TAKEOVER,
}
WITNESSES = (
    ("protocol", "NoProtocolWitness"),
    ("protocol", "NoNonWriterWitness"),
    ("wal", "NoWalWitness"),
    ("handoff", "NoDelayedAppendWitness"),
    ("retention", "NoTrimReadWitness"),
    ("capacity", "NoCapacityDiscardWitness"),
    ("capacity", "NoCapacityUncertainWitness"),
    ("capacity", "NoTooLargeWitness"),
    ("replacement", "NoSplitInstallWitness"),
    ("replacement", "NoReplacementRecoveryWitness"),
    ("replacement", "NoSecondLossWitness"),
    ("replacement", "NoNewEnsembleWriteWitness"),
    ("reconfigure", "NoReconfigureWitness"),
    ("reconfigure", "NoPiggybackWitness"),
    ("takeover", "NoAdoptionWitness"),
    ("takeover", "NoFencedWitness"),
)
CONTROLS = (
    ("rules", "recreate", "CreateGuard"),
    ("rules", "seal-lower", "SealOrder"),
    ("rules", "seal-tie", "SealHolder"),
    ("rules", "sync-promise", "SyncPromise"),
    ("rules", "sync-truncate", "SyncRetainsCommit"),
    ("rules", "sync-incomplete", "SyncComplete"),
    ("rules", "append-promise", "AppendPromise"),
    ("rules", "append-unsynced", "AppendSynced"),
    ("rules", "append-gap", "AppendCondition"),
    ("rules", "append-conflict", "AppendCondition"),
    ("rules", "append-retry", "AppendRetry"),
    ("rules", "trim-epoch", "TrimEpoch"),
    ("rules", "trim-above", "TrimCommit"),
    ("rules", "trim-above", "KeeperBounds"),
    ("rules", "check-mutates", "CheckPure"),
    ("rules", "read-below", "ReadFloor"),
    ("rules", "read-uncommitted", "ReadExact"),
    ("rules", "delete-forgets", "DeleteTerminal"),
    ("rank", "last-entry", "WinnerRank"),
    ("protocol", "single-accept", "QuorumCommit"),
    ("protocol", "uncommitted-watermark", "CommittedPrefix"),
    ("protocol", "empty-rejoin", "RecoverableAfterLoss"),
    ("protocol", "skip-repair", "BothSurvivorsAfterRepair"),
    ("protocol", "seal-short", "ServedSeal"),
    ("protocol", "stale-head", "HeadLinearizable"),
    ("protocol", "learner-votes", "LearnerExcluded"),
    ("wal", "early-wal-reply", "ReplyDurable"),
    ("wal", "cross-frontier", "ReplyDurable"),
    ("wal", "wrong-stream", "ExactDemux"),
    ("retention", "read-uncommitted", "RetentionReadCommitted"),
    ("capacity", "discard-minority", "DiscardSafe"),
    ("capacity", "discard-uncertain", "DiscardSafe"),
    ("capacity", "charge-duplicate", "CapacityDuplicate"),
    ("replacement", "stale-route", "StaleRouteRefused"),
    ("replacement", "count-wrong-route", "OneEnsembleAuthority"),
    ("replacement", "early-learner-install", "LearnerAfterSurvivors"),
    ("replacement", "learner-append", "LearnerCannotAppend"),
    ("replacement", "skip-repair", "PublishedOnSurvivors"),
    ("replacement", "append-promise", "ReplacementFencesOldAppends"),
    ("replacement", "read-uncommitted", "ReplacementReadExact"),
    ("reconfigure", "no-barrier", "JoinerHoldsHistory"),
    ("reconfigure", "sign-tail", "HeadsConsistent"),
    ("reconfigure", "head-old-link", "HeadsConsistent"),
    ("takeover", "seal-ignores-chain-tail", "NoFork"),
)
GAPS = (
    ("protocol", "writer-known-only", "HeadLinearizable"),
    ("protocol", "none", "BothSurvivorsAfterLoss"),
    ("handoff", "seal-observed-only", "DelayedAppendAlreadyCommitted"),
    ("takeover", "link-outgoing-only", "NoFork"),
    ("takeover", "seal-chain-head-only", "NoFork"),
)

KERNEL_BASELINES = {
    "stale-proposer": ("KernelSealCovers",),
    "departed-promises": ("KernelSealCovers",),
    "end-then-repair": ("KernelEndIsTerminal", "KernelEndRefusalLegal"),
    "five-keeper-2-2-1": ("KernelZoneSurvives", "KernelZoneCanWrite"),
    "ballot-promises": ("KernelPromiseStable", "KernelAcceptBound", "KernelFenceWitnessed",
                        "KernelCustodyQuiet", "KernelCustodyConfined"),
    "guarded-seal": ("KernelGuardedWriterNotFenced", "KernelGuardedReady",
                     "KernelGuardedSealCovers", "KernelGuardedRetry"),
    "withhold-fenced": ("KernelNoCommittedFenced",),
    "leaves-below-floor": ("KernelJoinerHoldsHistory",),
    "stale-reader-after-move": ("KernelReadCommitted", "KernelReadCoversAck", "KernelLinearizableCut"),
    "stale-discard": ("KernelDiscardOnlyRemoved",),
    "wipe-then-recreate": ("KernelWipeIsUnavailable",),
    "weak-fairness": (),
}
KERNEL_WITNESSES = (
    ("stale-proposer", "NoKernelStaleSeal"),
    ("stale-proposer", "NoKernelSealExpansion"),
    ("departed-promises", "NoKernelDepartedRefusal"),
    ("departed-promises", "NoKernelStaleSeal"),
    ("end-then-repair", "NoKernelEndRepair"),
    ("end-then-repair", "NoKernelEndConflict"),
    ("end-then-repair", "NoKernelWrongEndRefused"),
    ("five-keeper-2-2-1", "NoKernelZoneMove"),
    ("ballot-promises", "NoKernelFullBallot"),
    ("guarded-seal", "NoKernelShortGuardSeal"),
    ("guarded-seal", "NoKernelLongGuardSeal"),
    ("withhold-fenced", "NoKernelFencedWithheld"),
    ("withhold-fenced", "NoKernelUncertainAdopted"),
    ("leaves-below-floor", "NoKernelLeafMove"),
    ("leaves-below-floor", "NoKernelLeafRefusal"),
    ("stale-reader-after-move", "NoKernelVerifiedRead"),
    ("stale-reader-after-move", "NoKernelFreshHead"),
    ("stale-discard", "NoKernelStaleDiscard"),
    ("wipe-then-recreate", "NoKernelWipeRecreate"),
    ("weak-fairness", "NoKernelFairProgress"),
)
KERNEL_CONTROLS = (
    ("stale-proposer", "seal-skips-named", "KernelNoFork"),
    ("stale-proposer", "departed-promises", "KernelNoFork"),
    ("departed-promises", "departed-promises", "KernelNoFork"),
    ("end-then-repair", "record-after-end", "KernelEndIsTerminal"),
    ("end-then-repair", "second-end", "KernelEndIsTerminal"),
    ("end-then-repair", "end-ignores-size", "KernelEndIsTerminal"),
    ("end-then-repair", "end-spurious-refusal", "KernelEndRefusalLegal"),
    ("five-keeper-2-2-1", "domain-blind", "KernelZoneSurvives"),
    ("ballot-promises", "promise-ignores-proposal", "KernelPromiseStable"),
    ("ballot-promises", "promise-ignores-tenure", "KernelPromiseStable"),
    ("ballot-promises", "promise-ignores-identity", "KernelPromiseStable"),
    ("ballot-promises", "accept-epoch-identity-only", "KernelAcceptBound"),
    ("ballot-promises", "accept-ignores-transport", "KernelAcceptBound"),
    ("ballot-promises", "fence-echoes-request", "KernelFenceWitnessed"),
    ("ballot-promises", "no-quiet-guard", "KernelCustodyQuiet"),
    ("ballot-promises", "custody-appends", "KernelCustodyConfined"),
    ("guarded-seal", "writer-ignores-guard", "KernelGuardedWriterNotFenced"),
    ("guarded-seal", "writer-clips-guard", "KernelGuardedWriterNotFenced"),
    ("guarded-seal", "writer-raises-guard", "KernelGuardedReady"),
    ("guarded-seal", "guarded-retry-waits", "KernelGuardedRetry"),
    ("withhold-fenced", "no-withhold", "KernelNoCommittedFenced"),
    ("withhold-fenced", "fence-in-flight", "KernelNoCommittedFenced"),
    ("leaves-below-floor", "early-admission", "KernelJoinerHoldsHistory"),
    ("stale-reader-after-move", "reader-skips-named", "KernelReadCoversAck"),
    ("stale-reader-after-move", "read-accepted-tail", "KernelReadCommitted"),
    ("stale-discard", "discard-by-cut", "KernelDiscardOnlyRemoved"),
    ("wipe-then-recreate", "create-ignores-key", "KernelNoFork"),
    ("wipe-then-recreate", "wipe-keeps-key", "KernelNoFork"),
)
KERNEL_TEMPORAL_CONTROLS = (
    ("unfair-seal", "KernelSealCompletes"),
    ("unfair-abort", "KernelMoveAborts"),
)


def tla(scenario, name, laws, fault="none", expected=None):
    check_tla(ROOT, "StreamJournal", name, "Spec",
              {"Scenario": f'"{scenario}"', "Fault": f'"{fault}"'},
              tuple(("INVARIANT", law) for law in laws), expected=expected,
              timeout=ENDGAME_TIMEOUT if scenario in ENDGAME else 60)


def kernel_tla(scenario, name, invariants, *, properties=(), fault="none", expected=None):
    spec = "KernelFairSpec" if properties else "KernelSpec"
    checks = [("INVARIANT", law) for law in invariants]
    checks.extend(("PROPERTY", law) for law in properties)
    check_tla(ROOT, "StreamJournal", f"kernel-{scenario}-{name}", spec,
              {"Scenario": f'"{scenario}"', "Fault": f'"{fault}"'},
              checks, expected=expected)


def verify_kernel_tla(selected):
    for scenario, laws in KERNEL_BASELINES.items():
        if selected in (None, scenario):
            kernel_tla(scenario, "baseline", ("KernelNoFork", "KernelKeeperCuts", *laws))
    for scenario, law in KERNEL_WITNESSES:
        if selected in (None, scenario):
            kernel_tla(scenario, f"witness-{law}", (law,), expected=law)
    for scenario, fault, law in KERNEL_CONTROLS:
        if selected in (None, scenario):
            kernel_tla(scenario, f"control-{fault}", (law,), fault=fault, expected=law)
    if selected in (None, "weak-fairness"):
        kernel_tla("weak-fairness", "temporal", ("KernelNoFork",),
                   properties=("KernelSealCompletes", "KernelMoveAborts", "KernelAppendResumes"))
        for fault, law in KERNEL_TEMPORAL_CONTROLS:
            # One property per control makes TLC's temporal verdict unambiguous.
            kernel_tla("weak-fairness", f"control-{fault}", (), properties=(law,),
                       fault=fault, expected="liveness")


def verify_theft():
    laws = ("NoFork", "CertifiedCommitted")
    cases = (
        ("theft", "none", laws, None),
        ("theft-rotation", "none", (*laws, "NoRotationWitness"), "NoRotationWitness"),
        *((f"theft-{fault}", fault, ("NoFork",), "NoFork") for fault in (
            "sign-accepted-tail", "link-outgoing-only", "steal-majority", "roster-signers", "one-signer",
        )),
    )
    for name, fault, invariants, expected in cases:
        check_tla(ROOT, "Theft", name, "Spec", {"Fault": f'"{fault}"'},
                  [("INVARIANT", law) for law in invariants], expected=expected)


def verify_custody():
    laws = tuple(("INVARIANT", law) for law in (
        "CustodyFencesOnlyQuiet", "CustodyConfined", "NoFencedCommitted", "NoRepairDuel", "ChainBound",
    ))
    restored = (("PROPERTY", "Restored"),)
    baselines = (
        ("writer", "restore", "TRUE", laws, 120),
        ("idle", "restore", "FALSE", (*laws, *restored), 120),
        ("degraded", "no-spare", "FALSE", laws, 120),
        ("fair-writer", "fair-writer", "TRUE", (*laws, *restored), 420),
    )
    for name, scenario, writer, checks, timeout in baselines:
        check_tla(ROOT, "Custody", f"custody-{name}", "Spec",
                  {"Scenario": f'"{scenario}"', "Fault": '"none"', "Writer": writer},
                  checks, timeout=timeout)
    controls = (
        ("no-guard", "restore", "TRUE", ("INVARIANT", "CustodyFencesOnlyQuiet"), "CustodyFencesOnlyQuiet"),
        ("custody-append", "restore", "FALSE", ("INVARIANT", "CustodyConfined"), "CustodyConfined"),
        ("repair-escalates", "restore", "TRUE", ("INVARIANT", "NoRepairDuel"), "NoRepairDuel"),
        ("seal-before-spare", "no-spare", "FALSE", ("INVARIANT", "ChainBound"), "ChainBound"),
        ("no-fairness", "restore", "FALSE", restored[0], "liveness"),
    )
    for fault, scenario, writer, check, expected in controls:
        check_tla(ROOT, "Custody", f"custody-{fault}", "Spec",
                  {"Scenario": f'"{scenario}"', "Fault": f'"{fault}"', "Writer": writer},
                  (check,), expected=expected, timeout=120)


STANDALONE_TLA = {
    "theft": ("Theft", verify_theft),
    "custody": ("Custody", verify_custody),
}


def verify_tla(selected, *, kernel_only=False):
    if JAVA.is_file():
        os.environ.setdefault("JAVA_BIN", str(JAVA))
    local_jar = ROOT / ".tools" / "tla2tools.jar"
    if TLC.is_file() and not local_jar.exists():
        local_jar.parent.mkdir(exist_ok=True)
        local_jar.symlink_to(TLC)

    if kernel_only:
        verify_kernel_tla(None)
        return
    for scenario, laws in BASELINES.items():
        if selected in (None, scenario):
            tla(scenario, scenario, laws)
    for scenario, law in WITNESSES:
        if selected in (None, scenario):
            tla(scenario, f"witness-{law}", (law,), expected=law)
    for prefix, experiments in (("control", CONTROLS), ("gap", GAPS)):
        for scenario, fault, law in experiments:
            if selected in (None, scenario):
                tla(scenario, f"{prefix}-{fault}-{law}", (law,), fault, law)
    verify_kernel_tla(selected)
    for scenario, (module, run) in STANDALONE_TLA.items():
        source = ROOT / f"{module}.tla"
        if selected == scenario and not source.is_file():
            raise SystemExit(f"TLC scenario {scenario} needs {source}")
        if selected in (None, scenario) and source.is_file():
            run()


def verify_lean(shared_wal):
    results = ROOT / ".results"
    build = results / "lean-build"
    code, log, _ = command_in(LEAN, build, [str(LAKE), "build"])
    if code:
        raise SystemExit(f"Lean package failed to build. See {log}")

    toolchain = (LEAN / "lean-toolchain").read_text().strip()
    command = [str(LAKE), f"+{toolchain}", "-d", str(LEAN), "env", "lean"]
    source = LEAN / "Logkeeper/Legacy/StreamJournal.lean"
    check_lean_theorems(ROOT, command, source, count=21)
    for model, count in (("StreamIO", 21), ("StreamIOWitness", 3),
                         ("StreamReplacement", 15), ("StreamReconfiguration", 23),
                         ("StreamWAL", 27),
                         ("StreamWriter", 11), ("StreamHead", 4)):
        check_lean_theorems(ROOT, command, LEAN / f"Logkeeper/Legacy/{model}.lean",
                            count=count, case=f"lean-{model}")

    controls = (
        ("append-unsynced",
         "def MayAppend (k : Keeper Payload) (epoch : Nat) : Prop := Synced k epoch",
         "def MayAppend (k : Keeper Payload) (epoch : Nat) : Prop := k.promised = epoch ∧ True",
         "exact admitted.2 -- synced guard"),
        ("seal-tie",
         "k.promised = epoch ∧ k.identity = identity",
         "k.promised = epoch ∧ identity = identity",
         "exact tied.2 -- identity guard"),
        ("last-entry",
         "def recoveryEpoch (vote : Vote (Record Payload)) : Nat := vote.ballot",
         "def recoveryEpoch (vote : Vote (Record Payload)) : Nat := "
         "(vote.history.getLast?.map Record.epoch).getD 0",
         "rfl -- recovery key"),
        ("trim-above",
         "Synced k epoch ∧ through ≤ k.head",
         "Synced k epoch ∧ through = through",
         "exact admitted.2 -- trim guard"),
        ("read-uncommitted",
         "else some ⟨k.floor, k.head, ((k.history.take k.head).drop (start - 1)).take maxRecords⟩",
         "else some ⟨k.floor, k.head, ((k.history.take k.tail).drop (start - 1)).take maxRecords⟩",
         "exact ite_eq_right (Nat.not_lt_of_ge retainedFrom) -- read uses head"),
        ("stale-round",
         "def Fresh (call : Invocation) (round : CheckRound) : Prop :=\n  call.started ≤ round.opened",
         "def Fresh (_call : Invocation) (_round : CheckRound) : Prop := True",
         "exact confirmed.fresh -- fresh round guard"),
    )
    for name, old, new, failure in controls:
        check_lean_mutation(ROOT, command, source, name, ((old, new),), failure)

    reconfiguration = LEAN / "Logkeeper/Legacy/StreamReconfiguration.lean"
    for name, old, new, failure in (
        ("rank-tail-only",
         "  tail a < tail b ∨ (tail a = tail b ∧ chainTail a < chainTail b)",
         "  tail a < tail b",
         "omega -- the rank key counts links"),
        ("cut-ignores-next",
         "chainHead ≤ ats.length ∧ atOf ats chainHead ≤ head ∧\n"
         "    ∀ j, chainHead < j → j ≤ ats.length → head ≤ atOf ats j",
         "chainHead ≤ ats.length ∧ atOf ats chainHead ≤ head ∧ True",
         "cut.2.2 -- the cut covers no uncommitted link"),
        ("link-outgoing-only",
         "    (linkIncoming : Chosen (governedBy L incoming) epoch linked)\n",
         "    (linkIncoming : True)\n",
         "linkIncoming -- both majorities"),
        ("no-admission",
         "(admitted : holds d = true)",
         "(admitted : True)",
         "-- the joiner's copy"),
    ):
        check_lean_mutation(ROOT, command, reconfiguration, f"reconfiguration-{name}",
                            ((old, new),), failure)

    external = shared_wal / "SharedWAL.lean"
    if not external.is_file():
        raise SystemExit(f"Study 117 source unavailable at {external}. Pass --shared-wal.")
    code, log, _ = command_in(ROOT, results / "lean-study-117", [
        *command, f"--root={external.parent}", "-o", str(build / "SharedWAL.olean"),
        str(external),
    ])
    if code:
        raise SystemExit(f"Study 117 Lean module failed to build. See {log}")
    bridge_command = [*command[:-1], "env", f"LEAN_PATH={build}:{LEAN / '.lake/build/lib/lean'}", "lean"]
    check_lean_theorems(ROOT, bridge_command, ROOT / "WALBridge.lean", count=1, case="lean-wal-bridge")


def verify_recovery_ballot():
    invariants = [("INVARIANT", law) for law in ("OneChosenValue", "SealRespectsCurrentLease")]
    for scenario, witness, switch, counterexample in (
        ("publisher_lost", "NoRecoveryWitness", "IgnoreAccepted", "OneChosenValue"),
        ("renewal_race", "NoConditionalRejectionWitness", "IgnoreCut", "SealRespectsCurrentLease"),
    ):
        constants = {"Scenario": f'"{scenario}"', "IgnoreAccepted": "FALSE", "IgnoreCut": "FALSE"}
        check_tla(ROOT, "RecoveryBallot", f"recovery-ballot-{scenario}", "Spec", constants, invariants)
        check_tla(ROOT, "RecoveryBallot", f"recovery-ballot-{scenario}-witness", "Spec", constants,
                  [*invariants, ("INVARIANT", witness)], expected=witness)
        check_tla(ROOT, "RecoveryBallot", f"recovery-ballot-{scenario}-control", "Spec",
                  {**constants, switch: "TRUE"}, invariants, expected=counterexample)


def verify_ordered_grants():
    invariants = [("INVARIANT", law) for law in (
        "UniqueChosenHistory", "RenewalSurvives", "OnlyTheNamedSuccessor", "IdempotentOperations",
    )]
    for scenario, witness, switch, counterexample in (
        ("renewal", "NoIncumbentContinuationWitness", "IgnoreCut", "RenewalSurvives"),
        ("handoff", "NoHandoffWitness", "IgnoreDestination", "OnlyTheNamedSuccessor"),
        ("retry", "NoRetryWitness", "ForgetOutcome", "IdempotentOperations"),
    ):
        constants = {"Scenario": f'"{scenario}"', "IgnoreCut": "FALSE",
                     "IgnoreDestination": "FALSE", "ForgetOutcome": "FALSE"}
        name = f"ordered-grants-{scenario}"
        check_tla(ROOT, "OrderedGrants", name, "Spec", constants, invariants)
        check_tla(ROOT, "OrderedGrants", f"{name}-witness", "Spec", constants,
                  [*invariants, ("INVARIANT", witness)], expected=witness)
        check_tla(ROOT, "OrderedGrants", f"{name}-control", "Spec",
                  {**constants, switch: "TRUE"}, invariants, expected=counterexample)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scenario", choices=(*BASELINES, *KERNEL_BASELINES, *STANDALONE_TLA),
                        help="only check one TLC scenario")
    parser.add_argument("--kernel-only", action="store_true", help="only check the kernel TLC scenarios")
    parser.add_argument("--lean-only", action="store_true", help="only build and check Lean")
    parser.add_argument("--recovery-ballot", action="store_true", help="only check the recovery and ordered-grant prototypes")
    parser.add_argument("--shared-wal", type=Path, default=STUDY_117, help="Study 117 source directory")
    args = parser.parse_args()
    if args.kernel_only:
        if args.scenario or args.lean_only or args.recovery_ballot:
            parser.error("--kernel-only runs independently")
        verify_tla(None, kernel_only=True)
        return
    if args.recovery_ballot:
        if args.scenario or args.lean_only:
            parser.error("--recovery-ballot runs independently")
        verify_recovery_ballot()
        verify_ordered_grants()
        return
    if args.lean_only and args.scenario:
        parser.error("--lean-only and --scenario cannot be combined")
    if not args.scenario:
        check_wire()
        verify_lean(args.shared_wal.resolve())
    if not args.lean_only:
        verify_tla(args.scenario)


if __name__ == "__main__":
    main()
