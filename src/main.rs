use std::process::ExitCode;

#[cfg(feature = "stream")]
use tokio::net::TcpListener;
#[cfg(feature = "stream")]
use tokio_util::sync::CancellationToken;

const USAGE: &str = "Usage: logkeeper keeper --config FILE";
const BUILD_REVISION: Option<&str> = option_env!("LOGKEEPER_BUILD_REVISION");

fn build_revision() -> Result<&'static str, &'static str> {
    BUILD_REVISION
        .filter(|revision| {
            revision.len() == 40
                && revision
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                && revision.bytes().any(|byte| byte != b'0')
        })
        .ok_or("Logkeeper has no compiled release revision")
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--help"] {
        println!("{USAGE}");
        println!("       logkeeper --build-revision");
        #[cfg(feature = "stream")]
        println!(
            "       {}",
            &logkeeper::stream::repair::USAGE["Usage: ".len()..]
        );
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
        println!("       {}", &journal_kernel::USAGE["Usage: ".len()..]);
        #[cfg(feature = "testing")]
        println!("       {}", &prove::USAGE["Usage: ".len()..]);
        #[cfg(feature = "testing")]
        println!("       {}", &prove::VERIFY_USAGE["Usage: ".len()..]);
        #[cfg(feature = "testing")]
        println!(
            "       {}",
            &prove::VERIFY_CONSISTENCY_USAGE["Usage: ".len()..]
        );
        #[cfg(feature = "stream")]
        println!("       {}", &DEV_USAGE["Usage: ".len()..]);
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
    if args == ["--build-revision"] {
        println!("{}", build_revision()?);
        return Ok(());
    }
    if args == ["--verify-image-revision"] {
        let expected = std::env::var("LOGKEEPER_REVISION")?;
        if build_revision()? != expected {
            return Err("Logkeeper executable revision does not match the image revision".into());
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
        if args.get(1).is_some_and(|action| action == "inspect") {
            return inspect_keeper(&args[2..]);
        }
        if args.get(1).is_some_and(|action| action == "verify") {
            return verify_keeper(&args[2..]);
        }
        if args.get(1).is_some_and(|action| action == "forget") {
            return forget_keeper(&args[2..]);
        }
        let (Some(flag), Some(file), None) = (args.get(1), args.get(2), args.get(3)) else {
            return Err(USAGE.into());
        };
        if flag != "--config" {
            return Err(USAGE.into());
        }
        let config: logkeeper::stream::transport::Config =
            serde_json::from_slice(&std::fs::read(file)?)?;
        let listener = TcpListener::bind(config.listen).await?;
        let cancellation = CancellationToken::new();
        let serving = config.serve(listener, cancellation.clone());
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
    Err(USAGE.into())
}

#[cfg(feature = "stream")]
const INSPECT_USAGE: &str =
    "Usage: logkeeper keeper inspect --config FILE [--stream UUID] [--json]";
#[cfg(feature = "stream")]
const VERIFY_USAGE: &str = "Usage: logkeeper keeper verify --config FILE [--json]";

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
    let keeper = stream_keeper(config)?;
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
    let keeper = stream_keeper(config)?;
    let report = logkeeper::stream::keeper::offline::verify(&keeper.data, keeper_id(&keeper))?;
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

/// The writer-driven keeper configuration in `file`.
#[cfg(feature = "stream")]
fn stream_keeper(
    file: &str,
) -> Result<logkeeper::stream::transport::Config, Box<dyn std::error::Error + Send + Sync>> {
    Ok(serde_json::from_slice(&std::fs::read(file)?)?)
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
    let keeper = stream_keeper(config)?;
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
const JOURNAL_ROSTER_USAGE: &str = "Usage: logkeeper journal enroll --config FILE --keeper UUID [--zone EXPECTED_ZONE]\n       logkeeper journal retire --config FILE --keeper UUID";

/// `logkeeper journal init`: builds the journal genesis from three
/// keepers of `URL`, whose entries may omit the keeper UUIDs, writes the
/// anchor to `ANCHOR` and prints the named journal URL. `DIR` holds a
/// writer's `certificate.pem`, `private-key.pem` and `ca.pem`.
#[cfg(feature = "stream")]
async fn journal_command(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use logkeeper::stream::{journal, transport};
    use std::time::Duration;

    match args.first().map(String::as_str) {
        Some("kernel") => journal_kernel::run(&args[1..]).await,
        #[cfg(feature = "testing")]
        Some("prove") => prove::run(&args[1..]).await,
        #[cfg(feature = "testing")]
        Some("verify-proof") => prove::verify(&args[1..]),
        #[cfg(feature = "testing")]
        Some("verify-consistency") => prove::verify_consistency(&args[1..]),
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
            let endpoints = url
                .strip_prefix("logkeeper+tls://")
                .ok_or(JOURNAL_INIT_USAGE)?;
            if endpoints.split(',').count() == usize::from(journal_kernel::BOOTSTRAP_MEMBERS) {
                return journal_kernel::init(url, tls, out).await;
            }
            if endpoints.split(',').count() != 3 {
                return Err("journal init requires exactly three bootstrap endpoints".into());
            }
            let entries: [(logkeeper::stream::wire::KeeperId, String); 3] =
                transport::discover(url, &credentials, deadline)
                    .await?
                    .try_into()
                    .map_err(|_| JOURNAL_INIT_USAGE)?;
            let keepers = entries.each_ref().map(|(id, _)| *id);
            let routes = transport::TcpTransport::new(&credentials, entries.clone(), deadline)?;
            // Refuse to replace an existing anchor before creating anything.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(out)?;
            let anchor = match journal::init(
                &routes,
                keepers,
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
            println!("{}", transport::named_url(&entries));
            Ok(())
        }
        Some(verb @ ("enroll" | "retire")) => {
            let (mut config, mut keeper, mut zone) = (None, None, None);
            let mut iter = args[1..].iter();
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--config" => config = iter.next(),
                    "--keeper" => keeper = iter.next(),
                    "--zone" if verb == "enroll" => {
                        zone = Some(iter.next().ok_or(JOURNAL_ROSTER_USAGE)?);
                    }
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
            if let Some(zone) = zone {
                journal::enroll_capacity(&config, keeper, zone).await?;
                println!("{}", config.journal_url);
                return Ok(());
            }
            let (transport, writer, _) = config.open()?;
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
#[path = "commands/journal_kernel.rs"]
mod journal_kernel;

#[cfg(feature = "testing")]
#[path = "commands/prove.rs"]
mod prove;

#[cfg(feature = "stream")]
const DEV_USAGE: &str = "Usage: logkeeper dev [--keepers N] [--timed [--clock-offset-file PATH]] [--stop-keeper-file PATH] --dir DIR [--principal urn:logkeeper:client:NAME]...";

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
        use std::{
            fs::File,
            io::ErrorKind,
            path::{Path, PathBuf},
        };

        use journal_history::Anchor;
        use logkeeper::stream::testing::{Cluster, Options};

        let mut keepers = 3;
        let mut timed = false;
        let mut clock_offset_file = None;
        let mut stop_keeper_file = None;
        let mut dir = None;
        let mut principals = Vec::new();
        let mut iter = args.iter();
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--keepers" => keepers = iter.next().ok_or(DEV_USAGE)?.parse()?,
                "--timed" => timed = true,
                "--clock-offset-file" => {
                    clock_offset_file = Some(PathBuf::from(iter.next().ok_or(DEV_USAGE)?));
                }
                "--stop-keeper-file" => {
                    stop_keeper_file = Some(PathBuf::from(iter.next().ok_or(DEV_USAGE)?));
                }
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
        match File::open(Path::new(dir).join("anchor")) {
            Ok(mut file) => {
                // The anchor certifies the attestation keys at initialization.
                let anchor = Anchor::read(&mut file)?;
                let commissioned = anchor
                    .ensemble()
                    .iter()
                    .all(|member| member.attestation.is_some());
                if timed && !commissioned {
                    return Err("--timed needs a fresh or already timed dev directory".into());
                }
                timed = commissioned;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut options = Options::new(principals.clone()).directory(dir);
        if timed {
            options = options.timed();
        }
        options.keepers = keepers;
        let mut cluster = match clock_offset_file {
            Some(path) => Cluster::start_with_clock_offset_file(options, path).await?,
            None => Cluster::start(options).await?,
        };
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
        let shutdown = shutdown_signal();
        tokio::pin!(shutdown);
        if let Some(path) = stop_keeper_file {
            tokio::select! {
                result = &mut shutdown => result?,
                result = stop_dev_keeper(&mut cluster, &path) => {
                    result?;
                    shutdown.await?;
                }
            }
        } else {
            shutdown.await?;
        }
        cluster.shutdown().await?;
        Ok(())
    }
}

/// A one-shot local fixture control. The requested slot is zero-based in the
/// emitted URL. Stopping a keeper leaves its media in place.
#[cfg(feature = "testing")]
async fn stop_dev_keeper(
    cluster: &mut logkeeper::stream::testing::Cluster,
    path: &std::path::Path,
) -> std::io::Result<()> {
    use std::{
        fs,
        io::{self, Write as _},
        time::Duration,
    };

    let slot = loop {
        match fs::read_to_string(path) {
            Ok(text) => {
                break text.trim().parse::<usize>().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "expected a decimal keeper slot",
                    )
                })?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => return Err(error),
        }
    };
    let mut keepers = cluster.keepers();
    if slot >= keepers.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "keeper slot is outside the URL",
        ));
    }
    let keeper_slots = keepers
        .iter()
        .map(|keeper| format!("{:032x}", keeper.0))
        .collect::<Vec<_>>();
    let stopped = keepers.remove(slot);
    cluster.stop(stopped).await?;
    let mut stderr = io::stderr().lock();
    writeln!(
        stderr,
        "LOGKEEPER_DST_CORE {}",
        serde_json::json!({
            "schema_version": 1,
            "keeper_slots": keeper_slots,
            "stopped_keeper": format!("{:032x}", stopped.0),
            "eligible_keepers": keepers.iter().map(|keeper| format!("{:032x}", keeper.0)).collect::<Vec<_>>(),
        })
    )?;
    stderr.flush()
}

#[cfg(all(unix, feature = "stream"))]
async fn shutdown_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut termination = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = termination.recv() => Ok(()),
    }
}

#[cfg(all(not(unix), feature = "stream"))]
async fn shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}
