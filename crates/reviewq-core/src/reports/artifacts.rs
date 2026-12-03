//! The immutable text of a report version, written once with its hash and statistics and read
//! back whole, by byte range or by code point range.

use reviewq_protocol::api::reports::ArtifactStats;
use reviewq_protocol::ids::ReportHash;
use rusqlite::{Connection, Row, params};

use super::versions::read_count;
use crate::Error;
use crate::reports::CHUNK_BYTES;

/// A byte range of a version's text, with the code point it starts at, or `None` when it
/// starts inside an encoded character.
pub(crate) struct ArtifactBytes {
    pub(crate) bytes: Vec<u8>,
    pub(crate) first_scalar: Option<u64>,
}

/// Writes `text` as artifact `artifact`: one row with its hash and statistics, then its
/// chunks of at most `CHUNK_BYTES` in order, each ending on a character boundary and carrying
/// its byte and scalar starts. Call it inside the transaction that references the artifact.
pub(crate) fn write(
    db: &Connection,
    artifact: &str,
    text: &str,
    hash: &ReportHash,
    stats: &ArtifactStats,
) -> Result<(), Error> {
    db.prepare_cached(
        "INSERT INTO artifacts(artifact_id, sha256, byte_length, total_code_points, line_count,
           max_line_bytes) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        artifact,
        hash.as_str(),
        db_int(stats.byte_length.get())?,
        db_int(stats.total_code_points.get())?,
        db_int(stats.line_count.get())?,
        db_int(stats.max_line_bytes.get())?
    ])?;
    let mut insert = db.prepare_cached(
        "INSERT INTO artifact_chunks(artifact_id, ordinal, byte_start, scalar_start, raw)
         VALUES(?1, ?2, ?3, ?4, ?5)",
    )?;
    let (mut bytes, mut scalars) = (0_u64, 0_u64);
    for (ordinal, chunk) in chunks(text).enumerate() {
        insert.execute(params![
            artifact,
            db_int(ordinal as u64)?,
            db_int(bytes)?,
            db_int(scalars)?,
            chunk.as_bytes()
        ])?;
        bytes += chunk.len() as u64;
        scalars += chunk.chars().count() as u64;
    }
    Ok(())
}

/// The text in chunks of at most `CHUNK_BYTES`, each ending on a character boundary.
fn chunks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = rest.len().min(CHUNK_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, tail) = rest.split_at(end);
        rest = tail;
        Some(chunk)
    })
}

fn db_int(value: u64) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::Internal)
}

/// Copy only a byte range, using the leading chunk's indexed byte key for both coordinates.
pub(crate) fn read_artifact_bytes(
    connection: &Connection,
    artifact: &str,
    start: u64,
    end: u64,
) -> Result<ArtifactBytes, Error> {
    if start > end {
        return Err(Error::Internal);
    }
    let mut result = Vec::with_capacity((end - start) as usize);
    if start == end {
        return Ok(ArtifactBytes {
            bytes: result,
            first_scalar: None,
        });
    }
    let mut first_scalar = None;
    let mut statement = connection.prepare_cached(
        "SELECT byte_start, scalar_start, raw FROM artifact_chunks
         WHERE artifact_id=?1 AND byte_start >= (
             SELECT byte_start FROM artifact_chunks WHERE artifact_id=?1 AND byte_start<=?2
             ORDER BY byte_start DESC LIMIT 1
         ) AND byte_start<?3 ORDER BY byte_start",
    )?;
    let mut rows = statement.query(params![artifact, start as i64, end as i64])?;
    let mut next = start;
    while let Some(row) = rows.next()? {
        let offset = read_count(row, 0)?;
        let bytes = raw(row, 2)?;
        let skip = next.checked_sub(offset).ok_or(Error::Internal)?;
        // Only the first chunk may start before the next expected byte.
        if skip >= bytes.len() as u64 || (!result.is_empty() && skip != 0) {
            return Err(Error::Internal);
        }
        if result.is_empty() {
            let chunk_scalar = read_count(row, 1)?;
            // A byte address inside an encoded scalar is not a valid block start.
            first_scalar = str::from_utf8(&bytes[..skip as usize])
                .ok()
                .and_then(|prefix| chunk_scalar.checked_add(prefix.chars().count() as u64));
        }
        let take = (end - next).min(bytes.len() as u64 - skip);
        result.extend_from_slice(&bytes[skip as usize..(skip + take) as usize]);
        next += take;
    }
    if next != end {
        return Err(Error::Internal);
    }
    Ok(ArtifactBytes {
        bytes: result,
        first_scalar,
    })
}

pub(crate) fn section_text(
    connection: &Connection,
    artifact: &str,
    total: u64,
    offset: u64,
    characters: u32,
) -> Result<(String, u64), Error> {
    if offset > total {
        return Err(Error::RangeNotSatisfiable);
    }
    let end = (offset + u64::from(characters)).min(total);
    let mut text = String::new();
    if offset < end {
        let first = connection.query_row(
            "SELECT ordinal FROM artifact_chunks WHERE artifact_id=?1 AND scalar_start<=?2
             ORDER BY scalar_start DESC LIMIT 1",
            params![artifact, offset as i64],
            |row| row.get::<_, i64>(0),
        )?;
        let mut statement = connection.prepare_cached(
            "SELECT scalar_start, raw FROM artifact_chunks
             WHERE artifact_id=?1 AND ordinal>=?2 AND scalar_start<?3 ORDER BY ordinal",
        )?;
        let mut rows = statement.query(params![artifact, first, end as i64])?;
        let mut next = offset;
        while let Some(row) = rows.next()? {
            let start = read_count(row, 0)?;
            let chunk = std::str::from_utf8(raw(row, 1)?).map_err(|_| Error::Internal)?;
            let skip = next.checked_sub(start).ok_or(Error::Internal)? as usize;
            for scalar in chunk.chars().skip(skip).take((end - next) as usize) {
                text.push(scalar);
                next += 1;
            }
        }
        if next != end {
            return Err(Error::Internal);
        }
    }
    Ok((text, end))
}

pub(crate) fn raw<'row>(row: &'row Row<'_>, column: usize) -> Result<&'row [u8], Error> {
    row.get_ref(column)?.as_blob().map_err(|_| Error::Internal)
}
