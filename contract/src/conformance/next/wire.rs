//! Version 3 JSONL exporter. Strings in this format are fixed operation names;
//! all history payloads, positions and identities are integer fields. Byte
//! strings (genesis bytes, node keys, scope names) are arrays of integers.
//!
//! Version 3 follows revision 3 of the contract: `create` carries the
//! canonical genesis bytes (limits, scopes, quiet, config and durability come
//! from them), a session carries its node key, node id, certificate scope and
//! steward role, `claim` names its tenure kind, `release` names its addressee,
//! `end` carries `dispose`, and a view reports the tenure's writer key and
//! node, its release, the tail's writer scope and the archive cut.

use super::history::{Call, Op, limits_of};
use crate::{
    next::{JournalError, Mode, Result, Scope, StreamId, Tenure},
    spec::{Mut, Obs, Value},
};
use std::{
    env,
    fmt::{self, Write as _},
    fs::OpenOptions,
    io::{self, Write as _},
};

struct Optional<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for Optional<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(out),
            None => out.write_str("null"),
        }
    }
}

fn tenure(value: Tenure) -> &'static str {
    match value {
        Tenure::Writer => "\"writer\"",
        Tenure::Custody => "\"custody\"",
    }
}

fn comma_separated<T>(out: &mut String, items: &[T], element: impl Fn(&mut String, &T)) {
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        element(out, item);
    }
    out.push(']');
}

fn bytes(out: &mut String, payload: &[u8]) {
    comma_separated(out, payload, |out, byte| write!(out, "{byte}").unwrap());
}

fn scope(out: &mut String, scope: &Scope) {
    out.push_str("{\"cell\":");
    bytes(out, scope.cell.as_str().as_bytes());
    out.push_str(",\"pool\":");
    bytes(out, scope.pool.as_str().as_bytes());
    out.push('}');
}

fn operation(out: &mut String, op: &Op) -> fmt::Result {
    match op {
        Op::Mutation(Mut::Create(genesis)) => {
            write!(
                out,
                "{{\"kind\":\"create\",\"stream\":{},\"genesis\":",
                genesis.stream_id().0
            )?;
            bytes(out, &genesis.bytes());
            out.write_char('}')
        }
        Op::Mutation(Mut::Extend(epoch, to)) => {
            write!(
                out,
                "{{\"kind\":\"extend\",\"epoch\":{},\"journal\":{},\"writer_scope\":",
                epoch.0, to.journal.0
            )?;
            scope(out, &to.writer_scope);
            out.push_str(",\"reader_scope\":");
            scope(out, &to.reader_scope);
            out.write_char('}')
        }
        Op::Mutation(Mut::Claim(epoch, kind)) => write!(
            out,
            "{{\"kind\":\"claim\",\"epoch\":{},\"tenure\":{}}}",
            epoch.0,
            tenure(*kind)
        ),
        Op::Mutation(Mut::Release(epoch, to)) => write!(
            out,
            "{{\"kind\":\"release\",\"epoch\":{},\"to\":{}}}",
            epoch.0,
            Optional(to.map(|node| node.0))
        ),
        Op::Mutation(Mut::Append(epoch, at, records)) => {
            write!(
                out,
                "{{\"kind\":\"append\",\"epoch\":{},\"at\":{},\"records\":",
                epoch.0, at.0
            )?;
            // A plain record is its byte array; a masking record (CONTRACT
            // §5a) is `{"bytes":[..],"masking":true}`.
            comma_separated(out, records, |out, record| {
                if record.masking {
                    out.push_str("{\"bytes\":");
                    bytes(out, &record.bytes);
                    out.push_str(",\"masking\":true}");
                } else {
                    bytes(out, &record.bytes);
                }
            });
            out.write_char('}')
        }
        Op::Mutation(Mut::Trim(epoch, through)) => write!(
            out,
            "{{\"kind\":\"trim\",\"epoch\":{},\"through\":{}}}",
            epoch.0, through.0
        ),
        Op::Mutation(Mut::End(epoch, size, dispose)) => write!(
            out,
            "{{\"kind\":\"end\",\"epoch\":{},\"size\":{},\"dispose\":{dispose}}}",
            epoch.0, size.0
        ),
        Op::Observation(Obs::Head(mode)) => {
            let mode = match mode {
                Mode::Linearizable => "linearizable",
                Mode::Acknowledged => "acknowledged",
            };
            write!(out, "{{\"kind\":\"head\",\"mode\":\"{mode}\"}}")
        }
        Op::Observation(Obs::Read(from, max)) => {
            write!(
                out,
                "{{\"kind\":\"read\",\"from\":{},\"max\":{max}}}",
                from.0
            )
        }
    }
}

fn response(out: &mut String, result: &Result<Value>) -> fmt::Result {
    match result {
        Ok(Value::Unit) => out.write_str("{\"kind\":\"unit\"}"),
        Ok(Value::Position(lsn)) => write!(out, "{{\"kind\":\"position\",\"lsn\":{}}}", lsn.0),
        Ok(Value::Stream(stream)) => write!(out, "{{\"kind\":\"stream\",\"stream\":{}}}", stream.0),
        Ok(Value::View(v)) => {
            write!(
                out,
                "{{\"kind\":\"view\",\"head\":{},\"floor\":{},\"epoch\":{},\"tenure\":{},\"mine\":{},\"ended\":{},\"retained_bytes\":{},\"archived\":{},\"holder_node\":{},\"released\":{},\"released_to\":{},\"writer_scope\":",
                v.head.0,
                v.floor.0,
                Optional(v.epoch.map(|epoch| epoch.0)),
                Optional(v.tenure.map(tenure)),
                v.mine,
                v.ended,
                Optional(v.retained_bytes),
                v.archived.0,
                Optional(v.holder_node.map(|node| node.0)),
                v.released,
                Optional(v.released_to.map(|node| node.0)),
            )?;
            scope(out, &v.writer_scope);
            out.push_str(",\"writer\":");
            match &v.writer {
                Some(key) => bytes(out, key),
                None => out.push_str("null"),
            }
            out.push_str(",\"fork\":");
            match &v.fork {
                Some(basis) => {
                    write!(
                        out,
                        "{{\"parent\":{},\"at\":{},\"image\":",
                        basis.parent.0, basis.at.0
                    )?;
                    bytes(out, &basis.image);
                    write!(out, ",\"cap\":{}}}", Optional(basis.cap))?;
                }
                None => out.push_str("null"),
            }
            write!(out, ",\"last_masking\":{}", v.last_masking.0)?;
            out.write_char('}')
        }
        Ok(Value::Page(page)) => {
            write!(
                out,
                "{{\"kind\":\"page\",\"head\":{},\"floor\":{},\"ended\":{},\"records\":",
                page.head.0, page.floor.0, page.ended,
            )?;
            comma_separated(out, &page.records, |out, (lsn, record)| {
                write!(out, "[{},", lsn.0).unwrap();
                bytes(out, record);
                out.push(']');
            });
            out.write_char('}')
        }
        Err(JournalError::Fenced {
            current,
            tenure: role,
        }) => write!(
            out,
            "{{\"kind\":\"fenced\",\"current\":{},\"tenure\":{}}}",
            current.0,
            tenure(*role)
        ),
        Err(JournalError::Active { quiet_ms }) => {
            write!(out, "{{\"kind\":\"active\",\"quiet_ms\":{quiet_ms}}}")
        }
        Err(JournalError::Conflict { head }) => {
            write!(out, "{{\"kind\":\"conflict\",\"head\":{}}}", head.0)
        }
        Err(JournalError::Trimmed { floor }) => {
            write!(out, "{{\"kind\":\"trimmed\",\"floor\":{}}}", floor.0)
        }
        Err(JournalError::TooLarge { max }) => {
            write!(out, "{{\"kind\":\"too_large\",\"max\":{max}}}")
        }
        Err(JournalError::Ended { size }) => {
            write!(out, "{{\"kind\":\"ended\",\"size\":{}}}", size.0)
        }
        Err(JournalError::Full) => out.write_str("{\"kind\":\"full\"}"),
        Err(JournalError::Unauthorized) => out.write_str("{\"kind\":\"unauthorized\"}"),
        Err(JournalError::NotFound) => out.write_str("{\"kind\":\"not_found\"}"),
        Err(JournalError::Unavailable) => out.write_str("{\"kind\":\"unavailable\"}"),
        Err(JournalError::Corrupted) => out.write_str("{\"kind\":\"corrupted\"}"),
    }
}

pub fn export_jsonl(stream: StreamId, calls: &[Call], verdict: bool) -> String {
    let limits = limits_of(calls);
    // Definite calls have response deadlines. An uncertain effect may appear later.
    // The original event endpoints determine which placements are admissible.
    let mut replay_order: Vec<_> = calls.iter().collect();
    replay_order.sort_by_key(|call| (call.unknown(), call.response, call.invocation));

    let mut out = String::new();
    write!(
        &mut out,
        "{{\"version\":4,\"stream\":{},\"limits\":{{\"max_record\":{},\"max_batch_bytes\":{},\"quota\":{}}},\"verdict\":{verdict},\"calls\":",
        stream.0, limits.max_record_bytes, limits.max_append_bytes, limits.quota_bytes,
    ).unwrap();
    comma_separated(&mut out, &replay_order, |out, call| {
        write!(
            out,
            "{{\"session\":{{\"proposal\":{},\"tenure\":{},\"key\":",
            call.session.proposal, tenure(call.tenure),
        ).unwrap();
        bytes(out, &call.session.key);
        write!(out, ",\"node\":{}", call.session.node.0).unwrap();
        out.push_str(",\"scope\":");
        scope(out, &call.session.scope);
        write!(
            out,
            ",\"steward\":{}}},\"invocation\":{},\"response\":{},\"op\":",
            call.session.steward, call.invocation, call.response,
        )
        .unwrap();
        operation(out, &call.op).unwrap();
        out.push_str(",\"result\":");
        response(out, &call.result).unwrap();
        out.push('}');
    });
    out.push_str("}\n");
    out
}

pub(super) fn export(name: &str, stream: StreamId, calls: &[Call], verdict: bool) {
    let Some(path) = env::var_os("LOGKEEPER_CONTRACT_HISTORIES") else {
        return;
    };
    let write = || -> io::Result<()> {
        let line = export_jsonl(stream, calls, verdict);
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.lock()?;
        file.write_all(line.as_bytes())
    };
    write().unwrap_or_else(|error| panic!("{name}: export history {stream:?}: {error}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::next::session;

    #[test]
    fn exports_definite_calls_by_response_before_uncertain_calls() {
        let call = |invocation, response, error| Call {
            session: session(0),
            tenure: Tenure::Writer,
            op: Obs::Head(Mode::Acknowledged).into(),
            invocation,
            response,
            result: Err(error),
        };
        let calls = [
            call(2, 5, JournalError::Unavailable),
            call(3, 10, JournalError::NotFound),
            call(0, 4, JournalError::Corrupted),
            call(6, 8, JournalError::NotFound),
        ];
        let row = export_jsonl(StreamId(1), &calls, true);
        let intervals: Vec<_> = row
            .split("\"invocation\":")
            .skip(1)
            .map(|fields| fields.split(",\"op\":").next().unwrap())
            .collect();
        assert_eq!(
            intervals,
            [
                "6,\"response\":8",
                "3,\"response\":10",
                "0,\"response\":4",
                "2,\"response\":5",
            ],
        );
    }
}
