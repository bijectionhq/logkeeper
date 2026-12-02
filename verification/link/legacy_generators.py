"""Logkeeper's temporary legacy WAL and Append projections."""

import json
from pathlib import Path

from append_wire import generated_append_wire
from stream_wal import generated_publication, generated_words


IMPORTS = ("Logkeeper.Legacy.StreamWAL",)
LINKS = tuple(
    (f"stream_wal.link_{definition}", f"stream_wal.{definition}", f"Logkeeper.Legacy.StreamWAL.{reference}")
    for definition, reference in (
        ("publication", "PublicationOrder"),
        ("round_publication", "RoundPublicationOrder"),
        ("append_writer", "AppendWireLayout"),
        ("append_reader", "AppendWireLayout"),
        ("append_wal_writer", "AppendWireLayout"),
        ("encode_word32", "EncodeWord32"),
        ("decode_word32", "DecodeWord32"),
    )
)
AUXILIARY_CHECKS = (
    ("stream_wal.linked_wal_replays", "stream_wal.frame_wire", "Logkeeper.Legacy.StreamWAL.byteFrame"),
)
CONTROLS = json.loads(Path(__file__).with_name("legacy_controls.json").read_text())


def generate(read):
    return "\n".join(project(read) for project in (generated_publication, generated_append_wire, generated_words))
