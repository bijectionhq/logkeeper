#!/usr/bin/env python3
"""Replay JSONL repair decisions against Lean. With no traces, run conformance fixtures.

A row contains observation, lane_timeout_ms, retries_left, and decision. The
observation retains the original probe snapshot through retries and seal completion.
See fixtures() for the schema, including the tagged status and decision variants.
"""

import argparse
import copy
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent
LAKE = Path.home() / ".elan/bin/lake"


def tagged(kind, **fields):
    return {"kind": kind, **fields}


def member(keeper, key, zone):
    return dict(keeper=keeper, key=key, zone=zone)


def probe(keeper, idle_ms=10, epoch=5):
    return dict(
        keeper=keeper,
        view=dict(promised_epoch=epoch, idle_ms=idle_ms),
    )


def fixtures():
    governing = [member(1, 11, 1), member(2, 22, 2), member(3, 33, 3)]
    healthy = tagged("healthy")
    baseline = dict(
        governing=governing,
        status=[tagged("not_found"), healthy, healthy],
        probes=[dict(keeper=1, view=None), probe(2), probe(3)],
        enrolled=governing + [member(4, 44, 1)],
        unavailable=[],
        spare=4,
        orphans=[],
        quiet_ms=10,
        attempt=None,
        last=None,
    )
    attempt = dict(epoch=6, proposal=99)
    moved = tagged("reconfigure", cause=tagged("lost", slot=0), keeper=4)
    biggest_id = 2**128 - 1
    for result, retries, updates in (
        (tagged("seal", epoch=6), 2, {}),
        (moved, 2, dict(last=tagged("ok"), attempt=attempt)),
        (
            tagged("reconfigure", cause=tagged("lost", slot=0), keeper=biggest_id),
            2,
            dict(
                spare=biggest_id,
                enrolled=governing + [member(biggest_id, 44, 1)],
                last=tagged("ok"),
                attempt=dict(epoch=6, proposal=biggest_id),
            ),
        ),
        (tagged("lost"), 2, dict(status=[tagged("not_found"), tagged("not_found"), healthy])),
        (tagged("degraded"), 2, dict(spare=None)),
        (tagged("degraded"), 2, dict(unavailable=[4])),
        (tagged("degraded"), 2, dict(enrolled=governing + [member(4, 44, 2)])),
        (tagged("active"), 2, dict(probes=[probe(2), probe(3), probe(99, idle_ms=9)])),
        (tagged("unknown"), 2, dict(probes=[probe(2), probe(2), dict(keeper=3, view=None)])),
        (tagged("unknown"), 2, dict(probes=[probe(2), probe(99)])),
        (tagged("seal", epoch=11), 2, dict(probes=[probe(2), probe(3), probe(99, epoch=10)])),
        (tagged("failed"), 2, dict(probes=[probe(2, epoch=2**64 - 1), probe(3)])),
        (tagged("active"), 2, dict(attempt=attempt, last=tagged("fenced"))),
        (tagged("active"), 2, dict(attempt=attempt, last=tagged("active"))),
        (tagged("failed"), 2, dict(attempt=attempt, last=tagged("unauthorized"))),
        (tagged("seal", epoch=6), 2, dict(status=[tagged("not_found"), tagged("retired"), healthy])),
        (tagged("unknown"), 2, dict(
            status=[tagged("not_found"), tagged("silent", for_ms=2), healthy],
            probes=[dict(keeper=2, view=None), probe(3)],
        )),
        (tagged("retry_same"), 2, dict(attempt=attempt, last=tagged("unavailable"))),
        (tagged("unknown"), 0, dict(attempt=attempt, last=tagged("unavailable"))),
        (tagged("unknown"), 2, dict(last=tagged("unavailable"))),
        (tagged("healthy"), 2, dict(status=[tagged("silent", for_ms=2), healthy, healthy])),
        (tagged("seal", epoch=6), 2, dict(status=[tagged("silent", for_ms=3), healthy, healthy])),
        (tagged("discard", keepers=[91]), 2, dict(status=[healthy] * 3, orphans=[91])),
        (
            tagged("reconfigure", cause=tagged("rotate", slot=0), keeper=1),
            2,
            dict(
                status=[tagged("rekeyed"), healthy, healthy],
                enrolled=[member(1, 12, 1), *governing[1:]],
                spare=None,
                attempt=attempt,
                last=tagged("ok"),
            ),
        ),
    ):
        yield dict(
            observation=baseline | updates,
            lane_timeout_ms=3,
            retries_left=retries,
            decision=result,
        )


def invoke(path):
    return subprocess.run(
        [str(LAKE), "exe", "decide_replay", str(path.resolve())],
        cwd=ROOT, text=True, capture_output=True, check=False,
    )


def write_trace(path, rows):
    with path.open("w", encoding="utf-8") as file:
        for row in rows:
            print(json.dumps(row), file=file)


def verify(path):
    result = invoke(path)
    if result.returncode:
        raise SystemExit(f"{path}:\n{result.stdout}{result.stderr}")
    print(f"{path.name}: {result.stdout.strip()}")


def self_test():
    rows = list(fixtures())
    with tempfile.TemporaryDirectory(prefix="decide-replay-") as directory:
        root = Path(directory)
        trace = root / "fixtures.jsonl"
        write_trace(trace, rows)
        verify(trace)

        wrong = copy.deepcopy(rows[0])
        wrong["decision"]["epoch"] -= 1
        trace = root / "wrong-epoch.jsonl"
        write_trace(trace, [wrong])
        result = invoke(trace)
        if result.returncode != 1 or "Lean returned" not in result.stderr:
            raise SystemExit(f"{trace.name}: expected a decision mismatch\n{result.stdout}{result.stderr}")
        print(f"{trace.name}: rejected incorrect replay")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("traces", nargs="*", type=Path)
    args = parser.parse_args()
    if args.traces:
        for trace in args.traces:
            verify(trace)
    else:
        self_test()


if __name__ == "__main__":
    main()
