"""Project canonical Append keys from the shipped protobuf schema and WAL reader."""

import re

from stream_wal import function

CODEC = "src/stream/codec.rs"
WIRE = "src/stream/codec/append_wire.rs"
REPLAY = "src/stream/codec/append_replay.rs"
WRITER = "src/stream/codec/append_write.rs"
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


def wire_keys(wire):
    return {name: int(value, 16) for name, value in
            re.findall(r"^pub\(super\) const ([A-Z_]+): u8 = (0x[0-9a-f]+);$", wire, re.M)}


def reader_fields(keys, replay):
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


def wal_writer_fields(keys, writer):
    body = function(writer, "pub(super) fn write(")
    entry = function(writer, "fn write_entry(")
    sites = [
        ("stream", r"^    checked_bytes\(out, ([A-Z_]+), stream\)\?;$"),
        ("append", r"^    let start = start_field\(out, ([A-Z_]+), len\)\?;$"),
        ("certified", r"^        write_message\(out, ([A-Z_]+), certified\)\?;$"),
    ]
    ordered = []
    for field, pattern in sites:
        found = re.search(pattern, body, re.M)
        if found is None:
            raise ValueError(f"Append wire projection: missing WAL writer field {field}")
        ordered.append((found.start(), field, keys[found[1]]))
    scalars = list(re.finditer(r"^    write_scalar\(out, ([A-Z_]+), append\.(\w+)\);$", body, re.M))
    entries = re.search(r"^    for entry in &append.entries \{\n        write_entry\(out, entry\)\?;", body, re.M)
    entry_key = re.search(r"^    let start = start_field\(out, ([A-Z_]+), len\)\?;$", entry, re.M)
    record_key = re.search(r"^    for record in &entry.records \{\n        checked_bytes\(out, ([A-Z_]+), record\)\?;",
                           entry, re.M)
    if len(scalars) != 4 or entries is None or entry_key is None or record_key is None:
        raise ValueError("Append wire projection: missing WAL writer scalar or record spans")
    ordered.extend((site.start(), site[2], keys[site[1]]) for site in scalars)
    ordered.append((entries.start(), "entries", keys[entry_key[1]]))
    return [(field, key) for _, field, key in sorted(ordered)] + [("record", keys[record_key[1]])]


def generated_append_wire(read):
    def fields(items):
        return ", ".join(f'("{field}", {key})' for field, key in items)

    keys = wire_keys(read(WIRE))
    writer = fields(schema_fields(read(CODEC)))
    reader = fields(reader_fields(keys, read(REPLAY)))
    wal_writer = fields(wal_writer_fields(keys, read(WRITER)))
    return f"""
namespace stream_wal

def append_writer : List (String × Nat) := [{writer}]

def append_reader : List (String × Nat) := [{reader}]

def append_wal_writer : List (String × Nat) := [{wal_writer}]

end stream_wal
"""
