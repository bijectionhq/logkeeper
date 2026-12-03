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
        for line in journal_kernel::USAGE["Usage: ".len()..].lines() {
            println!("       {}", line.trim_start());
        }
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
    if args.first().is_some_and(|arg| arg == "reconcile") {
        let stop = CancellationToken::new();
        let reconciling = logkeeper::stream::repair::command(&args[1..], stop.clone());
        tokio::pin!(reconciling);
        tokio::select! {
            result = &mut reconciling => result?,
            signal = shutdown_signal() => {
                stop.cancel();
                reconciling.await?;
                signal?;
            }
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
    Err(USAGE.into())
}

/// `logkeeper journal kernel ...`: journal bootstrap and roster records.
/// `logkeeper journal init` is `journal kernel init`.
#[cfg(feature = "stream")]
async fn journal_command(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match args.first().map(String::as_str) {
        Some("kernel") => journal_kernel::run(&args[1..]).await,
        Some("init") => journal_kernel::run(args).await,
        _ => Err(journal_kernel::USAGE.into()),
    }
}

#[cfg(feature = "stream")]
#[path = "commands/journal_kernel.rs"]
mod journal_kernel;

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
