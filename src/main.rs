use std::process::ExitCode;

#[cfg(feature = "stream")]
use tokio::net::TcpListener;
#[cfg(feature = "stream")]
use tokio_util::sync::CancellationToken;

const USAGE: &str = "Usage: logkeeper keeper --config FILE [--parent-stdin]";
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
        let (file, parent_stdin) = match args {
            [_, flag, file] if flag == "--config" => (file, false),
            [_, flag, file, parent] if flag == "--config" && parent == "--parent-stdin" => (file, true),
            _ => return Err(USAGE.into()),
        };
        let config = logkeeper::stream::transport::Config::read(std::path::Path::new(file))?;
        let listener = TcpListener::bind(config.listen).await?;
        let cancellation = CancellationToken::new();
        if parent_stdin {
            let parent = cancellation.clone();
            std::thread::Builder::new().name("keeper-parent-stdin".into()).spawn(move || {
                let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
                parent.cancel();
            })?;
        }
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
