//! The stored positions' rows: the lookup, a build's pieces and joins, and the drop of a
//! file's rows in short steps.

use rusqlite::{Connection, OptionalExtension, params};

use super::Lookup;
use crate::Error;
use crate::transcripts::file::positions::{Covered, Mark, Targets};

/// The rows one lookup gives.
const LOOKUP_ROWS: usize = 8;
/// The rows one step of a drop deletes, so the writer is never held long.
const DROP_ROWS: i64 = 4096;

/// The rows with `mark` and `key` before `before` in the stored range that reaches it.
pub(super) fn lookup(
    db: &Connection,
    (session, generation): (&str, &str),
    (mark, key): (Mark, &str),
    before: u64,
) -> Result<Lookup, Error> {
    let Some(file) = file(db, session, generation)? else {
        return Ok(Lookup::NotKnown { from: before });
    };
    let Some(range) = reaching(db, file, before)? else {
        return Ok(Lookup::NotKnown { from: before });
    };
    let mut query = db.prepare_cached(
        "SELECT offset FROM transcript_positions
         WHERE file=?1 AND mark=?2 AND key=?3 AND offset>=?4 AND offset<?5
         ORDER BY offset DESC LIMIT ?6",
    )?;
    let offsets = query
        .query_map(
            params![
                file,
                mark as i64,
                key,
                sql(range.start)?,
                sql(before)?,
                LOOKUP_ROWS as i64
            ],
            |row| row.get::<_, i64>(0),
        )?
        .map(|offset| integer(offset?))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(match (offsets.is_empty(), range.start) {
        (false, _) => Lookup::Rows { range, offsets },
        (true, 0) => Lookup::None,
        (true, start) => Lookup::NotKnown { from: start },
    })
}

/// The row of the session's file of `generation`.
pub(super) fn file(db: &Connection, session: &str, generation: &str) -> Result<Option<i64>, Error> {
    Ok(db
        .query_row(
            "SELECT file FROM transcript_position_files WHERE session_key=?1 AND generation=?2",
            params![session, generation],
            |row| row.get(0),
        )
        .optional()?)
}

/// The row of the session's file of `generation`, made when missing.
pub(super) fn ensure_file(db: &Connection, session: &str, generation: &str) -> Result<i64, Error> {
    db.execute(
        "INSERT OR IGNORE INTO transcript_position_files(session_key,generation) VALUES(?1,?2)",
        params![session, generation],
    )?;
    file(db, session, generation)?.ok_or(Error::Internal)
}

/// A file row of the session other than `generation`'s, whose rows a build drops first.
pub(super) fn other_file(
    db: &Connection,
    session: &str,
    generation: &str,
) -> Result<Option<i64>, Error> {
    Ok(db
        .query_row(
            "SELECT file FROM transcript_position_files WHERE session_key=?1 AND generation<>?2
             LIMIT 1",
            params![session, generation],
            |row| row.get(0),
        )
        .optional()?)
}

/// One step of dropping a file's rows: at most 4,096 positions, or, once none is left, its
/// ranges and its file row. `true` when the file row is gone.
pub(super) fn drop_step(db: &Connection, file: i64) -> Result<bool, Error> {
    let deleted = db.execute(
        "DELETE FROM transcript_positions WHERE (file,mark,key,offset) IN (
             SELECT file,mark,key,offset FROM transcript_positions WHERE file=?1 LIMIT ?2)",
        params![file, DROP_ROWS],
    )?;
    if deleted > 0 {
        return Ok(false);
    }
    db.execute(
        "DELETE FROM transcript_position_files WHERE file=?1",
        [file],
    )?;
    Ok(true)
}

/// Every stored range of a file.
pub(super) fn ranges(db: &Connection, file: i64) -> Result<Vec<Covered>, Error> {
    let mut query = db.prepare_cached(
        "SELECT start_offset,end_offset,end_witness FROM transcript_position_ranges WHERE file=?1",
    )?;
    query
        .query_map([file], covered)?
        .map(|range| range?)
        .collect()
}

/// The range with `start <= at <= end`: the one a build that starts at `at` extends.
pub(super) fn holding(db: &Connection, file: i64, at: u64) -> Result<Option<Covered>, Error> {
    Ok(highest_below(db, file, at.saturating_add(1))?.filter(|range| range.end >= at))
}

/// The range a build reading down from `at` meets next: the highest that starts below `at`,
/// when it ends at or below it.
pub(super) fn below(db: &Connection, file: i64, at: u64) -> Result<Option<Covered>, Error> {
    Ok(highest_below(db, file, at)?.filter(|range| range.end <= at))
}

/// Drops the targets that have a row in `start..end`, which a build need not read back for.
pub(super) fn settle(
    db: &Connection,
    file: i64,
    (start, end): (u64, u64),
    targets: &mut Targets,
) -> Result<(), Error> {
    let mut held = db.prepare_cached(
        "SELECT 1 FROM transcript_positions
         WHERE file=?1 AND mark=?2 AND key=?3 AND offset>=?4 AND offset<?5 LIMIT 1",
    )?;
    let span = (sql(start)?, sql(end)?);
    let mut found = Vec::new();
    for key in &targets.parents {
        if held.exists(params![file, Mark::CallHolder as i64, key, span.0, span.1])? {
            found.push(key.clone());
        }
    }
    for key in found {
        targets.parents.remove(&key);
    }
    if targets.plan && held.exists(params![file, Mark::Plan as i64, "", span.0, span.1])? {
        targets.plan = false;
    }
    Ok(())
}

/// Stores one piece: its marks, and its range from `low` to the build's range end, made,
/// extended or joined with the range `floor` it reached. Returns the build's new low and
/// drops the targets the joined range already holds.
pub(super) fn piece(
    db: &Connection,
    file: i64,
    marks: &[(Mark, String, u64)],
    (stored, low, end): (Option<u64>, u64, &Covered),
    floor: Option<&Covered>,
    targets: &mut Targets,
) -> Result<u64, Error> {
    let mut insert = db.prepare_cached(
        "INSERT OR IGNORE INTO transcript_positions(file,mark,key,offset) VALUES(?1,?2,?3,?4)",
    )?;
    for (mark, key, offset) in marks {
        insert.execute(params![file, *mark as i64, key, sql(*offset)?])?;
    }
    let mut low = low;
    if let Some(floor) = floor.filter(|floor| floor.end == low) {
        db.execute(
            "DELETE FROM transcript_position_ranges WHERE file=?1 AND start_offset=?2",
            params![file, sql(floor.start)?],
        )?;
        settle(db, file, (floor.start, floor.end), targets)?;
        low = floor.start;
    }
    match stored {
        Some(start) => db.execute(
            "UPDATE transcript_position_ranges SET start_offset=?3 WHERE file=?1 AND start_offset=?2",
            params![file, sql(start)?, sql(low)?],
        )?,
        None => db.execute(
            "INSERT INTO transcript_position_ranges VALUES(?1,?2,?3,?4)",
            params![file, sql(low)?, sql(end.end)?, end.witness.as_slice()],
        )?,
    };
    Ok(low)
}

/// The range with `start < at <= end`: the one whose rows a lookup before `at` reads.
fn reaching(db: &Connection, file: i64, at: u64) -> Result<Option<Covered>, Error> {
    Ok(highest_below(db, file, at)?.filter(|range| range.end >= at))
}

/// The range with the highest start below `at`.
fn highest_below(db: &Connection, file: i64, at: u64) -> Result<Option<Covered>, Error> {
    let mut query = db.prepare_cached(
        "SELECT start_offset,end_offset,end_witness FROM transcript_position_ranges
         WHERE file=?1 AND start_offset<?2 ORDER BY start_offset DESC LIMIT 1",
    )?;
    query
        .query_row(params![file, sql(at)?], covered)
        .optional()?
        .transpose()
}

fn covered(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Covered, Error>> {
    let (start, end, witness) = (
        row.get::<_, i64>(0)?,
        row.get::<_, i64>(1)?,
        row.get::<_, Vec<u8>>(2)?,
    );
    Ok((|| {
        Ok(Covered {
            start: integer(start)?,
            end: integer(end)?,
            witness: witness.try_into().map_err(|_| Error::Internal)?,
        })
    })())
}

fn integer(value: i64) -> Result<u64, Error> {
    u64::try_from(value).map_err(|_| Error::Internal)
}

fn sql(value: u64) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::InvalidRequest)
}
