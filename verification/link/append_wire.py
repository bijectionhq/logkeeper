"""Project canonical Append keys and their domain sources from the shipped codecs."""

import re

from stream_wal import function

CODEC = "src/stream/codec.rs"
WIRE = "src/stream/codec/append_wire.rs"
REPLAY = "src/stream/codec/append_replay.rs"
WRITER = "src/stream/codec/append_write.rs"
WAL = "src/stream/keeper/wal.rs"
KEEPER = "src/stream/keeper/mod.rs"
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
    wrapper = function(replay, "pub(in crate::stream) fn decode(")
    if ("match append_wire::append_stream(&prefix) {" not in wrapper
            or "Some(stream) => decode_append(StreamId(decode_u128(stream)), body)," not in wrapper
            or "decode_request_buf, decode_u128, invalid," not in replay):
        raise ValueError("Append wire projection: missing stream prefix decoding")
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
    body = function(writer, "pub(in crate::stream) fn encode(")
    prepare = function(writer, "fn prepare_entry(")
    entry = function(writer, "fn write_entry(")
    binding = re.search(r"let Request::Append \{([^}]+)\} = request else", body)
    if binding is None or {field.strip() for field in binding[1].split(",")} != {
            "stream", "epoch", "at", "entries", "head", "chain_head", "certified"}:
        raise ValueError("Append wire projection: missing domain request bindings")
    sites = [
        ("stream", r"^    checked_bytes\(&mut out, ([A-Z_]+), &encode_u128\(stream\.0\)\)\?;$"),
        ("append", r"^    let start = start_field\(&mut out, ([A-Z_]+), len\)\?;$"),
        ("certified", r"^        write_message\(&mut out, ([A-Z_]+), certificate, certificate\.encoded_len\(\)\)\?;$"),
    ]
    ordered = []
    for field, pattern in sites:
        found = re.search(pattern, body, re.M)
        if found is None:
            raise ValueError(f"Append wire projection: missing WAL writer field {field}")
        ordered.append((found.start(), field, keys[found[1]]))
    scalars = list(re.finditer(r"^    write_scalar\(&mut out, ([A-Z_]+), (\w+)\.0\);$", body, re.M))
    buffered = re.search(r"^    let mut prepared = Vec::with_capacity\(entries.len\(\)\);\n"
                         r"    for entry in (\w+) \{\n"
                         r"        let \(body, size\) = prepare_entry\(entry\)\?;\n"
                         r"        len = add_field\(len, size\)\?;\n"
                         r"        prepared.push\(\(body, size\)\);\n    \}", body, re.M)
    entries = re.search(r"^    for \(entry, size\) in prepared \{\n"
                        r"        write_entry\(&mut out, entry, size\)\?;\n    \}", body, re.M)
    source = re.search(r"if let Entry::Records\(records\) = entry \{\n"
                       r" +let size = records.iter\(\).try_fold\(0, \|len, record\| add_field\(len, record.len\(\)\)\)\?;\n"
                       r" +Ok\(\(EntryBody::Records\((records|&\[\])\), size\)\)", prepare)
    run = re.search(r"EntryBody::Records\(records\) => \{\n"
                    r" +let start = start_field\(out, ([A-Z_]+), len\)\?;\n"
                    r" +for record in records \{\n"
                    r" +checked_bytes\(out, ([A-Z_]+), record\)\?;\n +\}", entry)
    if len(scalars) != 4 or buffered is None or entries is None or source is None or run is None:
        raise ValueError("Append wire projection: missing WAL writer scalar or record spans")
    ordered.extend((site.start(), site[2], keys[site[1]]) for site in scalars)
    ordered.append((entries.start(), buffered[1], keys[run[1]]))
    record = "record" if source[1] == "records" else "empty_record_run"
    return [(field, key) for _, field, key in sorted(ordered)] + [(record, keys[run[2]])]


def generated_append_wire(read):
    def fields(items):
        return ", ".join(f'("{field}", {key})' for field, key in items)

    keys = wire_keys(read(WIRE))
    codec = read(CODEC)
    wal = read(WAL)
    if ("pub(super) use wal_bytes::{decode_u128, encode_u128};" not in read(KEEPER)
            or "keeper::{decode_u128, encode_u128}," not in codec
            or "pub(super) use append_write::encode as encode_wal_request_after;" not in codec
            or "pub(super) use append_replay::decode as decode_wal_request;" not in codec
            or "codec::encode_wal_request_after(request, |request_len| {" not in wal
            or "codec::decode_wal_request(self)?" not in wal
            or "codec::decode_wal_request(payload.slice_ref(request))?" not in wal):
        raise ValueError("Append wire projection: missing WAL entry codec call sites")
    writer = fields(schema_fields(codec))
    reader = fields(reader_fields(keys, read(REPLAY)))
    wal_source = read(WRITER)
    if "encode_request_after, encode_u128, invalid," not in wal_source:
        raise ValueError("Append wire projection: missing shared stream encoder")
    wal_writer = fields(wal_writer_fields(keys, wal_source))
    return f"""
namespace stream_wal

def append_writer : List (String × Nat) := [{writer}]

def append_reader : List (String × Nat) := [{reader}]

def append_wal_writer : List (String × Nat) := [{wal_writer}]

end stream_wal
"""
