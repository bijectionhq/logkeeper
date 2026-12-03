//! `contract-check`: replays an exported log history and checks it
//! (`logkeeper_contract::conformance::log_history::check`).
//!
//! Input on stdin: a header line `{"version":14}`, then one
//! `conformance::log_history::Call` per line, as serde JSON. Exits 0 when
//! the history checks, 1 with each violation on stderr otherwise.

use logkeeper_contract::conformance::log_history::{Call, VERSION, check};
use serde::Deserialize;
use std::io::{self, BufRead};
use std::process::ExitCode;

#[derive(Deserialize)]
struct Header {
    version: u8,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn parse(input: impl BufRead) -> io::Result<Vec<Call>> {
    let mut lines = input.lines();
    let header: Header = serde_json::from_str(
        &lines
            .next()
            .ok_or_else(|| invalid("empty history"))??,
    )
    .map_err(|e| invalid(format!("header: {e}")))?;
    if header.version != VERSION {
        return Err(invalid(format!(
            "history version {} (this checker reads {VERSION})",
            header.version
        )));
    }
    let mut calls = Vec::new();
    for (n, line) in lines.enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        calls.push(
            serde_json::from_str(&line).map_err(|e| invalid(format!("line {}: {e}", n + 2)))?,
        );
    }
    Ok(calls)
}

fn main() -> ExitCode {
    let calls = match parse(io::stdin().lock()) {
        Ok(calls) => calls,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    match check(&calls) {
        Ok(()) => {
            println!("ok: {} calls", calls.len());
            ExitCode::SUCCESS
        }
        Err(violations) => {
            for violation in violations {
                eprintln!("{violation}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_history_checks_and_a_wrong_version_refuses() {
        let header = format!("{{\"version\":{VERSION}}}\n");
        let calls = parse(header.as_bytes()).unwrap();
        assert!(calls.is_empty());
        let old = format!("{{\"version\":{}}}\n", VERSION - 1);
        assert!(parse(old.as_bytes()).is_err());
    }
}
