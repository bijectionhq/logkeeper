//! Operator commands for a journal: bootstrap and roster records.
//!
//! Every command authenticates with a node certificate (IMPLEMENTATION
//! §2.5). `init` and the roster verbs run as the journal's pool manager
//! (`role:pool`, `journal:<id>`): the journal log's writer scope is the
//! scope of the certificate that bootstrapped it.

use std::{collections::BTreeMap, error::Error, fs, io::Write, path::Path, sync::Arc, time::Duration};

use journal_history::{
    JournalId, KeeperId, Lsn,
    attest::Anchor,
    kernel::{Params, QUIET_MIN_MS},
};
use logkeeper::stream::{
    journal::kernel::{self, Operator, RosterOperation},
    keeper::Limits,
    transport::{self, Discovery, NodeIdentity, StaticDiscovery},
    writer::{Keepers, Network},
};

type CommandResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub(super) const USAGE: &str = "Usage: logkeeper journal init --journal HEX --voters N --keepers UUID@HOST:PORT,... --certificate PEM --private-key PEM --ca PEM --out ANCHOR\n       logkeeper journal kernel <enroll|rotate|retire> --anchor FILE --keeper UUID --certificate PEM --private-key PEM --ca PEM [--keepers UUID@HOST:PORT,...]\n       logkeeper journal kernel end --anchor FILE --size N --certificate PEM --private-key PEM --ca PEM [--keepers UUID@HOST:PORT,...]";

const INIT_DEADLINE: Duration = Duration::from_secs(60);
const IDENTITY: [&str; 3] = ["--certificate", "--private-key", "--ca"];

pub(super) async fn run(args: &[String]) -> CommandResult<()> {
    let Some((verb, flags)) = args.split_first() else {
        return Err(USAGE.into());
    };
    match verb.as_str() {
        "init" => {
            let flags = options(
                flags,
                &[&["--journal", "--voters", "--keepers", "--out"][..], &IDENTITY].concat(),
            )?;
            init(&flags).await
        }
        "enroll" | "rotate" | "retire" => {
            let flags = options(
                flags,
                &[&["--anchor", "--keeper", "--keepers"][..], &IDENTITY].concat(),
            )?;
            let keeper = parse_keeper(required(&flags, "--keeper")?)?;
            let change = match verb.as_str() {
                "enroll" => RosterOperation::Enroll(keeper),
                "rotate" => RosterOperation::Rotate(keeper),
                _ => RosterOperation::Retire(keeper),
            };
            let at = operator(&flags).await?.change_roster(change).await?;
            println!("{}", at.0);
            Ok(())
        }
        "end" => {
            let flags = options(
                flags,
                &[&["--anchor", "--size", "--keepers"][..], &IDENTITY].concat(),
            )?;
            let size = Lsn(required(&flags, "--size")?.parse()?);
            operator(&flags).await?.end(size).await?;
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

/// Bootstraps the journal's own log on `--voters` keepers (3 for a data
/// journal, 5 for the region anchor journal, OD-SP4) and writes its anchor.
async fn init(flags: &BTreeMap<&str, &str>) -> CommandResult<()> {
    let journal = JournalId(u128::from_str_radix(required(flags, "--journal")?, 16)?);
    if journal.0 == 0 {
        return Err("--journal must be nonzero".into());
    }
    let voters: u8 = required(flags, "--voters")?.parse()?;
    let list = required(flags, "--keepers")?;
    let keepers = list
        .split(',')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (id, _) = entry.split_once('@').ok_or(USAGE)?;
            parse_keeper(id)
        })
        .collect::<CommandResult<Vec<_>>>()?;
    let identity = identity(flags)?;
    let scope = identity.caller().scope.clone();
    let transport = transport::connect(identity, Arc::new(StaticDiscovery::parse(list)?));
    let limits = Limits::default();
    let params = Params {
        n: voters,
        quiet_ms: QUIET_MIN_MS,
        quota_bytes: limits.stream_quota_bytes,
        max_record_bytes: limits.max_record_bytes,
        max_batch_bytes: limits.round_bytes_per_stream.try_into()?,
    };
    let out = required(flags, "--out")?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)?;
    let anchor = match kernel::init(
        transport.as_ref(),
        &keepers,
        journal,
        params,
        scope,
        INIT_DEADLINE,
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
    Ok(())
}

async fn operator(flags: &BTreeMap<&str, &str>) -> CommandResult<Operator> {
    let anchor = Anchor::decode(&fs::read(required(flags, "--anchor")?)?)?;
    let journal = anchor.genesis().journal;
    let discovery: Arc<dyn Discovery> = match flags.get("--keepers") {
        Some(list) => Arc::new(StaticDiscovery::parse(list)?),
        None => transport::environment_discovery()?,
    };
    let transport = transport::connect(identity(flags)?, discovery);
    // The operator writes the journal's own log, whose segments are placed
    // on the journal's roster and located through the anchor.
    let store = logkeeper::stream::archive::environment_store().await?;
    let keepers = Keepers::open(
        journal,
        Network {
            transport,
            store,
            anchors: vec![anchor],
        },
    );
    Ok(Operator::new(keepers, journal))
}

fn identity(flags: &BTreeMap<&str, &str>) -> CommandResult<NodeIdentity> {
    Ok(NodeIdentity::load_with_ca(
        Path::new(required(flags, "--certificate")?),
        Path::new(required(flags, "--private-key")?),
        Path::new(required(flags, "--ca")?),
    )?)
}

fn parse_keeper(id: &str) -> CommandResult<KeeperId> {
    Ok(KeeperId(uuid::Uuid::parse_str(id)?.as_u128()))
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
