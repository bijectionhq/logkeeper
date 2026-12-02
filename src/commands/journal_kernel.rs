//! Operator commands for the authenticated kernel journal.

use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::{self, Write},
    path::Path,
    time::Duration,
};

use journal_history::{
    attest::{Anchor, Archive, Cut, verify_archive, verify_cut},
    kernel::{Params, QUIET_MIN_MS},
};
use logkeeper::stream::{
    journal::{
        self,
        kernel::{self, ClientTransport},
    },
    keeper::Limits,
    transport::{self, Credentials},
};

type CommandResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub(super) const USAGE: &str = "Usage: logkeeper journal kernel init --url URL --tls DIR --out ANCHOR\n       logkeeper journal kernel <verify-cut|verify-archive> --anchor FILE --proof FILE";

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const BOOTSTRAP_MEMBERS: u8 = 5;

pub(super) async fn run(args: &[String]) -> CommandResult<()> {
    let Some((verb, flags)) = args.split_first() else {
        return Err(USAGE.into());
    };
    match verb.as_str() {
        "verify-cut" | "verify-archive" => verify(verb, flags),
        "init" => {
            let flags = options(flags, &["--url", "--tls", "--out"])?;
            init(
                required(&flags, "--url")?,
                required(&flags, "--tls")?,
                required(&flags, "--out")?,
            )
            .await
        }
        _ => Err(USAGE.into()),
    }
}

pub(super) async fn init(url: &str, tls: &str, out: &str) -> CommandResult<()> {
    let endpoints = url.strip_prefix("logkeeper+tls://").ok_or(USAGE)?;
    if endpoints.split(',').count() != usize::from(BOOTSTRAP_MEMBERS) {
        return Err("kernel journal init requires five keeper endpoints".into());
    }
    let credentials = Credentials::from_directory(Path::new(tls));
    let (transport, entries) = ClientTransport::discover(&credentials, url, RPC_TIMEOUT).await?;
    let keepers: Vec<_> = entries.iter().map(|(id, _)| *id).collect();
    let url = transport::named_url(&entries);
    let limits = Limits::default();
    let params = Params {
        n: BOOTSTRAP_MEMBERS,
        quiet_ms: QUIET_MIN_MS,
        quota_bytes: limits.stream_quota_bytes,
        max_record_bytes: limits.max_record_bytes,
        max_batch_bytes: limits.round_bytes_per_stream.try_into()?,
    };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)?;
    let anchor = match kernel::init(
        &transport,
        &keepers,
        journal::new_journal_id(),
        params,
        Duration::from_secs(60),
    )
    .await
    {
        Ok(anchor) => anchor,
        Err(error) => {
            drop(file);
            fs::remove_file(out)?;
            return Err(error.into());
        }
    };
    file.write_all(&anchor.bytes())?;
    file.sync_all()?;
    println!("{url}");
    Ok(())
}

fn verify(verb: &str, flags: &[String]) -> CommandResult<()> {
    let flags = options(flags, &["--anchor", "--proof"])?;
    let anchor = Anchor::decode(&fs::read(required(&flags, "--anchor")?)?)?;
    let proof = fs::read(required(&flags, "--proof")?)?;
    let (stream, end) = if verb == "verify-cut" {
        let cut = verify_cut(&anchor, &Cut::decode(&proof)?)?;
        (cut.chain().stream(), cut.end())
    } else {
        let archive = verify_archive(&anchor, &Archive::decode(&proof)?)?;
        (archive.cut().chain().stream(), archive.cut().end())
    };
    println!("{:032x} {}", stream.0, end.0);
    Ok(())
}

fn options<'a>(args: &'a [String], allowed: &[&str]) -> CommandResult<BTreeMap<&'a str, &'a str>> {
    let pairs = args.chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return Err(USAGE.into());
    }
    let mut options = BTreeMap::new();
    for pair in pairs {
        let flag = pair[0].as_str();
        let value = pair[1].as_str();
        if !allowed.contains(&flag)
            || value.starts_with("--")
            || options.insert(flag, value).is_some()
        {
            return Err(USAGE.into());
        }
    }
    Ok(options)
}

fn required<'a>(options: &BTreeMap<&str, &'a str>, flag: &str) -> CommandResult<&'a str> {
    options
        .get(flag)
        .copied()
        .ok_or_else(|| format!("missing {flag}\n{USAGE}").into())
}
