//! `read_draft`: one page of a run's draft, holding whole records up to the page budget, as the
//! tool's reply. Where the next page starts is a plain `DraftPosition`; the caller seals it into
//! the reply's cursor.

use reviewq_protocol::api::reports::{NoteSection, PassState};
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::{RecordRevision, Revision};
use reviewq_protocol::ids::provider::NoteId;
use reviewq_protocol::ids::{DiscussionId, FindingId, PageCursor, ReceiptId, ResourceId, RunId};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use reviewq_protocol::tools::reviewing::ReadDraft;
use reviewq_protocol::tools::reviewing::results::{
    self, DraftPass, DraftRecords, DraftSummary, FindingLine, NoteLine, ReadDraftReply,
    RecordedOutcome,
};
use rusqlite::{Connection, OptionalExtension, params};

use super::passes::owed;
use super::record_rows::{self, FINDING_COLUMNS, NOTE_COLUMNS, section_order};
use super::records::{author_name, sequence};
use super::reminder::lines;
use super::{FindingRecord, NoteKey, NoteRecord, OpenPass, Reports, default_category, refusals};
use crate::Error;
use crate::providers::agents::provider::CallerLookup;
use crate::rows::{parse, stored, text};

/// Budget of one `read_draft` page: the sum of the UTF-8 bytes of the text fields of the
/// records on it. A page holds whole records within the budget, and always at least one: a
/// record whose fields are all at their limits can exceed the budget alone, and then fills a
/// page by itself.
pub const MAX_DRAFT_PAGE_BYTES: usize = 64 * 1024;

/// What one `read_draft` call reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftSelection {
    /// One line per active finding in ID order, then one per section.
    Short,
    /// These findings in full, in ID order. The protocol allows at most 10.
    Findings(Vec<FindingId>),
    /// These sections in full. `Extra` returns every extra section in the order first saved.
    Sections(Vec<NoteSection>),
}

/// Where the next page starts, bound to the run and the selection it was issued for: the
/// index of its first entry in the selection's order. It continues only a read of the same run
/// and selection, while the run's draft sequence stays at `sequence`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftPosition {
    pub run: RunId,
    pub selection: DraftSelection,
    pub sequence: Revision,
    pub position: u32,
}

/// One page as the store read it.
pub(crate) struct DraftPage {
    /// The run's current version.
    pub(crate) receipt: Option<ReceiptId>,
    pub(crate) pass: Option<OpenPass>,
    pub(crate) entries: DraftEntries,
    pub(crate) next: Option<DraftPosition>,
}

pub(crate) enum DraftEntries {
    Short {
        findings: Vec<FindingLine>,
        notes: Vec<NoteLine>,
    },
    Full {
        findings: Vec<FindingRecord>,
        notes: Vec<NoteRecord>,
    },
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

/// Entries of one page, where the page ends and how many entries the selection holds.
type Page = (DraftEntries, usize, usize);

impl Reports<'_> {
    /// Reads one page of the run's draft in one read: `selection` continued at `after`.
    pub(crate) async fn draft_page(
        self,
        provider: &ProviderId,
        caller: CallerLookup,
        selection: DraftSelection,
        after: Option<DraftPosition>,
    ) -> Result<DraftPage, Error> {
        let agent = refusals::CallingAgent::new(self.core, provider);
        self.core
            .store()
            .read(move |db| read(db, &agent, &caller, selection, after))
            .await
    }
}

/// Reads one page of the run's draft for the calling lead or child of `provider`: the findings
/// `ids` names, the sections `sections` names, or the short list with the current version and
/// the open pass when neither is given, continued at `after`, the decoded cursor of `input`.
/// `seal` turns the next page's position into the reply's cursor. A read is not replayed, so
/// only the caller's lead and role are used.
///
/// Fails with `InvalidFields` for a requested ID that names no finding of the run, at `/ids/N`
/// for each, N being its index in the input; for a position issued for another run or
/// selection, and for one issued before the draft last changed, at `/cursor`; and with a root
/// field error for a caller tied to no review. Other store errors pass through.
pub async fn read_draft(
    reports: &Reports<'_>,
    provider: &ProviderId,
    caller: CallerLookup,
    input: ReadDraft,
    after: Option<DraftPosition>,
    seal: impl FnOnce(DraftPosition) -> Result<PageCursor, Error>,
) -> Result<ReadDraftReply, Error> {
    let selection = if !input.ids.is_empty() {
        DraftSelection::Findings(input.ids.to_vec())
    } else if !input.sections.is_empty() {
        DraftSelection::Sections(input.sections)
    } else {
        DraftSelection::Short
    };
    let page = match reports.draft_page(provider, caller, selection, after).await {
        Err(Error::CursorExpired) => {
            return Err(Error::InvalidFields(vec![FieldError::new(
                "/cursor",
                "A finding or section was saved or changed after this cursor was issued. Read again without cursor to start from the first page.",
            )]));
        }
        page => page?,
    };
    let cursor = page.next.map(seal).transpose()?;
    Ok(match page.entries {
        DraftEntries::Short { findings, notes } => ReadDraftReply::Summary(DraftSummary {
            receipt_id: page
                .receipt
                .map(|receipt| ResourceId::new(receipt.as_str()).map_err(|_| Error::Internal))
                .transpose()?,
            pass: page.pass.map(pass).transpose()?,
            findings,
            sections: notes,
            cursor,
        }),
        DraftEntries::Full { findings, notes } => ReadDraftReply::Records(DraftRecords {
            findings: findings
                .into_iter()
                .map(finding_record)
                .collect::<Result<_, _>>()?,
            sections: notes.into_iter().map(note_record).collect(),
            cursor,
        }),
    })
}

fn read(
    db: &Connection,
    agent: &refusals::CallingAgent,
    lookup: &CallerLookup,
    selection: DraftSelection,
    after: Option<DraftPosition>,
) -> Result<DraftPage, Error> {
    let lead = refusals::caller(db, agent, lookup, Tool::ReadDraft)?.lead;
    let run = lead.run_id();
    let sequence = sequence(db, run.as_str())?;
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
        DraftSelection::Sections(sections) => notes(db, run, sections, start)?,
    };
    let next = (end < total)
        .then(|| {
            Ok::<_, Error>(DraftPosition {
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
        pass: super::passes::open_pass(db, run.as_str())?,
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

fn short(db: &Connection, run: &RunId, start: usize) -> Result<Page, Error> {
    let lines = lines(db, run, "f.finding")?;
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
            section: note.key.section(),
            title: note.key.title().map(str::to_owned),
            revision: note.revision.get(),
            length: u64::from(note.characters),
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

/// The open pass as `read_draft` shows it, with what the lead owes.
fn pass(pass: OpenPass) -> Result<DraftPass, Error> {
    Ok(DraftPass {
        kind: pass.kind,
        waiting: pass.state == PassState::Waiting,
        owes: owed(&pass),
        discussion_ids: pass
            .batch
            .map(|batch| batch.discussion_ids)
            .unwrap_or_default()
            .into_iter()
            .map(|id| DiscussionId::new(&id).map_err(|_| Error::Internal))
            .collect::<Result<_, _>>()?,
    })
}

fn finding_record(record: FindingRecord) -> Result<results::FindingRecord, Error> {
    let active = record.is_active();
    let fields = record.fields;
    Ok(results::FindingRecord {
        id: record.id,
        revision: record.revision.get(),
        active,
        author: author_name(record.author),
        title: fields.title,
        severity: fields.severity,
        blocking: fields.blocking,
        kind: fields.kind,
        category: fields
            .category
            .unwrap_or_else(|| default_category(fields.kind).to_owned()),
        locations: fields.locations,
        issue: fields.issue,
        consequence: fields.consequence,
        evidence: fields.evidence,
        proposed_comment: fields.proposed_comment,
        reply_to_note: fields
            .reply_to_note
            .map(|note| NoteId::new(&note).map_err(|_| Error::Internal))
            .transpose()?,
        details: fields.details,
        outcome: record
            .outcome
            .map(|outcome| {
                Ok::<_, Error>(RecordedOutcome {
                    outcome: outcome.conclusion,
                    reason: outcome.reason,
                    discussion_ids: outcome
                        .discussion_ids
                        .into_iter()
                        .map(|id| DiscussionId::new(&id).map_err(|_| Error::Internal))
                        .collect::<Result<_, _>>()?,
                    checked_sha: outcome.checked_sha,
                })
            })
            .transpose()?,
    })
}

fn note_record(record: NoteRecord) -> results::NoteRecord {
    results::NoteRecord {
        section: record.key.section(),
        title: record.key.title().map(str::to_owned),
        revision: record.revision.get(),
        body: record.body,
    }
}
