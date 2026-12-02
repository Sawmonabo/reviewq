use std::io::Read;

use reviewq_core::Error;
use reviewq_core::changes::PatchMetrics;
use reviewq_protocol::api::changes::PatchAvailability;

use super::super::search::{FileSearch, SearchBatch, SearchPage};
use super::{BodyScan, ResponseReader, diffs, invalid, patch_file};

pub(in crate::gitlab::changes) fn find_matches(
    wire: ResponseReader,
    first: u32,
    limit: u16,
    search: SearchPage,
) -> Result<SearchBatch, Error> {
    let mut reader = diffs::reader(wire);
    let mut batch = SearchBatch::default();
    while batch.files < u32::from(limit) {
        let ordinal = first + batch.files;
        if !search.includes(ordinal) || batch.continuation.is_some() {
            if !reader.skip()? {
                break;
            }
            batch.files += 1;
            continue;
        }
        let mut hunt = search.rows(ordinal, batch.remaining());
        let mut scanned = None;
        let Some(facts) = reader.next_file(&mut |string| {
            scanned = Some(scan(string, &mut hunt)?);
            Ok(())
        })?
        else {
            break;
        };
        batch.files += 1;
        let (metrics, coverage) = scanned.ok_or(Error::Unavailable)?;
        batch.add(
            &search,
            FileSearch {
                file: patch_file(ordinal, facts, &metrics, coverage),
                metrics,
                ordinal,
                matches: hunt.finish(),
            },
        )?;
    }
    reader.finish()?;
    Ok(batch)
}

fn scan(
    mut string: impl Read,
    hunt: &mut super::super::search::Rows<'_>,
) -> Result<(PatchMetrics, PatchAvailability), Error> {
    let mut metrics = BodyScan::new();
    let mut bytes = [0; 64 * 1024];
    let mut prefix = [0; 16];
    loop {
        let read = string.read(&mut bytes).map_err(invalid)?;
        if read == 0 {
            break;
        }
        let chunk = &bytes[..read];
        if metrics.length < prefix.len() {
            let n = (prefix.len() - metrics.length).min(read);
            prefix[metrics.length..metrics.length + n].copy_from_slice(&chunk[..n]);
        }
        metrics.inspect(chunk);
        hunt.part(chunk);
    }
    let (metrics, _, coverage) = metrics.finish(&prefix);
    Ok((metrics, coverage))
}
