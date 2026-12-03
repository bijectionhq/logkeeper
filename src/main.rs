use std::process::ExitCode;

#[cfg(feature = "stream")]
use tokio::net::TcpListener;
#[cfg(feature = "stream")]
use tokio_util::sync::CancellationToken;

const USAGE: &str = "Usage: logkeeper keeper --config FILE
       logkeeper retire --bucket s3://BUCKET --cell CELL --keeper UUID --through DAY|all --evidence TEXT";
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
    if args.first().is_some_and(|arg| arg == "keeper") {
        let (Some(flag), Some(file), None) = (args.get(1), args.get(2), args.get(3)) else {
            return Err(USAGE.into());
        };
        if flag != "--config" {
            return Err(USAGE.into());
        }
        let config = logkeeper::stream::transport::Config::read(std::path::Path::new(file))?;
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
    #[cfg(feature = "stream")]
    if args.first().is_some_and(|arg| arg == "retire") {
        return retire(&args[1..]).await;
    }
    Err(USAGE.into())
}

/// The operator path for a keeper whose disk is gone (SPEC r4 §2.9):
/// publishes its retirement at `retire/<cell>/<keeper>` (operator role only), so its missing
/// day manifests through `--through` no longer block the cell's epoch
/// forget. `--through` is the day before it restarted empty, or `all` for
/// a keeper gone for good.
#[cfg(feature = "stream")]
async fn retire(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use logkeeper::stream::log::hints::{Retirement, S3Hints, retire};
    let mut flags = std::collections::HashMap::new();
    for pair in args.chunks(2) {
        let [flag, value] = pair else {
            return Err(USAGE.into());
        };
        if flags.insert(flag.as_str(), value.as_str()).is_some() {
            return Err(USAGE.into());
        }
    }
    let flag = |name: &str| flags.get(name).copied().ok_or(USAGE);
    if flags.len() != 5 {
        return Err(USAGE.into());
    }
    let bucket = flag("--bucket")?
        .strip_prefix("s3://")
        .filter(|b| !b.is_empty() && !b.contains('/'))
        .ok_or("--bucket must be s3://<bucket>")?;
    let keeper = uuid::Uuid::parse_str(flag("--keeper")?)?;
    let through = match flag("--through")? {
        "all" => u32::MAX,
        day => day.parse()?,
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as u64;
    let record = Retirement {
        keeper: journal_contract::next::log::KeeperId(keeper.as_u128()),
        through,
        at_ms: now_ms,
        evidence: flag("--evidence")?.to_owned(),
    };
    let store = S3Hints::from_env(bucket).await;
    retire(&store, flag("--cell")?, &record, now_ms).await?;
    println!("retired keeper {keeper} through {through}");
    Ok(())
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
