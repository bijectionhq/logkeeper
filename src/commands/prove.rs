//! Read a signed entry from a live development journal with separate TLS credentials.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write as _},
    num::NonZeroU64,
    path::Path,
    sync::Arc,
    time::Duration,
};

use journal_history::{Anchor, History};
use logkeeper::stream::{
    keeper::offline::parse_stream,
    transport::{Credentials, TcpTransport},
    wire::Lsn,
    writer::Writer,
};
use sha2::{Digest, Sha256};

pub(super) const USAGE: &str = "Usage: logkeeper journal prove --url URL --tls DIR --anchor FILE --stream HEX --position N [--proof-out FILE]";

pub(super) async fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut values = BTreeMap::new();
    let mut pairs = args.chunks_exact(2);
    for args in &mut pairs {
        let flag = args[0].as_str();
        if !matches!(
            flag,
            "--url" | "--tls" | "--anchor" | "--stream" | "--position" | "--proof-out"
        ) || values.insert(flag, args[1].as_str()).is_some()
        {
            return Err(USAGE.into());
        }
    }
    if !pairs.remainder().is_empty()
        || ["--url", "--tls", "--anchor", "--stream", "--position"]
            .iter()
            .any(|flag| !values.contains_key(flag))
    {
        return Err(USAGE.into());
    }
    let anchor = Anchor::read(&mut File::open(values["--anchor"])?)?;
    let credentials = Credentials::from_directory(Path::new(values["--tls"]));
    let stream = parse_stream(values["--stream"])?;
    let at = Lsn(values["--position"].parse::<NonZeroU64>()?.get());
    let (transport, keepers) =
        TcpTransport::open(values["--url"], &credentials, Duration::from_secs(5))?;
    let observer = Writer::new(Arc::new(transport), keepers, anchor.clone())?;
    let proof =
        tokio::time::timeout(Duration::from_secs(15), observer.inclusion(stream, at, at)).await??;
    let leaf = proof.verify(&anchor)?;
    if leaf.stream != stream || leaf.at != at || proof.cut.end() != at {
        return Err(io::Error::other("the journal proof names another entry or cut").into());
    }
    if let Some(output) = values.get("--proof-out") {
        let mut file = File::options().create_new(true).write(true).open(output)?;
        file.write_all(&proof.bytes())?;
        file.sync_all()?;
    }
    let certificate = Sha256::digest(proof.cut.head.bytes());
    println!(
        "{}",
        serde_json::json!({
            "stream_id": format!("{:032x}", leaf.stream.0),
            "position": leaf.at.0,
            "epoch": leaf.writer_epoch.0,
            "payload_sha256": hex(&leaf.payload_sha256),
            "leaf_sha256": hex(&leaf.hash()),
            "certificate_sha256": format!("{certificate:x}"),
        })
    );
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
