use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use logkeeper::{PreparedJournal, ServerOptions};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[cfg(not(feature = "ordered-daemon"))]
const USAGE: &str = "Usage: logkeeper <listen-address> <journal-directory> <journal-id>";

#[cfg(feature = "ordered-daemon")]
const USAGE: &str = "Usage: logkeeper <listen-address> <journal-directory> <journal-id>\n       logkeeper ordered <initialize|serve> <installed-manifest.json>\n       logkeeper ordered reserve-repair <target-manifest> <deployment-id> <ticket>\n       logkeeper ordered seal-repair <source-manifest> <target-group.json> <package> <ticket>...\n       logkeeper ordered install-repair <target-manifest> <deployment-id> <package>\n       logkeeper ordered route <installed-manifest> <deployment-id>\n       logkeeper ordered enroll <control-manifest> <worker-id> [prior-serial]\n       logkeeper ordered withdraw <control-manifest> <worker-id> <serial>\n       logkeeper ordered dispose-worker <control-manifest> <worker-id> <serial> <disposition-sha256>";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--help"] {
        println!("{USAGE}");
        #[cfg(feature = "stream")]
        println!("       logkeeper keeper --config FILE [--log-format human|json]");
        #[cfg(feature = "stream")]
        println!(
            "       {}",
            &logkeeper::stream::repair::USAGE["Usage: ".len()..]
        );
        #[cfg(feature = "stream")]
        println!("       {}", &FENCE_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &RECOVER_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &INSPECT_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &VERIFY_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &FORGET_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &JOURNAL_INIT_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &JOURNAL_ROSTER_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!("       {}", &DEV_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!(
            "       logkeeper keeper dump-segment (--config FILE --segment ID | --file PATH) [--limit N] [--json]"
        );
        #[cfg(feature = "stream")]
        println!("       {}", &DEBUG_BUNDLE_USAGE["Usage: ".len()..]);
        #[cfg(feature = "stream")]
        println!(
            "       {}",
            &logkeeper::stream::consensus::ADMIN_USAGE["Usage: ".len()..]
        );
        #[cfg(feature = "stream")]
        println!("       logkeeper keeper clear-quarantine --config FILE --stream UUID");
        #[cfg(feature = "stream")]
        println!("       logkeeper keeper salvage --config FILE");
        return ExitCode::SUCCESS;
    }
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(feature = "stream")]
    if args.first().is_some_and(|arg| arg == "admin") {
        let outcome = logkeeper::stream::consensus::admin_command(&args[1..]).await?;
        if outcome.json {
            println!("{}", serde_json::to_string_pretty(&outcome.report)?);
        } else {
            print!(
                "{}",
                logkeeper::stream::consensus::render_report(&outcome.report)
            );
        }
        if !outcome.ok {
            return Err("the command did not fully succeed; see the report".into());
        }
        return Ok(());
    }
    #[cfg(feature = "stream")]
    if args.first().is_some_and(|arg| arg == "journal") {
        return journal_command(&args[1..]).await;
    }
    #[cfg(feature = "stream")]
    if args.first().is_some_and(|arg| arg == "dev") {
        return dev(&args[1..]).await;
    }
    #[cfg(feature = "stream")]
    if args.first().is_some_and(|arg| arg == "repair") {
        let stop = CancellationToken::new();
        let repairing = logkeeper::stream::repair::command(&args[1..], stop.clone());
        tokio::pin!(repairing);
        tokio::select! {
            result = &mut repairing => result?,
            signal = shutdown_signal() => {
                stop.cancel();
                repairing.await?;
                signal?;
            }
        }
        return Ok(());
    }
    #[cfg(feature = "stream")]
    if args.first().is_some_and(|arg| arg == "keeper") {
        if let [_, action, flag, file, confirm, keeper] = args
            && action == "fence-recovery"
            && flag == "--config"
            && confirm == "--acknowledge-keeper-retirement"
        {
            let config = logkeeper::stream::consensus::Config::read(std::path::Path::new(file))?;
            let proof = config.fence_recovery(uuid::Uuid::parse_str(keeper)?)?;
            println!("{}", serde_json::to_string(&proof)?);
            return Ok(());
        }
        if args.get(1).is_some_and(|action| action == "fence-recovery") {
            return Err(FENCE_USAGE.into());
        }
        if let [_, action, flag, file] = args
            && action == "initialize"
            && flag == "--config"
        {
            logkeeper::stream::consensus::Config::read(std::path::Path::new(file))?.initialize()?;
            return Ok(());
        }
        if let [
            _,
            action,
            flag,
            file,
            stream_flag,
            stream,
            snapshot_flag,
            backup,
        ] = args
            && action == "repair-snapshot"
            && flag == "--config"
            && stream_flag == "--stream"
            && snapshot_flag == "--snapshot"
        {
            let stream = journal_contract::StreamId(uuid::Uuid::parse_str(stream)?.as_u128());
            logkeeper::stream::consensus::Config::read(std::path::Path::new(file))?
                .repair_snapshot(stream, std::path::Path::new(backup))
                .await?;
            return Ok(());
        }
        if args.get(1).is_some_and(|action| action == "recover-stream") {
            return recover_stream(&args[2..]).await;
        }
        if let [_, action, flag, file, stream_flag, stream] = args
            && action == "clear-quarantine"
            && flag == "--config"
            && stream_flag == "--stream"
        {
            let stream = journal_contract::StreamId(uuid::Uuid::parse_str(stream)?.as_u128());
            let cleared = logkeeper::stream::consensus::Config::read(std::path::Path::new(file))?
                .clear_quarantine(stream)?;
            if cleared {
                println!("cleared quarantine marker for stream {:032x}", stream.0);
            } else {
                println!("stream {:032x} was not quarantined", stream.0);
            }
            return Ok(());
        }
        if let [_, action, flag, file] = args
            && action == "salvage"
            && flag == "--config"
        {
            let report = logkeeper::stream::consensus::Config::read(std::path::Path::new(file))?
                .salvage()?;
            println!(
                "salvaged={} damaged_segments={} quarantined={} preserved={}",
                report.salvaged,
                report.damaged_segments.len(),
                report.quarantined.len(),
                report.preserved.len()
            );
            return Ok(());
        }
        if args.get(1).is_some_and(|action| action == "inspect") {
            return inspect_keeper(&args[2..]);
        }
        if args.get(1).is_some_and(|action| action == "verify") {
            return verify_keeper(&args[2..]);
        }
        if args.get(1).is_some_and(|action| action == "forget") {
            return forget_keeper(&args[2..]);
        }
        if args.get(1).is_some_and(|action| action == "dump-segment") {
            return dump_segment(&args[2..]);
        }
        if args.get(1).is_some_and(|action| action == "debug-bundle") {
            return debug_bundle(&args[2..]).await;
        }
        let mut config_file = None;
        let mut log_format = None;
        let mut iter = args[1..].iter();
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--config" => config_file = iter.next(),
                "--log-format" => {
                    let value = iter
                        .next()
                        .ok_or("Usage: logkeeper keeper --config FILE [--log-format human|json]")?;
                    log_format = Some(
                        logkeeper::stream::consensus::LogFormat::parse(value)
                            .ok_or("invalid --log-format: expected human or json")?,
                    );
                }
                _ => {
                    return Err(
                        "Usage: logkeeper keeper --config FILE [--log-format human|json]".into(),
                    );
                }
            }
        }
        let Some(file) = config_file else {
            return Err("Usage: logkeeper keeper --config FILE [--log-format human|json]".into());
        };
        let bytes = std::fs::read(file)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let is_consensus = value.as_object().is_some_and(|object| {
            object.contains_key("enrollment") || object.contains_key("peers")
        });
        enum KeeperConfig {
            Consensus(logkeeper::stream::consensus::Config),
            Stream(logkeeper::stream::transport::Config),
        }
        let config = if is_consensus {
            KeeperConfig::Consensus(logkeeper::stream::consensus::Config::from_json_slice(
                &bytes,
            )?)
        } else {
            KeeperConfig::Stream(serde_json::from_slice(&bytes)?)
        };
        let listen = match &config {
            KeeperConfig::Consensus(config) => {
                logkeeper::stream::consensus::logging::init(
                    log_format.unwrap_or(config.log_format),
                );
                config.listen
            }
            KeeperConfig::Stream(config) => config.listen,
        };
        let listener = TcpListener::bind(listen).await?;
        let cancellation = CancellationToken::new();
        let serving = async {
            match config {
                KeeperConfig::Consensus(config) => {
                    config.serve(listener, cancellation.clone()).await
                }
                KeeperConfig::Stream(config) => config.serve(listener, cancellation.clone()).await,
            }
        };
        tokio::pin!(serving);
        tokio::select! {
            result = &mut serving => result?,
            signal = shutdown_signal() => {
                cancellation.cancel();
                serving.await?;
                signal?;
            }
        }
        return Ok(());
    }
    #[cfg(feature = "ordered-daemon")]
    if args.first().is_some_and(|argument| argument == "ordered") {
        return run_ordered(args).await;
    }
    let [listen, data_dir, id] = args else {
        return Err(USAGE.into());
    };
    if !logkeeper::valid_journal_identity(id) {
        return Err("The journal ID must be a nonzero canonical UUID".into());
    }
    let address: SocketAddr = listen.parse()?;
    let listener = TcpListener::bind(address).await?;
    let (journal, installed) = PreparedJournal::open_for_member(
        ServerOptions {
            data_dir: PathBuf::from(data_dir),
            fsync: true,
            cache_bytes: ServerOptions::DEFAULT_CACHE_BYTES,
        },
        id.clone(),
    )
    .await?;
    if installed != *id {
        return Err("The journal directory already belongs to a different identity".into());
    }
    let cancellation = CancellationToken::new();
    let serving = journal.serve(listener, cancellation.clone());
    tokio::pin!(serving);
    tokio::select! {
        result = &mut serving => result?,
        signal = shutdown_signal() => {
            cancellation.cancel();
            serving.await?;
            signal?;
        }
    }
    Ok(())
}

#[cfg(feature = "stream")]
const FENCE_USAGE: &str =
    "Usage: logkeeper keeper fence-recovery --config FILE --acknowledge-keeper-retirement KEEPER";

#[cfg(feature = "stream")]
const RECOVER_USAGE: &str = "Usage: logkeeper keeper recover-stream --config FILE --stream UUID \
     [--acknowledge-data-loss [--lost KEEPER[,...]] [--fence-proof FILE ...]] \
     [--with KEEPER[,...]]";

/// Recovers a stream that lost a quorum of its voters (two of three, three
/// or four of five) from this stopped keeper's replica. Without `--acknowledge-data-loss` it prints what it
/// would do and refuses. Once liveness leases are finalized, `--lost`
/// declares lost voters dead, which bumps their epochs, and is needed only
/// for a lost voter that never held a lease; retirement proofs are optional.
/// Before that, an acknowledged run names every lost voter with `--lost`
/// and gives signed retirement evidence for each.
#[cfg(feature = "stream")]
async fn recover_stream(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = None;
    let mut stream = None;
    let mut recovery = logkeeper::stream::consensus::Recovery::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--config" => config = args.next(),
            "--stream" => stream = args.next(),
            "--acknowledge-data-loss" => recovery.acknowledge_data_loss = true,
            "--fence-proof" if recovery.fence_proofs.len() < 2 => {
                let path = std::path::Path::new(args.next().ok_or(RECOVER_USAGE)?);
                recovery
                    .fence_proofs
                    .push(logkeeper::stream::consensus::FenceProof::read(path)?);
            }
            "--with" | "--lost" => {
                let keepers = args
                    .next()
                    .ok_or(RECOVER_USAGE)?
                    .split(',')
                    .map(uuid::Uuid::parse_str)
                    .collect::<Result<Vec<_>, _>>()?;
                if flag == "--with" {
                    if keepers.is_empty() || keepers.len() > 4 {
                        return Err(RECOVER_USAGE.into());
                    }
                    recovery.with = Some(keepers);
                } else {
                    recovery.lost = Some(keepers);
                }
            }
            _ => return Err(RECOVER_USAGE.into()),
        }
    }
    let (Some(config), Some(stream)) = (config, stream) else {
        return Err(RECOVER_USAGE.into());
    };
    let stream = journal_contract::StreamId(uuid::Uuid::parse_str(stream)?.as_u128());
    let config = logkeeper::stream::consensus::Config::read(std::path::Path::new(config))?;
    logkeeper::stream::consensus::logging::init(config.log_format);
    let recovered = config.recover_stream(stream, recovery).await?;
    println!("{recovered}");
    Ok(())
}

#[cfg(feature = "stream")]
const INSPECT_USAGE: &str =
    "Usage: logkeeper keeper inspect --config FILE [--stream UUID] [--json]";
#[cfg(feature = "stream")]
const VERIFY_USAGE: &str = "Usage: logkeeper keeper verify --config FILE [--json]";
#[cfg(feature = "stream")]
const DUMP_SEGMENT_USAGE: &str = "Usage: logkeeper keeper dump-segment (--config FILE --segment ID | --file PATH) [--limit N] [--json]";

#[cfg(feature = "stream")]
const DEBUG_BUNDLE_USAGE: &str = "Usage: logkeeper keeper debug-bundle --config FILE [--admin ADDR]... [--data DIR] [--out FILE]";

#[cfg(feature = "stream")]
async fn debug_bundle(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = None;
    let mut admin = Vec::new();
    let mut data = None;
    let mut out = None;
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--config" => config = iter.next(),
            "--admin" => admin.push(
                iter.next()
                    .ok_or(DEBUG_BUNDLE_USAGE)?
                    .parse::<logkeeper::stream::consensus::Address>()?,
            ),
            "--data" => data = iter.next().map(std::path::PathBuf::from),
            "--out" => out = iter.next().map(std::path::PathBuf::from),
            _ => return Err(DEBUG_BUNDLE_USAGE.into()),
        }
    }
    let Some(config) = config else {
        return Err(DEBUG_BUNDLE_USAGE.into());
    };
    let raw = std::fs::read(config)?;
    let parsed = serde_json::from_slice::<logkeeper::stream::consensus::Config>(&raw)?;
    let raw = serde_json::from_slice::<serde_json::Value>(&raw)?;
    let bundle = parsed.debug_bundle(&raw, &admin, data).await?;
    let out = out.unwrap_or_else(|| {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        std::path::PathBuf::from(format!("logkeeper-debug-{}-{secs}.tar", parsed.keeper))
    });
    std::fs::write(&out, bundle)?;
    println!("{}", out.display());
    Ok(())
}

#[cfg(feature = "stream")]
fn inspect_keeper(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = None;
    let mut stream = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--config" => config = iter.next(),
            "--stream" => stream = iter.next(),
            "--json" => json = true,
            _ => return Err(INSPECT_USAGE.into()),
        }
    }
    let Some(config) = config else {
        return Err(INSPECT_USAGE.into());
    };
    if let Some(keeper) = stream_keeper(config)? {
        let filter = stream
            .map(|raw| logkeeper::stream::keeper::offline::parse_stream(raw))
            .transpose()?;
        let report =
            logkeeper::stream::keeper::offline::inspect(&keeper.data, keeper_id(&keeper), filter)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{report}");
        }
        return Ok(());
    }
    let filter = match stream {
        Some(raw) => Some(journal_contract::StreamId(
            uuid::Uuid::parse_str(raw)?.as_u128(),
        )),
        None => None,
    };
    let report = logkeeper::stream::consensus::Config::read(std::path::Path::new(config))?
        .inspect(filter)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{report}");
    }
    Ok(())
}

#[cfg(feature = "stream")]
fn verify_keeper(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--config" => config = iter.next(),
            "--json" => json = true,
            _ => return Err(VERIFY_USAGE.into()),
        }
    }
    let Some(config) = config else {
        return Err(VERIFY_USAGE.into());
    };
    if let Some(keeper) = stream_keeper(config)? {
        let report = logkeeper::stream::keeper::offline::verify(&keeper.data, keeper_id(&keeper))?;
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{report}");
        }
        if !report.ok {
            return Err("keeper media verification failed".into());
        }
        return Ok(());
    }
    let report =
        logkeeper::stream::consensus::Config::read(std::path::Path::new(config))?.verify()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{report}");
    }
    if !report.ok {
        return Err("keeper media verification failed".into());
    }
    Ok(())
}

/// The writer-driven keeper configuration in `file`, or `None` for a
/// consensus keeper's (deleted with the consensus keeper).
#[cfg(feature = "stream")]
fn stream_keeper(
    file: &str,
) -> Result<Option<logkeeper::stream::transport::Config>, Box<dyn std::error::Error + Send + Sync>>
{
    let bytes = std::fs::read(file)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if value
        .as_object()
        .is_some_and(|object| object.contains_key("enrollment") || object.contains_key("peers"))
    {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(feature = "stream")]
fn keeper_id(config: &logkeeper::stream::transport::Config) -> logkeeper::stream::wire::KeeperId {
    logkeeper::stream::wire::KeeperId(config.keeper.as_u128())
}

#[cfg(feature = "stream")]
const FORGET_USAGE: &str = "Usage: logkeeper keeper forget --config FILE --stream ID";

/// Drops a lost stream's records and leaves on this stopped survivor, after
/// the consumer salvaged it, and keeps the chain.
#[cfg(feature = "stream")]
fn forget_keeper(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let [flag, config, stream_flag, stream] = args else {
        return Err(FORGET_USAGE.into());
    };
    if flag != "--config" || stream_flag != "--stream" {
        return Err(FORGET_USAGE.into());
    }
    let stream = logkeeper::stream::keeper::offline::parse_stream(stream)?;
    let Some(keeper) = stream_keeper(config)? else {
        return Err("forget applies to a writer-driven keeper".into());
    };
    let dropped =
        logkeeper::stream::keeper::offline::forget(&keeper.data, keeper_id(&keeper), stream)?;
    println!(
        "forgot stream {:032x}: dropped {dropped} records; its chain remains",
        stream.0
    );
    Ok(())
}

#[cfg(feature = "stream")]
const JOURNAL_INIT_USAGE: &str = "Usage: logkeeper journal init --url URL --tls DIR --out ANCHOR";
#[cfg(feature = "stream")]
const JOURNAL_ROSTER_USAGE: &str =
    "Usage: logkeeper journal enroll|retire --config FILE --keeper UUID";

/// `logkeeper journal init`: builds the journal genesis from the first three
/// keepers of `URL`, whose entries may omit the keeper UUIDs, writes the
/// anchor to `ANCHOR` and prints the named journal URL. `DIR` holds a
/// writer's `certificate.pem`, `private-key.pem` and `ca.pem`.
#[cfg(feature = "stream")]
async fn journal_command(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use logkeeper::stream::{journal, transport};
    use std::time::Duration;

    match args.first().map(String::as_str) {
        Some("init") => {
            let (mut url, mut tls, mut out) = (None, None, None);
            let mut iter = args[1..].iter();
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--url" => url = iter.next(),
                    "--tls" => tls = iter.next(),
                    "--out" => out = iter.next(),
                    _ => return Err(JOURNAL_INIT_USAGE.into()),
                }
            }
            let (Some(url), Some(tls), Some(out)) = (url, tls, out) else {
                return Err(JOURNAL_INIT_USAGE.into());
            };
            let credentials = transport::Credentials::from_directory(std::path::Path::new(tls));
            let deadline = Duration::from_secs(10);
            let entries = transport::discover(url, &credentials, deadline).await?;
            let keepers: Vec<_> = entries.iter().map(|(id, _)| *id).collect();
            let routes = transport::TcpTransport::new(&credentials, entries.clone(), deadline)?;
            // Refuse to replace an existing anchor before creating anything.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(out)?;
            let anchor = match journal::init(
                &routes,
                &keepers,
                journal::new_journal_id(),
                Duration::from_secs(60),
            )
            .await
            {
                Ok(anchor) => anchor,
                Err(error) => {
                    drop(file);
                    let _ = std::fs::remove_file(out);
                    return Err(error.into());
                }
            };
            anchor.write_to(&mut file)?;
            file.sync_all()?;
            if keepers.len() > 3 {
                // The first three form the anchor; the others join the roster.
                let writer = logkeeper::stream::writer::Writer::new(
                    std::sync::Arc::new(transport::TcpTransport::new(
                        &credentials,
                        entries.clone(),
                        deadline,
                    )?),
                    keepers.clone(),
                    anchor.clone(),
                )
                .map_err(|error| format!("{error}"))?;
                for &keeper in &keepers[3..] {
                    let enrolled = journal::enrolled(&routes, keeper).await?;
                    writer
                        .enroll(enrolled.member, enrolled.zone)
                        .await
                        .map_err(|error| format!("enroll: {error}"))?;
                }
            }
            println!("{}", transport::named_url(&entries));
            Ok(())
        }
        Some(verb @ ("enroll" | "retire")) => {
            let (mut config, mut keeper) = (None, None);
            let mut iter = args[1..].iter();
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--config" => config = iter.next(),
                    "--keeper" => keeper = iter.next(),
                    _ => return Err(JOURNAL_ROSTER_USAGE.into()),
                }
            }
            let (Some(config), Some(keeper)) = (config, keeper) else {
                return Err(JOURNAL_ROSTER_USAGE.into());
            };
            let keeper = logkeeper::stream::wire::KeeperId(
                uuid::Uuid::parse_str(keeper)
                    .map_err(|_| JOURNAL_ROSTER_USAGE)?
                    .as_u128(),
            );
            // The repairer's configuration names the keepers, the TLS
            // identity and the anchor.
            let config = logkeeper::stream::repair::Config::read(std::path::Path::new(config))?;
            let transport = std::sync::Arc::new(config.transport()?);
            let writer = config.writer(transport.clone())?;
            if verb == "enroll" {
                // The keeper names its newest key and zone, and proves it holds the key.
                let enrolled = journal::enrolled(&*transport, keeper).await?;
                writer
                    .enroll(enrolled.member, enrolled.zone)
                    .await
                    .map_err(|error| format!("enroll: {error}"))?;
            } else {
                writer
                    .retire(keeper)
                    .await
                    .map_err(|error| format!("retire: {error}"))?;
            }
            Ok(())
        }
        _ => Err(format!("{JOURNAL_INIT_USAGE}\n{JOURNAL_ROSTER_USAGE}").into()),
    }
}

#[cfg(feature = "stream")]
const DEV_USAGE: &str =
    "Usage: logkeeper dev [--keepers N] --dir DIR [--principal urn:logkeeper:client:NAME]...";

/// `logkeeper dev`: loopback keepers for local development (H7). Writes
/// `url`, `anchor` and each principal's credentials under `DIR/clients/`,
/// and reuses them on the next run.
#[cfg(feature = "stream")]
async fn dev(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(not(feature = "testing"))]
    {
        let _ = args;
        Err("logkeeper dev needs a build with the `testing` feature".into())
    }
    #[cfg(feature = "testing")]
    {
        use logkeeper::stream::testing::{Cluster, Options};

        let mut keepers = 3;
        let mut dir = None;
        let mut principals = Vec::new();
        let mut iter = args.iter();
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--keepers" => keepers = iter.next().ok_or(DEV_USAGE)?.parse()?,
                "--dir" => dir = iter.next(),
                "--principal" => principals.push(iter.next().ok_or(DEV_USAGE)?.clone()),
                _ => return Err(DEV_USAGE.into()),
            }
        }
        let Some(dir) = dir else {
            return Err(DEV_USAGE.into());
        };
        if principals.is_empty() {
            principals.push("urn:logkeeper:client:dev".to_owned());
        }
        let mut options = Options::new(principals.clone()).directory(dir);
        options.keepers = keepers;
        let mut cluster = Cluster::start(options).await?;
        for principal in &principals {
            let credentials = cluster.credentials(principal)?;
            eprintln!(
                "credentials for {principal}: {}",
                credentials
                    .certificate
                    .parent()
                    .unwrap_or(std::path::Path::new("."))
                    .display()
            );
        }
        eprintln!("anchor: {}", cluster.anchor_file().display());
        println!("{}", cluster.url());
        shutdown_signal().await?;
        cluster.shutdown().await?;
        Ok(())
    }
}

#[cfg(feature = "stream")]
fn dump_segment(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = None;
    let mut segment = None;
    let mut file = None;
    let mut limit = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--config" => config = iter.next(),
            "--segment" => segment = Some(iter.next().ok_or(DUMP_SEGMENT_USAGE)?.parse::<u64>()?),
            "--file" => file = iter.next(),
            "--limit" => limit = Some(iter.next().ok_or(DUMP_SEGMENT_USAGE)?.parse::<usize>()?),
            "--json" => json = true,
            _ => return Err(DUMP_SEGMENT_USAGE.into()),
        }
    }
    let dump = match (config, segment, file) {
        (Some(config), Some(segment), None) => {
            logkeeper::stream::consensus::Config::read(std::path::Path::new(config))?
                .dump_segment(segment, limit)?
        }
        (None, None, Some(path)) => {
            logkeeper::stream::consensus::dump_segment_file(std::path::Path::new(path), limit)?
        }
        _ => return Err(DUMP_SEGMENT_USAGE.into()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&dump)?);
    } else {
        print!("{dump}");
    }
    Ok(())
}

#[cfg(feature = "ordered-daemon")]
async fn run_ordered(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use logkeeper::ordered::{
        Command, Enrollment, Outcome,
        daemon::{ControlManifest, Manifest},
    };
    use std::path::Path;

    let [_, mode, path, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let path = Path::new(path);
    let command = match (mode.as_str(), rest) {
        ("enroll", [worker]) => Some(Command::Enroll {
            worker: worker.parse()?,
            expected: None,
        }),
        ("enroll", [worker, serial]) => {
            let worker = worker.parse()?;
            Some(Command::Enroll {
                worker,
                expected: Some(Enrollment {
                    worker,
                    serial: serial.parse()?,
                }),
            })
        }
        ("withdraw", [worker, serial]) => Some(Command::Withdraw {
            enrollment: Enrollment {
                worker: worker.parse()?,
                serial: serial.parse()?,
            },
        }),
        ("dispose-worker", [worker, serial, disposition]) => Some(Command::DisposeWorker {
            enrollment: Enrollment {
                worker: worker.parse()?,
                serial: serial.parse()?,
            },
            disposition: decode_digest(disposition)?,
        }),
        _ => None,
    };
    if let Some(command) = command {
        match ControlManifest::execute(path, command).await? {
            Outcome::Enrolled(enrollment) | Outcome::WorkerDisposed(enrollment) => {
                println!("{}", serde_json::to_string(&enrollment)?);
            }
            Outcome::Withdrawn => println!("withdrawn"),
            _ => return Err("The journal returned a different administrative outcome".into()),
        }
        return Ok(());
    }
    let manifest = Manifest::read(path)?;
    match (mode.as_str(), rest) {
        ("initialize", []) => manifest.initialize()?,
        ("route", [deployment]) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&manifest.application_route(deployment.parse()?)?)?
            );
        }
        ("reserve-repair", [deployment, output]) => {
            manifest.reserve_repair(deployment.parse()?, Path::new(output))?;
        }
        ("seal-repair", [destination, output, tickets @ ..]) => {
            let tickets = tickets.iter().map(Path::new).collect::<Vec<_>>();
            manifest
                .seal_repair(Path::new(destination), &tickets, Path::new(output))
                .await?;
        }
        ("install-repair", [deployment, package]) => {
            manifest.install_repair(deployment.parse()?, Path::new(package))?;
        }
        ("serve", []) => {
            let cancellation = CancellationToken::new();
            let serving = manifest.run(cancellation.clone());
            tokio::pin!(serving);
            tokio::select! {
                result = &mut serving => result?,
                signal = shutdown_signal() => {
                    cancellation.cancel();
                    serving.await?;
                    signal?;
                }
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

#[cfg(feature = "ordered-daemon")]
fn decode_digest(value: &str) -> Result<[u8; 32], &'static str> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("The disposition must be a SHA-256 hex digest");
    }
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16)
            .map_err(|_| "Invalid disposition digest")?;
    }
    Ok(digest)
}

#[cfg(unix)]
async fn shutdown_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut termination = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = termination.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}
