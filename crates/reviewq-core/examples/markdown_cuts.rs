//! Cuts each text of the case file `make markdown-cuts` writes with the service's cutter, at the
//! real window size, and writes the windows: one JSON object per line, `{"name", "windows",
//! "definitions"}`.

use std::io::{BufRead, BufReader, BufWriter, Write};

use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let (Some(cases), Some(output)) = (arguments.next(), arguments.next()) else {
        return Err("Give the case file and the output file.".into());
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut written = BufWriter::new(std::fs::File::create(output)?);
    for line in BufReader::new(std::fs::File::open(cases)?).lines() {
        let case: Value = serde_json::from_str(&line?)?;
        let text = case["text"].as_str().ok_or("A case holds no text.")?;
        let cuts =
            runtime.block_on(reviewq_core::markdown::cut_posted(text.as_bytes().to_vec()))?;
        let cuts = serde_json::to_value(cuts)?;
        writeln!(
            written,
            "{}",
            json!({ "name": case["name"], "windows": cuts["windows"], "definitions": cuts["definitions"] })
        )?;
    }
    written.flush()?;
    Ok(())
}
