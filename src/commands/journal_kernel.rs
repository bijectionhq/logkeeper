//! Operator commands for the authenticated kernel journal.

use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};

use journal_history::{
    KeeperId, Lsn,
    attest::{Anchor, Archive, Cut, verify_archive, verify_cut},
    kernel::{Params, QUIET_MIN_MS},
};
use logkeeper::stream::{
    journal::{
        self,
        kernel::{self, ClientTransport, Operator, RosterOperation},
    },
    keeper::Limits,
    transport::{self, Credentials},
};

type CommandResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub(super) const USAGE: &str = "Usage: logkeeper journal kernel init --url URL --tls DIR --out ANCHOR\n       logkeeper journal kernel <enroll|rotate|retire> --url URL --tls DIR --anchor FILE --keeper UUID\n       logkeeper journal kernel reconfigure --url URL --tls DIR --anchor FILE --slot INDEX --keeper UUID\n       logkeeper journal kernel end --url URL --tls DIR --anchor FILE --size N\n       logkeeper journal kernel <cut|archive> --url URL --tls DIR --anchor FILE --out PROOF\n       logkeeper journal kernel <verify-cut|verify-archive> --anchor FILE --proof FILE";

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
        "enroll" | "rotate" | "retire" => {
            let flags = options(flags, &["--url", "--tls", "--anchor", "--keeper"])?;
            let keeper = keeper(&flags)?;
            let change = match verb.as_str() {
                "enroll" => RosterOperation::Enroll(keeper),
                "rotate" => RosterOperation::Rotate(keeper),
                _ => RosterOperation::Retire(keeper),
            };
            let at = operator(&flags)?.change_roster(change).await?;
            println!("{}", at.0);
            Ok(())
        }
        "reconfigure" => {
            let flags = options(flags, &["--url", "--tls", "--anchor", "--slot", "--keeper"])?;
            let slot = required(&flags, "--slot")?.parse()?;
            operator(&flags)?.reconfigure(slot, keeper(&flags)?).await?;
            Ok(())
        }
        "end" => {
            let flags = options(flags, &["--url", "--tls", "--anchor", "--size"])?;
            let size = Lsn(required(&flags, "--size")?.parse()?);
            operator(&flags)?.end(size).await?;
            Ok(())
        }
        "cut" | "archive" => {
            let flags = options(flags, &["--url", "--tls", "--anchor", "--out"])?;
            let out = required(&flags, "--out")?;
            let operator = operator(&flags)?;
            let proof = if verb == "cut" {
                operator.cut().await?.bytes()?
            } else {
                operator.archive().await?.bytes()?
            };
            write_new(out, &proof)?;
            Ok(())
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

fn operator(flags: &BTreeMap<&str, &str>) -> CommandResult<Operator> {
    let anchor = Arc::new(Anchor::decode(&fs::read(required(flags, "--anchor")?)?)?);
    let entries = transport::journal_url_entries(required(flags, "--url")?)?;
    let keepers = entries.iter().map(|(id, _)| *id).collect();
    let transport = Arc::new(ClientTransport::new(
        &credentials(flags)?,
        &entries,
        RPC_TIMEOUT,
    )?);
    Ok(Operator::new(anchor, transport, keepers))
}

fn credentials(flags: &BTreeMap<&str, &str>) -> CommandResult<Credentials> {
    Ok(Credentials::from_directory(Path::new(required(
        flags, "--tls",
    )?)))
}

fn keeper(flags: &BTreeMap<&str, &str>) -> CommandResult<KeeperId> {
    Ok(KeeperId(
        uuid::Uuid::parse_str(required(flags, "--keeper")?)?.as_u128(),
    ))
}

fn write_new(path: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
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
