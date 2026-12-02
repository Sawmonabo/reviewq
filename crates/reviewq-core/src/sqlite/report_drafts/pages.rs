//! `read_draft`: one page of a run's draft, holding whole records up to the page budget.

use reviewq_protocol::api::reports::NoteSection;
use reviewq_protocol::ids::numbers::RecordRevision;
use reviewq_protocol::ids::{FindingId, RunId};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use rusqlite::{Connection, OptionalExtension, params};

use super::{passes, sequence};
use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::agents::provider::CallerLookup;
use crate::reports::record_rows::{self, FINDING_COLUMNS, NOTE_COLUMNS, section_order};
use crate::reports::{
    DraftCursor, DraftEntries, DraftPage, DraftRead, DraftSelection, FindingRecord,
    MAX_DRAFT_PAGE_BYTES, NoteKey, NoteLine, NoteRecord, refusals,
};
use crate::rows::{parse, stored, text};

pub(super) fn read(
    db: &Connection,
    provider: HostProvider,
    lookup: &CallerLookup,
    read: DraftRead,
) -> Result<DraftPage, Error> {
    let lead = refusals::caller(db, provider, lookup, Tool::ReadDraft)?.lead;
    let run = lead.run_id();
    let sequence = sequence(db, run.as_str())?;
    let DraftRead { selection, after } = read;
    let start = match after {
        Some(cursor) => {
            if &cursor.run != run || cursor.selection != selection {
                return Err(Error::InvalidFields(vec![FieldError::new(
                    "/cursor",
                    "This cursor belongs to another read. Send it with the selection it was issued for.",
                )]));
            }
            if cursor.sequence != sequence {
                return Err(Error::CursorExpired);
            }
            usize::try_from(cursor.position).map_err(|_| Error::Internal)?
        }
        None => 0,
    };
    let (entries, end, total) = match &selection {
        DraftSelection::Short => short(db, run, start)?,
        DraftSelection::Findings(ids) => findings(db, run, ids, start)?,
        DraftSelection::Notes(sections) => notes(db, run, sections, start)?,
    };
    let next = (end < total)
        .then(|| {
            Ok::<_, Error>(DraftCursor {
                run: run.clone(),
                selection,
                sequence,
                position: u32::try_from(end).map_err(|_| Error::Internal)?,
            })
        })
        .transpose()?;
    let receipt: Option<String> = db
        .prepare_cached("SELECT receipt_id FROM report_heads WHERE run_id=?1")?
        .query_row([run.as_str()], |row| row.get(0))
        .optional()?;
    Ok(DraftPage {
        receipt: receipt.as_deref().map(parse).transpose()?,
        pass: passes::open_pass(db, run.as_str())?,
        entries,
        next,
    })
}

/// How many of `sizes`, from `start`, fit the page budget: at least one, while any remain.
fn window(sizes: &[usize], start: usize) -> usize {
    let mut used = 0;
    let mut end = start;
    for size in sizes.iter().skip(start) {
        if end > start && used + size > MAX_DRAFT_PAGE_BYTES {
            break;
        }
        used += size;
        end += 1;
    }
    end
}

type Page = (DraftEntries, usize, usize);

fn short(db: &Connection, run: &RunId, start: usize) -> Result<Page, Error> {
    let lines = passes::lines(db, run, "f.finding")?;
    let mut notes = note_index(db, run, None)?;
    notes.sort_by_key(|note| note.order);
    let sizes: Vec<usize> = lines
        .iter()
        .map(|line| line.title.len())
        .chain(notes.iter().map(|note| note.title_bytes))
        .collect();
    let end = window(&sizes, start);
    let total = sizes.len();
    let split = lines.len();
    let findings = lines
        .into_iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect::<Vec<_>>();
    let notes = notes
        .into_iter()
        .enumerate()
        .filter(|(index, _)| (start..end).contains(&(split + index)))
        .map(|(_, note)| NoteLine {
            key: note.key,
            revision: note.revision,
            characters: note.characters,
        })
        .collect();
    Ok((DraftEntries::Short { findings, notes }, end, total))
}

fn findings(db: &Connection, run: &RunId, ids: &[FindingId], start: usize) -> Result<Page, Error> {
    let sql = format!(
        "SELECT {FINDING_COLUMNS} FROM report_draft_findings f
         JOIN report_draft_changes c ON c.run_id=f.run_id AND c.sequence=f.sequence
         WHERE f.run_id=?1 AND f.finding=?2"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut errors = Vec::new();
    let mut records: Vec<FindingRecord> = Vec::with_capacity(ids.len());
    for (index, id) in ids.iter().enumerate() {
        let mut found = statement.query(params![run.as_str(), id.number()])?;
        match found.next()? {
            Some(row) => {
                let record = record_rows::finding(row, 0)?;
                if !records.iter().any(|known| known.id == record.id) {
                    records.push(record);
                }
            }
            None => errors.push(FieldError::new(
                format!("/ids/{index}"),
                format!("{id} is not a finding of this run."),
            )),
        }
    }
    if !errors.is_empty() {
        return Err(Error::InvalidFields(errors));
    }
    records.sort_by_key(|record| record.id.number());
    let sizes: Vec<usize> = records.iter().map(finding_bytes).collect();
    let end = window(&sizes, start);
    let findings = records
        .into_iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    let entries = DraftEntries::Full {
        findings,
        notes: Vec::new(),
    };
    Ok((entries, end, sizes.len()))
}

fn notes(
    db: &Connection,
    run: &RunId,
    sections: &[NoteSection],
    start: usize,
) -> Result<Page, Error> {
    let mut index = note_index(db, run, Some(sections))?;
    index.sort_by_key(|note| note.order);
    let sizes: Vec<usize> = index
        .iter()
        .map(|note| note.title_bytes + note.body_bytes)
        .collect();
    let end = window(&sizes, start);
    let sql = format!(
        "SELECT {NOTE_COLUMNS} FROM report_draft_changes c WHERE c.run_id=?1 AND c.sequence=?2"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut notes: Vec<NoteRecord> = Vec::new();
    for note in index.iter().skip(start).take(end.saturating_sub(start)) {
        let mut found = statement.query(params![run.as_str(), note.sequence])?;
        let row = found.next()?.ok_or(Error::Internal)?;
        notes.push(record_rows::note(row, 0)?);
    }
    let entries = DraftEntries::Full {
        findings: Vec::new(),
        notes,
    };
    Ok((entries, end, sizes.len()))
}

/// A present note without its body.
struct NoteIndex {
    key: NoteKey,
    revision: RecordRevision,
    sequence: i64,
    order: (u8, i64),
    title_bytes: usize,
    body_bytes: usize,
    characters: u32,
}

fn note_index(
    db: &Connection,
    run: &RunId,
    sections: Option<&[NoteSection]>,
) -> Result<Vec<NoteIndex>, Error> {
    // A note's first sequence is its oldest change row's; the `+` keeps the lookup on the
    // note's own rows (`report_draft_change_section`) rather than a walk of the run's changes.
    let mut statement = db.prepare_cached(
        "SELECT n.section, n.title, c.revision, n.sequence,
           (SELECT min(+f.sequence) FROM report_draft_changes f
             WHERE f.run_id=n.run_id AND f.note_section=n.section AND f.note_title=n.title),
           length(CAST(c.body AS BLOB)), length(c.body)
         FROM report_draft_sections n JOIN report_draft_changes c ON c.run_id=n.run_id AND c.sequence=n.sequence
         WHERE n.run_id=?1 AND c.body<>''",
    )?;
    let mut found = statement.query([run.as_str()])?;
    let mut notes = Vec::new();
    while let Some(row) = found.next()? {
        let key = record_rows::note_key(text(row, 0)?, text(row, 1)?)?;
        if sections.is_some_and(|sections| !sections.contains(&key.section())) {
            continue;
        }
        let count = |column| -> Result<i64, Error> { Ok(row.get(column)?) };
        notes.push(NoteIndex {
            order: (section_order(key.section()), count(4)?),
            title_bytes: key.title().map_or(0, str::len),
            revision: stored(count(2)?)?,
            sequence: count(3)?,
            body_bytes: usize::try_from(count(5)?).map_err(|_| Error::Internal)?,
            characters: u32::try_from(count(6)?).map_err(|_| Error::Internal)?,
            key,
        });
    }
    Ok(notes)
}

/// The UTF-8 bytes of a finding's text fields and outcome, which the page budget counts.
fn finding_bytes(record: &FindingRecord) -> usize {
    record.fields.text_bytes()
        + record.outcome.as_ref().map_or(0, |outcome| {
            outcome.reason.len()
                + outcome
                    .discussion_ids
                    .iter()
                    .map(String::len)
                    .sum::<usize>()
        })
}
