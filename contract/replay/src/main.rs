use bytes::Bytes;
use journal_contract::{
    conformance::next::history::{Call, Op, linearizable},
    next::{
        CellId, Epoch, ForkBasis, Genesis, JournalError, JournalId, KeyDigest, Lsn, Mode, NodeId, Page,
        Placement, PoolId, Record, Result, Scope, StreamId, Tenure, View,
    },
    spec::{Limits, Mut, Obs, Session, Value},
};
use serde::Deserialize;
use serde_json::Value as Json;
use std::io::{self, BufRead};

#[derive(Deserialize)]
struct History {
    version: u8,
    stream: u128,
    limits: WireLimits,
    calls: Vec<WireCall>,
}

#[derive(Deserialize)]
struct WireScope {
    cell: Vec<u8>,
    pool: Vec<u8>,
}

impl TryFrom<WireScope> for Scope {
    type Error = io::Error;

    fn try_from(scope: WireScope) -> io::Result<Self> {
        let name = |bytes: Vec<u8>| String::from_utf8(bytes).map_err(|_| invalid("scope name"));
        Ok(Scope {
            cell: CellId::new(name(scope.cell)?).ok_or_else(|| invalid("cell name"))?,
            pool: PoolId::new(name(scope.pool)?).ok_or_else(|| invalid("pool name"))?,
        })
    }
}

/// A plain record is its byte array; a masking record (CONTRACT §5a) is
/// `{"bytes":[..],"masking":true}`.
#[derive(Deserialize)]
#[serde(untagged)]
enum WireRecord {
    Plain(Vec<u8>),
    Framed { bytes: Vec<u8>, masking: bool },
}

impl From<WireRecord> for Record {
    fn from(record: WireRecord) -> Self {
        match record {
            WireRecord::Plain(bytes) => Record::plain(bytes),
            WireRecord::Framed { bytes, masking } => Record {
                bytes: Bytes::from(bytes),
                masking,
            },
        }
    }
}

#[derive(Deserialize)]
struct WireFork {
    parent: u128,
    at: u64,
    image: [u8; 32],
    /// Microseconds; `null` is uncapped.
    cap: Option<i64>,
}

impl From<WireFork> for ForkBasis {
    fn from(fork: WireFork) -> Self {
        ForkBasis {
            parent: StreamId(fork.parent),
            at: Lsn(fork.at),
            image: fork.image,
            cap: fork.cap,
        }
    }
}

#[derive(Deserialize)]
struct WireLimits {
    max_record: usize,
    max_batch_bytes: usize,
    quota: u64,
}

#[derive(Deserialize)]
struct WireCall {
    session: WireSession,
    invocation: usize,
    response: usize,
    op: Json,
    result: Json,
}

#[derive(Deserialize)]
struct WireSession {
    proposal: u128,
    tenure: WireTenure,
    key: KeyDigest,
    node: u128,
    scope: WireScope,
    steward: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireTenure {
    Writer,
    Custody,
}

impl From<WireTenure> for Tenure {
    fn from(tenure: WireTenure) -> Self {
        match tenure {
            WireTenure::Writer => Self::Writer,
            WireTenure::Custody => Self::Custody,
        }
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn field<T: serde::de::DeserializeOwned>(value: &Json, name: &str) -> io::Result<T> {
    let field = value
        .get(name)
        .ok_or_else(|| invalid(format!("missing {name} field")))?;
    serde_json::from_value(field.clone()).map_err(|error| invalid(format!("{name}: {error}")))
}

fn decode_op(op: &Json, stream: StreamId) -> io::Result<Op> {
    let epoch = || field(op, "epoch").map(Epoch);
    let kind = field::<String>(op, "kind")?;
    Ok(match kind.as_str() {
        "create" => {
            let bytes: Vec<u8> = field(op, "genesis")?;
            let genesis = Genesis::decode(&bytes).ok_or_else(|| invalid("invalid genesis"))?;
            if field::<u128>(op, "stream")? != stream.0 || genesis.stream_id() != stream {
                return Err(invalid("create address does not match the envelope"));
            }
            Mut::Create(genesis).into()
        }
        "extend" => Mut::Extend(
            epoch()?,
            Placement {
                journal: JournalId(field(op, "journal")?),
                writer_scope: field::<WireScope>(op, "writer_scope")?.try_into()?,
                reader_scope: field::<WireScope>(op, "reader_scope")?.try_into()?,
            },
        )
        .into(),
        "claim" => Mut::Claim(epoch()?, field::<WireTenure>(op, "tenure")?.into()).into(),
        "release" => Mut::Release(epoch()?, field::<Option<u128>>(op, "to")?.map(NodeId)).into(),
        "append" => {
            let records: Vec<WireRecord> = field(op, "records")?;
            let records = records.into_iter().map(Record::from).collect();
            Mut::Append(epoch()?, Lsn(field(op, "at")?), records).into()
        }
        "trim" => Mut::Trim(epoch()?, Lsn(field(op, "through")?)).into(),
        "end" => Mut::End(epoch()?, Lsn(field(op, "size")?), field(op, "dispose")?).into(),
        "head" => Obs::Head(match field::<String>(op, "mode")?.as_str() {
            "linearizable" => Mode::Linearizable,
            "acknowledged" => Mode::Acknowledged,
            _ => return Err(invalid("unknown head mode")),
        })
        .into(),
        "read" => Obs::Read(Lsn(field(op, "from")?), field(op, "max")?).into(),
        _ => return Err(invalid(format!("unknown operation {kind}"))),
    })
}

fn decode_result(value: &Json) -> io::Result<Result<Value>> {
    let kind = field::<String>(value, "kind")?;
    Ok(match kind.as_str() {
        "unit" => Ok(Value::Unit),
        "position" => Ok(Value::Position(Lsn(field(value, "lsn")?))),
        "stream" => Ok(Value::Stream(StreamId(field(value, "stream")?))),
        "view" => Ok(Value::View(View {
            head: Lsn(field(value, "head")?),
            floor: Lsn(field(value, "floor")?),
            epoch: field(value, "epoch")?,
            tenure: field::<Option<WireTenure>>(value, "tenure")?.map(Tenure::from),
            mine: field(value, "mine")?,
            ended: field(value, "ended")?,
            retained_bytes: field(value, "retained_bytes")?,
            writer: field(value, "writer")?,
            holder_node: field::<Option<u128>>(value, "holder_node")?.map(NodeId),
            released: field(value, "released")?,
            released_to: field::<Option<u128>>(value, "released_to")?.map(NodeId),
            writer_scope: field::<WireScope>(value, "writer_scope")?.try_into()?,
            archived: Lsn(field(value, "archived")?),
            fork: field::<Option<WireFork>>(value, "fork")?.map(ForkBasis::from),
            last_masking: Lsn(field(value, "last_masking")?),
        })),
        "page" => Ok(Value::Page(Page {
            head: Lsn(field(value, "head")?),
            floor: Lsn(field(value, "floor")?),
            ended: field(value, "ended")?,
            records: field(value, "records")?,
        })),
        "fenced" => Err(JournalError::Fenced {
            current: Epoch(field(value, "current")?),
            tenure: field::<WireTenure>(value, "tenure")?.into(),
        }),
        "active" => Err(JournalError::Active {
            quiet_ms: field(value, "quiet_ms")?,
        }),
        "conflict" => Err(JournalError::Conflict {
            head: Lsn(field(value, "head")?),
        }),
        "trimmed" => Err(JournalError::Trimmed {
            floor: Lsn(field(value, "floor")?),
        }),
        "too_large" => Err(JournalError::TooLarge {
            max: field(value, "max")?,
        }),
        "ended" => Err(JournalError::Ended {
            size: Lsn(field(value, "size")?),
        }),
        "full" => Err(JournalError::Full),
        "unauthorized" => Err(JournalError::Unauthorized),
        "not_found" => Err(JournalError::NotFound),
        "unavailable" => Err(JournalError::Unavailable),
        "corrupted" => Err(JournalError::Corrupted),
        _ => return Err(invalid(format!("unknown result {kind}"))),
    })
}

/// Checks one version 4 JSONL row and returns the Rust verdict.
pub fn replay_jsonl(line: &str) -> io::Result<bool> {
    let history: History = serde_json::from_str(line)?;
    if history.version != 4 {
        return Err(invalid("unsupported contract history version"));
    }
    let stream = StreamId(history.stream);
    let calls: io::Result<Vec<_>> = history
        .calls
        .into_iter()
        .map(|call| {
            Ok(Call {
                session: Session {
                    proposal: call.session.proposal,
                    key: call.session.key,
                    node: NodeId(call.session.node),
                    scope: call.session.scope.try_into()?,
                    steward: call.session.steward,
                },
                tenure: call.session.tenure.into(),
                invocation: call.invocation,
                response: call.response,
                op: decode_op(&call.op, stream)?,
                result: decode_result(&call.result)?,
            })
        })
        .collect();
    let calls = calls?;
    // The limits are informative since version 3: the checker takes them from
    // the created genesis. A row whose envelope disagrees is malformed.
    let limits = Limits {
        max_record_bytes: history.limits.max_record,
        max_append_bytes: history.limits.max_batch_bytes,
        quota_bytes: history.limits.quota,
    };
    let created = calls.iter().find_map(|call| match &call.op {
        Op::Mutation(Mut::Create(genesis)) => Some(Limits::of(genesis.spec())),
        _ => None,
    });
    if created.is_some_and(|created| created != limits) {
        return Err(invalid("envelope limits do not match the genesis"));
    }
    Ok(linearizable(&calls))
}

fn main() -> io::Result<()> {
    for (number, line) in io::stdin().lock().lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let accepted = replay_jsonl(&line)
            .map_err(|error| invalid(format!("history line {}: {error}", number + 1)))?;
        println!("{{\"accepted\":{accepted}}}");
    }
    Ok(())
}
