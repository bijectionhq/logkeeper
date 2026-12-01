//! Read a signed entry from a live development journal with separate TLS credentials.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write as _},
    num::NonZeroU64,
    path::Path,
    sync::Arc,
    time::Duration,
};

use journal_history::{Anchor, Consistency, History, Inclusion, Leaf};
use logkeeper::stream::{
    keeper::offline::parse_stream,
    transport::{Credentials, TcpTransport},
    wire::Lsn,
    writer::Writer,
};
use sha2::{Digest, Sha256};

pub(super) const USAGE: &str = "Usage: logkeeper journal prove --url URL --tls DIR --anchor FILE --stream HEX --position N [--cut N] [--proof-out FILE]";
pub(super) const VERIFY_USAGE: &str =
    "Usage: logkeeper journal verify-proof --anchor FILE --proof FILE [--cut N]";
pub(super) const VERIFY_CONSISTENCY_USAGE: &str =
    "Usage: logkeeper journal verify-consistency --anchor FILE --proof FILE";

fn arguments<'a>(
    args: &'a [String],
    required: &[&str],
    optional: &[&str],
    usage: &'static str,
) -> io::Result<BTreeMap<&'a str, &'a str>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, usage);
    let mut values = BTreeMap::new();
    let mut pairs = args.chunks_exact(2);
    for args in &mut pairs {
        let flag = args[0].as_str();
        if (!required.contains(&flag) && !optional.contains(&flag))
            || values.insert(flag, args[1].as_str()).is_some()
        {
            return Err(invalid());
        }
    }
    if !pairs.remainder().is_empty() || required.iter().any(|flag| !values.contains_key(flag)) {
        return Err(invalid());
    }
    Ok(values)
}

pub(super) async fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let values = arguments(
        args,
        &["--url", "--tls", "--anchor", "--stream", "--position"],
        &["--proof-out", "--cut"],
        USAGE,
    )?;
    let anchor = Anchor::read(&mut File::open(values["--anchor"])?)?;
    let credentials = Credentials::from_directory(Path::new(values["--tls"]));
    let stream = parse_stream(values["--stream"])?;
    let at = Lsn(values["--position"].parse::<NonZeroU64>()?.get());
    let cut = values
        .get("--cut")
        .map(|cut| cut.parse::<NonZeroU64>())
        .transpose()?
        .map_or(at, |cut| Lsn(cut.get()));
    let (transport, keepers) =
        TcpTransport::open(values["--url"], &credentials, Duration::from_secs(5))?;
    let observer = Writer::new(Arc::new(transport), keepers, anchor.clone())?;
    let proof = tokio::time::timeout(Duration::from_secs(15), observer.inclusion(stream, at, cut))
        .await??;
    let leaf = proof.verify(&anchor)?;
    if leaf.stream != stream || leaf.at != at || proof.cut.end() != cut {
        return Err(io::Error::other("the journal proof names another entry or cut").into());
    }
    if let Some(output) = values.get("--proof-out") {
        let mut file = File::options().create_new(true).write(true).open(output)?;
        file.write_all(&proof.bytes())?;
        file.sync_all()?;
    }
    emit(&proof, leaf, &anchor, values.contains_key("--cut"))?;
    Ok(())
}

pub(super) fn verify(args: &[String]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let values = arguments(args, &["--anchor", "--proof"], &["--cut"], VERIFY_USAGE)?;
    let anchor = Anchor::read(&mut File::open(values["--anchor"])?)?;
    let proof = Inclusion::decode(&fs::read(values["--proof"])?)?;
    let leaf = proof.verify(&anchor)?;
    if let Some(cut) = values.get("--cut")
        && proof.cut.end() != Lsn(cut.parse::<NonZeroU64>()?.get())
    {
        return Err(io::Error::other("the journal proof names another cut").into());
    }
    emit(&proof, leaf, &anchor, values.contains_key("--cut"))?;
    Ok(())
}

pub(super) fn verify_consistency(
    args: &[String],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let values = arguments(
        args,
        &["--anchor", "--proof"],
        &[],
        VERIFY_CONSISTENCY_USAGE,
    )?;
    let anchor = Anchor::read(&mut File::open(values["--anchor"])?)?;
    let proof = Consistency::decode(&fs::read(values["--proof"])?)?;
    proof.verify(&anchor)?;
    println!(
        "{}",
        serde_json::json!({
            "stream_id": format!("{:032x}", proof.earlier.stream().0),
            "earlier_cut_position": proof.earlier.end().0,
            "earlier_cut_root_sha256": hex(&proof.earlier.root()),
            "later_cut_position": proof.later.end().0,
            "later_cut_root_sha256": hex(&proof.later.root()),
        })
    );
    Ok(())
}

fn emit(
    proof: &Inclusion,
    leaf: &Leaf,
    anchor: &Anchor,
    include_cut: bool,
) -> Result<(), journal_history::ProofError> {
    let certificate = Sha256::digest(proof.cut.head.bytes());
    let mut result = serde_json::json!({
            "stream_id": format!("{:032x}", leaf.stream.0),
            "position": leaf.at.0,
            "epoch": leaf.writer_epoch.0,
            "payload_sha256": hex(&leaf.payload_sha256),
            "leaf_sha256": hex(&leaf.hash()),
            "certificate_sha256": format!("{certificate:x}"),
    });
    if include_cut {
        let chain = proof.cut.verified(anchor)?;
        let head = proof
            .cut
            .head
            .statement
            .head()
            .ok_or(journal_history::ProofError::Head)?;
        let at_head = chain
            .at(head.link)
            .ok_or(journal_history::ProofError::Head)?;
        let mut keepers = at_head
            .ensemble
            .map(|member| format!("{:032x}", member.keeper.0));
        keepers.sort_unstable();
        result["cut_ensemble"] = serde_json::json!(keepers);
        result["cut_authority_link"] = serde_json::json!(head.link.0);
        result["cut_position"] = serde_json::json!(proof.cut.end().0);
        result["cut_root_sha256"] = serde_json::json!(hex(&proof.cut.root()));
    }
    println!("{result}");
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
