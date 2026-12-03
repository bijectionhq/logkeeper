//! Writes the harness's valid calls to `fuzz/corpus/segment_request`.
fn main() -> std::io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus/segment_request");
    std::fs::create_dir_all(&dir)?;
    for (i, seed) in logkeeper::stream::log::fuzzing::seeds().iter().enumerate() {
        std::fs::write(dir.join(format!("seed-{i:03}")), seed)?;
    }
    Ok(())
}
