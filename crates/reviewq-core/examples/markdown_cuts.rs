//! Cuts each text of the case file `make markdown-cuts` writes with the service's cutter, at the
//! real window size, and writes the windows: one JSON object per line, `{"name", "windows",
//! "definitions", "shown"}`. `shown` holds, for each window, the text it shows by the scan's
//! projection on the parser's events and by markdown-rs (`null` where it refuses), which the
//! browser's check compares with the text the page draws.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::ops::Range;

use reviewq_core::markdown::{Scan, displayed_markdown};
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
        let shown = shown(text, &cuts["windows"])?;
        writeln!(
            written,
            "{}",
            json!({ "name": case["name"], "windows": cuts["windows"], "definitions": cuts["definitions"], "shown": shown })
        )?;
    }
    written.flush()?;
    Ok(())
}

/// Each window's displayed text by the scan's projection and by markdown-rs.
fn shown(text: &str, windows: &Value) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let length = text.len() as u64;
    let mut read =
        |range: Range<u64>| Ok(text.as_bytes()[range.start as usize..range.end as usize].to_vec());
    let mut scan = Scan::new(length);
    scan.advance(length, u64::MAX, &mut read)?;
    let mut projected = Vec::new();
    scan.shown(0..length, &mut read, &mut |window| {
        projected.push((window.start, window.displayed));
        true
    })?;
    let mut shown = Vec::new();
    for window in windows.as_array().ok_or("The cuts hold no windows.")? {
        let start = window["byteStart"]
            .as_u64()
            .ok_or("A window has no start.")?;
        let end = window["byteEnd"].as_u64().ok_or("A window has no end.")?;
        let context = window["context"].as_str().unwrap_or_default();
        let events = projected
            .iter()
            .find(|(at, _)| *at == start)
            .map(|(_, displayed)| json!({ "text": displayed.text, "reading": format!("{:?}", displayed.reading) }));
        let whole =
            displayed_markdown(&format!("{context}{}", &text[start as usize..end as usize]));
        let ahead = if context.is_empty() {
            Some(String::new())
        } else {
            displayed_markdown(context)
        };
        let markdown_rs = whole.zip(ahead).and_then(|(whole, ahead)| {
            whole
                .strip_prefix(&ahead)
                .map(|rest| rest.trim_start_matches('\n').to_owned())
        });
        shown.push(json!({ "events": events, "markdownRs": markdown_rs }));
    }
    Ok(shown)
}
