"""Command lists for kernel README G.1, G.2, G.4a and G.4b."""

from dataclasses import dataclass
import os
from pathlib import Path
import shutil
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]
LEAN = "verification/lean"
WAVE = "verification/wave"
STUDY = "verification/119-stream-journal/run.py"
AUDIT = f"{LEAN}/audit_axioms.py"
TRACE = f"{LEAN}/run_stream_traces.py"
LK_TOOLS = Path(os.environ.get("LK_TOOLS") or Path.home() / "code/codesign-agents/tools")
LAKE = os.environ.get("LAKE") or shutil.which("lake") or str(Path.home() / ".elan/bin/lake")

LEGACY_AREAS = (
    "stream_append_batch", "stream_append_wire", "stream_chain", "stream_keeper",
    "stream_proposer", "stream_wal", "stream_wal_replay", "stream_writer",
)
KERNEL_AREAS = (
    "kernel_authority", "kernel_keeper", "kernel_seal", "kernel_holder", "kernel_outcome",
    "stream_proposer", "stream_repair", "stream_durable", "stream_checkpoint", "stream_wal",
    "stream_wal_replay", "stream_accept_wire", "stream_chain", "history_rules", "history_merkle",
    "history_encoding", "contract_spec", "time_stamp",
)
RETIRED_AREAS = {"stream_append_batch", "stream_append_wire", "stream_keeper", "stream_writer"}


@dataclass(frozen=True)
class Command:
    argv: tuple[str, ...]
    cwd: str = "."
    env: tuple[tuple[str, str], ...] = ()
    heavy: bool = False
    cargo_test: bool = False
    required_tests: tuple[str, ...] = ()
    required_controls: tuple[tuple[str, str], ...] = ()
    exit_code: int = 0
    output: str | None = None
    timeout: int | None = None
    prerequisite: bool = False


@dataclass(frozen=True)
class Gate:
    commands: tuple[Command, ...] = ()
    areas: tuple[str, ...] = ()
    controls: tuple[tuple[str, str], ...] = ()


def python(script, *args, heavy=False, **options):
    return Command((sys.executable, script, *args), heavy=heavy, **options)


def cargo(*args, **options):
    return Command(("cargo", "test", "--locked", *args), heavy=True, cargo_test=True, **options)


def root_tests(*filters, release=False, simulator=False):
    profile = ("--release",) if release else ()
    harness = ("--test-threads=1",) if simulator else ()
    # Check every filter independently so a match in one cannot hide an empty one.
    return tuple(cargo("--features", "testing", *profile, "--lib", "--", name, *harness)
                 for name in filters)


def controls(package_args, prefix, count):
    return cargo(*package_args, "--", f"control_{prefix}", required_tests=tuple(
        f"control_{prefix}{number}" for number in range(1, count + 1)
    ))


def lake(*args):
    return Command((LAKE, *args), cwd=LEAN, heavy=True)


def verus(areas, required_controls):
    return python("verification/verus/run.py", "--verus", str(LK_TOOLS / "verus"), *areas,
                  heavy=True, required_controls=required_controls)


def no_matches(pattern, *paths):
    return Command(("git", "grep", "-nE", pattern, "--", *paths), exit_code=1)


def wave_check(*args):
    return python(f"{WAVE}/check_sources.py", *args)


def trace(*args, **options):
    # The replay script invokes the simulator internally.
    return python(TRACE, *args, heavy=True, env=(("RUST_TEST_THREADS", "1"),), **options)


def stages(**steps):
    return {"": Gate(
        tuple(dict.fromkeys(command for gate in steps.values() for command in gate.commands)),
        tuple(dict.fromkeys(area for gate in steps.values() for area in gate.areas)),
        tuple(dict.fromkeys(control for gate in steps.values() for control in gate.controls)),
    ), **steps}


LEGACY_REPLAY = (
    trace("--seeds", "500", output=r"^500 seeds,"),
    python(f"{LEAN}/run_stream_io_controls.py", "--lake", LAKE, heavy=True, output=r"rejected at"),
)
W8_0 = {
    "": Gate((python(f"{WAVE}/test_gate.py"), python(f"{WAVE}/absent_names.py", "--list"), *LEGACY_REPLAY)),
    "global": Gate(),
    "legacy": Gate(LEGACY_REPLAY),
    "link": Gate((Command((str(LK_TOOLS / "verus"), "--no-external-by-default",
                           "verification/link/areas/spike/step.rs"), heavy=True),)),
}
W1 = stages(
    kernel=Gate((
        lake("build", "Logkeeper.Kernel"),
        python(f"{LEAN}/Logkeeper/Kernel/run_kernel_controls.py", heavy=True),
        no_matches("Fin 3", f"{LEAN}/Logkeeper/Kernel"),
    )),
    tlc=Gate((python(STUDY, heavy=True),)),
)
W1["types"] = Gate((lake("build", "Logkeeper.Kernel.Entry", "Logkeeper.Kernel.Keeper",
                        "Logkeeper.Kernel.Interface"),))
W2 = stages(
    types=Gate((cargo("-p", "journal-history", "kernel::"),)),
    keeper=Gate((
        *root_tests("stream::keeper::kernel"),
        no_matches("verify|Signature|ed25519|sha2|Sha256", "src/stream/keeper/kernel.rs", "history/src/kernel"),
    ), ("kernel_authority", "kernel_keeper")),
    kwire=Gate(root_tests("stream::kwire"), ("stream_accept_wire",)),
)
W2["types-keeper"] = stages(types=W2["types"], keeper=W2["keeper"])[""]
W3 = stages(
    lean=Gate((lake("build", "Logkeeper.Kernel.Durable"),)),
    engine=Gate((
        *root_tests("stream::keeper::engine", "stream::keeper::gate", "stream::keeper::plan",
                    "stream::keeper::sigma"),
        controls(("--features", "testing", "--lib"), "nd", 22),
        wave_check("durability-sends"),
    ), ("stream_durable", "stream_checkpoint", "stream_wal", "stream_wal_replay")),
    **{"sim-ops": Gate((
        cargo("--features", "testing", "--test", "keeper_wal_corruption"),
        cargo("--features", "testing", "--lib", "--test", "keeper_wal_corruption",
              "--", "kernel_loss", "kernel_first_frame_damage_", "kernel_damaged_page_",
              "kernel_ledger_gap_", "--test-threads=1", required_tests=(
                  "body_damage_between_frames_of_another_stream_in_the_same_round",
                  "a_damaged_middle_fragment_loses_its_stream_and_preserves_its_neighbour",
                  "kernel_first_frame_damage_durably_loses_only_the_affected_stream",
                  "kernel_damaged_page_cannot_supply_salvage_after_losing_another_member",
                  "kernel_ledger_gap_durably_loses_only_the_affected_stream",
              )),
        cargo("--features", "testing", "--release", "--lib", "--",
              "stream::keeper::simulation::crash", "--test-threads=1", required_tests=(
                  "kernel_recovery_preserves_replies_at_every_wal_effect",
                  "control_nd22",
                  "control_nk16",
              )),
        *root_tests("startup_refuses_a_data_mount_that_cannot_full_sync"),
        Command(("bash", "deploy/tests/bootstrap.sh")),
    ))},
)
W3["rust"] = stages(engine=W3["engine"], simulation=W3["sim-ops"])[""]
W4 = stages(
    lean=Gate((
        lake("build", "Logkeeper.Attest"),
        lake("exe", "attest_exec"),
        python(f"{LEAN}/attest_controls.py", "--lake", LAKE, heavy=True),
        python(AUDIT, "--lake", LAKE, "--selftest", heavy=True),
        cargo("-p", "journal-history", "--lib", "revocation_is_not_protection",
              required_tests=("revocation_is_not_protection",)),
        python(STUDY, "--scenario", "theft", heavy=True),
    )),
    history=Gate((
        cargo("-p", "journal-history"),
        cargo("-p", "journal-history", "--test", "differential", "--", "--mutants", "100000"),
        cargo("-p", "journal-history", "verify_authority_returns_zones"),
    ), ("history_rules", "history_merkle", "history_encoding")),
    shells=Gate((cargo("--features", "testing", "--test", "journal_cli"),), ("stream_chain",)),
)
CONFORMANCE_CONTROLS = tuple(f"control_nc_f_{fault}" for fault in (
    "reseal_by_identity", "both_sealers_win", "reader_mutates", "stale_writer_confirmed",
    "ack_head_below_ack", "end_ignores_head", "append_after_end", "recreate_ended",
    "wrong_retained_bytes", "poll_past_end", "lone_record_byte_limit", "fenced_after_commit",
    "non_prefix_unavailable",
))
CONTRACT_REPLAY = f"{LEAN}/run_contract_histories.py"
CONTRACT_HISTORIES = "$GATE_LOGS/contract-histories.jsonl"
CONTRACT_EXPORT = ("LOGKEEPER_CONTRACT_HISTORIES", CONTRACT_HISTORIES)
RUST_ORACLE = str(ROOT / (os.environ.get("CARGO_TARGET_DIR") or "contract/replay/target")
                  / "debug/contract-check")
W5 = stages(
    lean=Gate((lake("build", "Logkeeper.Contract"),
               python(CONTRACT_REPLAY, "--golden"),
               python(f"{LEAN}/Logkeeper/Contract/run_contract_controls.py", heavy=True))),
    rust=Gate((
        cargo("-p", "journal-contract", "--all-features", required_tests=(
            *CONFORMANCE_CONTROLS, *(f"control_nc_k{i}" for i in range(1, 5)),
        )),
        cargo("-p", "journal-contract", "--all-features", "reference_next_conforms",
              env=(CONTRACT_EXPORT,), required_tests=("memory_reference_next_conforms", "file_reference_next_conforms")),
        Command(("cargo", "build", "--locked", "--manifest-path", "contract/replay/Cargo.toml"), heavy=True),
        # This runner takes its own semaphore for a Lake build if its artifact is stale.
        python(CONTRACT_REPLAY, "--golden", "--rust-checker", RUST_ORACLE),
        Command(("test", "-s", CONTRACT_HISTORIES)),
        python(CONTRACT_REPLAY, CONTRACT_HISTORIES, "--rust-checker", RUST_ORACLE),
        python(CONTRACT_REPLAY, "--controls", "--rust-checker", RUST_ORACLE),
        *root_tests("seeded_next_", simulator=True),
        cargo("--features", "testing", "--lib", "--", "control_nc_w", "--test-threads=1",
              required_tests=("control_nc_w1", "control_nc_w2")),
    ), ("contract_spec",), tuple(("contract_spec", f"R{i}") for i in range(1, 7))),
)
MACHINE_FILES = tuple(f"src/stream/proposer/{name}.rs" for name in ("seal", "holder", "observe", "outcome"))
SESSION_FILE = "src/stream/writer/session.rs"
REPAIR_FILES = ("src/stream/repair/custodian.rs", "src/stream/repair/pass.rs")
WORD_START = r"(^|[^[:alnum:]_])"
WORD_END = r"([^[:alnum:]_]|$)"
SHELL_POLICY = (r"JournalError::Fenced[[:space:]]*\{|"
                rf"{WORD_START}(majority|voters|gov|rank)[[:space:]]*\(|{WORD_START}(Link|KReply)::")
W6 = stages(
    lean=Gate((lake("build", *(f"Logkeeper.Kernel.{module}" for module in
                              ("Seal", "Holder", "Observe", "Outcome"))),)),
    **{"machines-rust": Gate((
        *root_tests("stream::proposer::seal", "stream::proposer::holder", "stream::proposer::observe",
                    "stream::proposer::outcome"),
        no_matches(rf"{WORD_START}(async|tokio|Arc){WORD_END}", *MACHINE_FILES),
    ), ("kernel_seal", "kernel_holder", "kernel_outcome", "stream_proposer"))},
    session=Gate((
        *root_tests("stream::writer::session", "stream::testing::selftest", "stream::testing::next::conformance"),
        no_matches(SHELL_POLICY, SESSION_FILE),
    )),
)
W6["rust"] = stages(machines=W6["machines-rust"], session=W6["session"])[""]
REPAIR_PASS = "src/stream/repair/pass.rs"
REPAIR_SHELL = (
    "src/stream/repair",
    ":(exclude)src/stream/repair/decide.rs",
    ":(exclude)src/stream/repair/tests.rs",
)
REPAIR_POLICY = (
    rf"{WORD_START}(Ballot|idle_ms|spare|due|majority){WORD_END}|"
    rf"{WORD_START}epoch(\(\))?[[:space:]]*(<|>|==|!=|\.(cmp|partial_cmp)\()|"
    rf"(<[[:space:]]+|>[[:space:]]+|==|!=)[[:space:]]*([[:alnum:]_]+\.)?epoch{WORD_END}"
)
DECIDE_TRACE = "$GATE_LOGS/repair-decisions.jsonl"
DECIDE_REPLAY = f"{LEAN}/run_decide_replay.py"
W7 = stages(
    lean=Gate((lake("build", "Logkeeper.Takeover", "Logkeeper.Liveness", "Logkeeper.Time"),
               python(f"{LEAN}/run_w7_lean_controls.py", "--lake", LAKE, heavy=True, output=r"rejected at"),
               python(DECIDE_REPLAY, heavy=True, output=r"rejected incorrect replay"),
               python(STUDY, "--scenario", "custody", heavy=True))),
    rust=Gate((
        *root_tests("stream::repair", "stream::placement", "stream::stamp"),
        *(cargo("--features", "testing", "--lib", "--", f"stream::keeper::simulation::{module}",
                "--test-threads=1", "--skip", "control_", env=(("LK_DECIDE_TRACE", DECIDE_TRACE),))
          for module in ("repair", "reconfigure")),
        *(cargo("--features", "testing", "--lib", "--", f"control_{prefix}", "--test-threads=1",
                required_tests=tuple(f"control_{prefix}{number}" for number in numbers))
          for prefix, numbers in (("nr", range(1, 11)), ("nk", (5, 6, 8, 10, 13)))),
        python(DECIDE_REPLAY, heavy=True, output=r"rejected incorrect replay"),
        Command(("test", "-s", DECIDE_TRACE)),
        python(DECIDE_REPLAY, DECIDE_TRACE, heavy=True),
        no_matches(REPAIR_POLICY, REPAIR_PASS),
        no_matches(SHELL_POLICY, *REPAIR_SHELL),
        Command(("git", "grep", "-nE", r"match[[:space:]]+assessment\.decide\(", "--", REPAIR_PASS)),
    ), ("stream_repair", "time_stamp", "kernel_keeper"), (
        *(("stream_repair", f"NR{number}") for number in range(1, 11)),
        *(("kernel_keeper", f"NK{number}") for number in (5, 6, 8, 10, 13)),
        *(("time_stamp", f"NT{number}") for number in (1, 2, 3)),
    )),
)
W7["placement"] = Gate(root_tests("stream::placement", "stream::repair::decide"))
THIN_SHELLS = (
    wave_check("durability-sends"),
    no_matches(rf"{WORD_START}Refusal::", "src/stream/keeper/sigma.rs"),
    no_matches(rf"{WORD_START}verify[[:space:]]*\(", *(f"src/stream/keeper/{file}.rs" for file in
                                           ("kernel", "sigma", "engine", "plan", "attest"))),
    no_matches(SHELL_POLICY, SESSION_FILE, *REPAIR_FILES),
    wave_check("history-shells"),
    wave_check("contract-shells"),
)
NO_FIXED_QUORUM = r"Fin 3|\[KeeperId; 3\]|QUORUM = 2|CERTIFICATE_SIGNERS"
SWITCH = (
    cargo("--workspace", "--all-features", env=(CONTRACT_EXPORT,)),
    *(cargo("--features", "testing", "--release", "--lib", "seeded_", "--", "--test-threads=1",
            env=(("LOGKEEPER_SIM_SEEDS", "5000"), ("LOGKEEPER_SIM_COMBINED_SEEDS", "5000"),
                 ("LOGKEEPER_SIM_FIRST_SEED", str(first)), CONTRACT_EXPORT), timeout=3 * 3600)
      for first in (0, 5000)),
    *root_tests("stream::keeper::simulation::crash", release=True, simulator=True),
    lake("build", "Logkeeper.Kernel", "Logkeeper.Attest", "Logkeeper.Contract", "Logkeeper.Takeover"),
    trace("--seeds", "2000"),
    Command(("test", "-s", CONTRACT_HISTORIES)),
    python(CONTRACT_REPLAY, CONTRACT_HISTORIES),
    python(STUDY, heavy=True),
    python("verification/check_journal_wire.py"),
    *THIN_SHELLS,
)
PHASE_3 = Gate((
    lake("build", "Logkeeper.Kernel.Durable.Refinement", "Logkeeper.Kernel.Impl",
         "Logkeeper.Kernel.ContractBridge", "Logkeeper.Contract.Refinement", "Logkeeper.Takeover",
         "Logkeeper.Liveness", "Logkeeper.Time", "Logkeeper.Guarantees"),
    *(trace("--seeds", "10000", "--shard", f"{shard}/3", timeout=2 * 3600)
      for shard in range(1, 4)),
    python(f"{WAVE}/check_inventory.py"),
), KERNEL_AREAS)
S = Gate((*SWITCH, wave_check("switch-quorums")), KERNEL_AREAS)
R = Gate((
    *SWITCH,
    no_matches(NO_FIXED_QUORUM, "src", "history", "contract", f"{LEAN}/Logkeeper"),
    python(f"{WAVE}/absent_names.py"),
    Command(("bash", "deploy/tests/bootstrap.sh")),
), KERNEL_AREAS)

# U24 gives the RTDB lane its own runner. It receives the Logkeeper SHA to verify as its only argument.
W9 = Gate((Command(("$LOGKEEPER_RTDB_GATE", "$SHA"), cwd="$RTDB_ROOT", heavy=True),))
GATES = {
    "W8.0": W8_0, "W1": W1, "W2": W2, "W3": W3, "W4": W4, "W5": W5, "W6": W6, "W7": W7,
    "W8": {"": PHASE_3, "phase3": PHASE_3, "S": S, "R": R}, "S": {"": S}, "R": {"": R},
    "Phase3": {"": PHASE_3},
    "W9": {"": W9},
}


def command_list(workstream, step):
    gate = GATES[workstream][step]
    areas = LEGACY_AREAS
    if gate is R or gate is PHASE_3:
        areas = tuple(area for area in areas if area not in RETIRED_AREAS)
    if workstream == "W8.0":
        areas = tuple(sorted(set(areas) | {path.parent.name for path in
                             ROOT.glob("verification/verus/*/area.json")}))
    areas = tuple(dict.fromkeys((*gate.areas, *areas)))

    audit = python(AUDIT, heavy=True)
    if workstream == "W8.0" and not (ROOT / AUDIT).is_file():
        audit_history = subprocess.check_output(("git", "log", "-1", "--format=%H", "--", AUDIT), cwd=ROOT)
        if not audit_history:
            # W8.0 creates the audit. Keep the legacy checks until it lands.
            audit = python(STUDY, "--lean-only", heavy=True)
    global_gate = (
        cargo("--workspace", "--features", "testing"),
        lake("build"),
        audit,
        verus(areas, gate.controls),
        python("verification/link/run.py", "--lake", LAKE, heavy=True),
    )
    probe = (Command(("bash", f"{WAVE}/probe.sh"), prerequisite=True),) if workstream == "W8.0" and not step else ()
    return (*probe, *global_gate, *gate.commands)
