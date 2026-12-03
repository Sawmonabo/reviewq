//! Find the unique exact passage in a published report.

use reviewq_protocol::api::reports::{OffsetUnit, QuoteResolution};
use rusqlite::Connection;

use super::artifacts::raw;
use super::versions::{Version, count, read_count};
use crate::Error;
use crate::markdown::require_markdown_budget;

pub(super) fn resolve(
    connection: &Connection,
    version: &Version,
    text: &str,
) -> Result<QuoteResolution, Error> {
    let stats = &version.summary.stats;
    require_markdown_budget(stats)?;
    if text.trim().is_empty() {
        return Err(Error::InvalidRequest);
    }

    let mut first = None;
    let mut bytes = 0;
    let mut scalars = 0;
    let mut carry = String::new();
    let mut carried_scalars = 0;
    let mut combined = String::new();
    let mut statement = connection.prepare_cached(
        "SELECT byte_start, scalar_start, raw
         FROM artifact_chunks WHERE artifact_id=?1 ORDER BY ordinal",
    )?;
    let mut rows = statement.query([&version.artifact_id])?;
    while let Some(row) = rows.next()? {
        if read_count(row, 0)? != bytes || read_count(row, 1)? != scalars {
            return Err(Error::Internal);
        }
        let chunk = raw(row, 2)?;
        bytes += chunk.len() as u64;
        if bytes > stats.byte_length.get() {
            return Err(Error::Internal);
        }
        let chunk = str::from_utf8(chunk).map_err(|_| Error::Internal)?;
        let window = if carry.is_empty() {
            chunk
        } else {
            combined.clear();
            combined.push_str(&carry);
            combined.push_str(chunk);
            combined.as_str()
        };
        if let Some(index) = window.find(text) {
            let next_scalar = index + window[index..].ceil_char_boundary(1);
            if first.is_some() || window[next_scalar..].contains(text) {
                return Ok(QuoteResolution::Ambiguous);
            }
            first = Some(scalars - carried_scalars + window[..index].chars().count() as u64);
        }
        scalars += chunk.chars().count() as u64;
        if bytes < stats.byte_length.get() {
            // Keep only enough complete UTF-8 scalars for a later match that
            // crosses this chunk boundary. It cannot duplicate an earlier hit.
            let keep_from = window.ceil_char_boundary(window.len().saturating_sub(text.len() - 1));
            carry.clear();
            carry.push_str(&window[keep_from..]);
            carried_scalars = carry.chars().count() as u64;
        }
    }
    if bytes != stats.byte_length.get() || scalars != stats.total_code_points.get() {
        return Err(Error::Internal);
    }
    Ok(match first {
        Some(offset) => QuoteResolution::Unique {
            offset: count(offset)?,
            length: count(text.chars().count() as u64)?,
            unit: OffsetUnit::UnicodeCodepoints,
        },
        None => QuoteResolution::Missing,
    })
}
