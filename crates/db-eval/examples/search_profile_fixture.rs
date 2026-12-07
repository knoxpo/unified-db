//! Emit the canonical synthetic corpus for the opt-in core phase profiler.
#[allow(dead_code)]
#[path = "../src/fixture.rs"]
mod fixture;
use std::io::Write;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("output path required")?;
    let mut file = std::io::BufWriter::new(std::fs::File::create_new(path)?);
    let queries: Vec<_> = (0..fixture::QUERY_COUNT)
        .map(|n| fixture::query("phrase", n, 100_000).text)
        .collect();
    writeln!(file, "{}", serde_json::json!({"queries":queries}))?;
    for id in 0..100_000 {
        writeln!(file, "{}", fixture::document(id))?;
    }
    file.flush()?;
    Ok(())
}
