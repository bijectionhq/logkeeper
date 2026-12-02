"""Single-row negative controls for the version 1 contract replay format."""

from copy import deepcopy
import json
from pathlib import Path

SOURCES = Path(__file__).with_name("golden") / "good" / "control_sources.jsonl"


def _change_call(doc, index, **fields):
    doc["calls"][index].update(fields)


def _change_result(doc, index, **fields):
    doc["calls"][index]["result"].update(fields)


def _corrupt_page(doc):
    doc["calls"][-1]["result"]["records"][0][1][0] ^= 1


def _fence_append(doc):
    _change_call(doc, 2, result={"kind": "fenced", "current": 2, "tenure": "writer"})


def _replace_sealer(doc):
    doc["calls"][-1]["session"]["proposal"] += 1


def _append_after_end(doc):
    last = doc["calls"][-1]
    doc["calls"].append({
        "session": last["session"],
        "invocation": last["response"] + 1,
        "response": last["response"] + 2,
        "op": {"kind": "append", "epoch": 1, "at": 2, "records": [[20]]},
        "result": {"kind": "position", "lsn": 2},
    })


def _omit_middle_record(doc):
    del doc["calls"][2]["op"]["records"][1]


MUTATIONS = {
    "NC.H1": _corrupt_page,
    "NC.H2": _fence_append,
    "NC.H3": _replace_sealer,
    "NC.H4": lambda doc: _change_result(doc, -1, head=0),
    "NC.H5": lambda doc: _change_result(doc, -1, floor=2),
    "NC.H6": _append_after_end,
    "NC.H7": lambda doc: _change_call(doc, -1, result={"kind": "position", "lsn": 1}),
    "NC.H8": lambda doc: _change_result(doc, -1, mine=True),
    "NC.H9": lambda doc: _change_result(doc, -1, retained_bytes=2),
    "NC.H10": _omit_middle_record,
}


def control_cases():
    sources = {}
    for line in SOURCES.read_text().splitlines():
        fixture = json.loads(line)
        name = fixture["control"]
        if name in sources:
            raise ValueError(f"duplicate control source: {name}")
        sources[name] = fixture
    if sources.keys() != MUTATIONS.keys():
        raise ValueError("the control sources must provide one history for every mutation")
    for name, mutate in MUTATIONS.items():
        good = sources[name]
        bad = deepcopy(good)
        mutate(bad)
        yield name + " source", json.dumps(good), True
        yield name + " mutation", json.dumps(bad), False
