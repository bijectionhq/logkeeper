#!/usr/bin/env python3
"""Replay histories from the two Writer source mutations in a scratch checkout."""

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[3]
HEAVY = Path.home() / "code" / "lk-kernel-wave" / "heavy.sh"
SLOT = "LOGKEEPER_CONTRACT_WRITER_SLOT"
SIMULATION = "stream::keeper::simulation::recovery::control_nc_"
CONTROLS = {
    "W1": (
        (
            "src/stream/proposer/seal.rs",
            "if matches!(failure, Failure::Fenced(_)) && !self.known.excludes_ballot(self.ballot) {",
            """if let Some(promised) = self.lanes.values().find_map(|lane| match lane.vote {
                Some(Vote::Fenced(promised)) => Some(promised),
                _ => None,
            }) {
                return self.refuse(Failure::Fenced(promised));
            }
            if matches!(failure, Failure::Fenced(_)) && !self.known.excludes_ballot(self.ballot) {""",
        ),
        (
            "src/stream/writer/session.rs",
            "return Err(access::seal_fence(ballot, &known(&basis)));",
            "return Err(contract_error(failure));",
        ),
    ),
    "W2": (
        (
            "src/stream/proposer/observe.rs",
            "let view = sample.view(&self.known, caller).unwrap();",
            """let view = sample.view(&self.known, caller).unwrap();
                let local_tail = self.samples()
                    .map(|(_, local)| local.len.saturating_sub(
                        local.committed_chain(&self.known).count() as u64
                    ))
                    .max()
                    .unwrap_or(view.head.0);
                let view = ObservedView { head: Lsn(local_tail), ..view };""",
        ),
    ),
}


def cargo(checkout, env, *arguments):
    subprocess.run(["cargo", *arguments], cwd=checkout, env=env, check=True)


def mutations(checkout, case):
    for path, old, new in CONTROLS[case]:
        path = checkout / path
        source = path.read_text()
        if source.count(old) != 1:
            raise ValueError(f"{case}: production mutation did not match exactly once in {path}")
        yield path, source, source.replace(old, new, 1)


def main():
    archive = subprocess.check_output(["git", "archive", "HEAD"], cwd=ROOT)
    env = os.environ.copy()
    target_base = Path(env.get("CARGO_TARGET_DIR") or tempfile.gettempdir())
    target_base.mkdir(parents=True, exist_ok=True)
    with (
        tempfile.TemporaryDirectory(prefix="contract-writer-controls-") as directory,
        tempfile.TemporaryDirectory(prefix="contract-writer-target-", dir=target_base) as target,
    ):
        checkout = Path(directory)
        env["CARGO_TARGET_DIR"] = target
        with tarfile.open(fileobj=io.BytesIO(archive)) as files:
            files.extractall(checkout, filter="data")
        for case in CONTROLS:
            changes = list(mutations(checkout, case))
            history = checkout / f"writer-{case}.jsonl"
            print(f"{case}: running the source-mutated Writer", flush=True)
            try:
                for path, _, mutated in changes:
                    path.write_text(mutated)
                cargo(
                    checkout,
                    {
                        **env,
                        "LOGKEEPER_CONTRACT_WRITER_MUTANT": case,
                        "LOGKEEPER_CONTRACT_HISTORIES": str(history),
                    },
                    "test", "--locked", "--features", "testing", "--lib", "--",
                    f"{SIMULATION}{case.lower()}", "--exact", "--test-threads=1",
                )
            finally:
                for path, source, _ in changes:
                    path.write_text(source)
            rows = [json.loads(line) for line in history.read_text().splitlines()]
            if len(rows) != 1 or rows[0]["verdict"] is not False:
                raise ValueError(f"{case}: expected exactly one rejected Writer history")
        cargo(checkout, env, "build", "--locked", "--manifest-path", "contract/replay/Cargo.toml")
        rust = Path(target) / "debug" / "contract-check"
        lean_package = checkout / "verification" / "lean"
        lake = Path.home() / ".elan" / "bin" / "lake"
        subprocess.run(
            [str(lake) if lake.is_file() else "lake", "build", "contract-check"],
            cwd=lean_package, env=env, check=True,
        )
        lean = lean_package / ".lake" / "build" / "bin" / "contract-check"
        subprocess.run(
            [
                "python3", "verification/lean/run_contract_histories.py",
                "writer-W1.jsonl", "writer-W2.jsonl", "--checker", str(lean),
                "--rust-checker", str(rust),
            ],
            cwd=checkout, env=env, check=True,
        )


if __name__ == "__main__":
    if HEAVY.is_file() and os.environ.get(SLOT) != "1":
        os.execv(HEAVY, [str(HEAVY), "env", f"{SLOT}=1", sys.executable, __file__])
    main()
