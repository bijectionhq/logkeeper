"""Project canonical Append keys from the shipped protobuf schema and WAL reader."""

import re

from stream_wal import function

CODEC = "src/stream/codec.rs"
WIRE = "src/stream/codec/append_wire.rs"
REPLAY = "src/stream/codec/append_replay.rs"
WIRE_TYPES = {"bytes": 2, "message": 2, "fixed64": 1}


def field_key(body, field):
    match = re.search(rf'#\[prost\((\w+)[^\n]*tag = "(\d+)"\)\]\s+{field}:', body)
    if match is None or match[1] not in WIRE_TYPES:
        raise ValueError(f"Append wire projection: missing schema field {field}")
    return 8 * int(match[2]) + WIRE_TYPES[match[1]]


def schema_fields(source):
    outer = function(source, "struct RequestFrame {")
    entry = function(source, "struct EntryFrame {")
    body = re.search(r'^    Append \[stream\] = "(\d+)" \{\n(.*?)^    \},$', source, re.M | re.S)
    if body is None:
        raise ValueError("Append wire projection: missing Append schema")
    fields = ("epoch", "at", "entries", "head", "chain_head", "certified")
    ordered = sorted(((field, field_key(body[2], field)) for field in fields), key=lambda field: field[1] >> 3)
    return [("stream", field_key(outer, "stream")), ("append", 8 * int(body[1]) + 2),
            *ordered, ("record", field_key(entry, "records"))]


def reader_fields(wire, replay):
    keys = {name: int(value, 16) for name, value in
            re.findall(r"^pub\(super\) const ([A-Z_]+): u8 = (0x[0-9a-f]+);$", wire, re.M)}
    body = function(replay, "fn decode_append(")
    values = re.findall(r"^    let (\w+) = (?:Epoch|Lsn|LinkIndex)\(scalar\(&mut body, ([A-Z_]+)\)\?\);$", body, re.M)
    collect = re.search(r"^    while take_key\(&mut body, ([A-Z_]+)\) \{\n"
                        r"        let len = length\(&mut body\)\?;\n"
                        r"        entries.push\(decode_entry_body\(\(&mut body\).take\(len\)\)\?\);", body, re.M)
    certificate = re.search(r"^    let certified = if take_key\(&mut body, ([A-Z_]+)\) \{", body, re.M)
    constructor = re.search(r"Ok\(Request::Append \{([^}]+)\}\)", body, re.S)
    fields = {"stream", "epoch", "at", "entries", "head", "chain_head", "certified"}
    if (len(values) != 4 or collect is None or certificate is None or constructor is None
            or {field.strip() for field in constructor[1].split(",")} - {""} != fields):
        raise ValueError("Append wire projection: missing reader fields")
    locations = [(body.index(f"let {field} ="), field, key) for field, key in values]
    locations.extend([(collect.start(), "entries", collect[1]),
                      (certificate.start(), "certified", certificate[1])])
    entry = function(replay, "fn decode_entry_body(")
    payload = re.search(r"^    while take_key\(&mut body, ([A-Z_]+)\) \{\n"
                        r"        let len = length\(&mut body\)\?;\n"
                        r"        records.push\(body.copy_to_bytes\(len\)\);", entry, re.M)
    if payload is None:
        raise ValueError("Append wire projection: missing bounded record read")
    return [("stream", keys["STREAM"]), ("append", keys["APPEND"]),
            *((field, keys[key]) for _, field, key in sorted(locations)),
            ("record", keys[payload[1]])]


def generated_append_wire(read):
    def fields(items):
        return ", ".join(f'("{field}", {key})' for field, key in items)

    writer = fields(schema_fields(read(CODEC)))
    reader = fields(reader_fields(read(WIRE), read(REPLAY)))
    return f"""
namespace stream_wal

def append_writer : List (String × Nat) := [{writer}]

def append_reader : List (String × Nat) := [{reader}]

end stream_wal
"""
