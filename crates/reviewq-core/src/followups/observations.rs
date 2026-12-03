//! Threads, notes and observations: what changed in a selected discussion since the monitor
//! last read it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{NoteId, UserId};
use reviewq_protocol::ids::{ReportHash, ReviewId, RunId};
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::batches::open_batch;
use super::{MAX_SELECTED_NOTES, MonitoredReview, Selection};
use crate::Error;
use crate::providers::git_hosting::provider::{WorkflowDiscussion, WorkflowNote, WorkflowSnapshot};

/// What a follow-up observation saw on a selected thread.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ObservationKind {
    Reply,
    Edit,
    Resolved,
    Reopened,
    Requested,
}

impl ObservationKind {
    /// Every kind, in declaration order.
    pub(crate) const ALL: &'static [Self] = &[
        Self::Reply,
        Self::Edit,
        Self::Resolved,
        Self::Reopened,
        Self::Requested,
    ];

    /// The stored text.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Edit => "edit",
            Self::Resolved => "resolved",
            Self::Reopened => "reopened",
            Self::Requested => "requested",
        }
    }

    /// The kind a stored text names; `Internal` for any other text.
    fn parse(text: &str) -> Result<Self, Error> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.as_str() == text)
            .ok_or(Error::Internal)
    }
}

/// A selected thread's stored original note, discussion version and reviewer.
struct SelectionRow {
    original: String,
    version: String,
    reviewer: String,
}

/// A selected original note, checked against the merge request's discussions.
pub(crate) struct VerifiedThread<'a> {
    note: &'a WorkflowNote,
    discussion: &'a WorkflowDiscussion,
    finding_ids: &'a [String],
}

pub(crate) fn verified_threads<'a>(
    snapshot: &'a WorkflowSnapshot,
    selections: &'a [Selection],
    reviewers: &BTreeSet<UserId>,
) -> Result<Vec<VerifiedThread<'a>>, Error> {
    let mut output = Vec::new();
    for selection in selections {
        let discussion = snapshot
            .discussions
            .iter()
            .find(|row| row.id == selection.discussion_id)
            .ok_or(Error::Conflict)?;
        for original in &selection.original_note_ids {
            let note = discussion
                .notes
                .iter()
                .find(|note| note.id == *original && reviewers.contains(&note.author))
                .ok_or(Error::Conflict)?;
            output.push(VerifiedThread {
                note,
                discussion,
                finding_ids: &selection.finding_ids,
            });
        }
    }
    Ok(output)
}

pub(crate) fn monitored_reviewers(
    db: &Connection,
    authenticated: &UserId,
) -> Result<BTreeSet<UserId>, Error> {
    let mut statement = db.prepare_cached("SELECT reviewer_id FROM settings_reviewers")?;
    let mut rows = statement.query([])?;
    let mut output = BTreeSet::new();
    while let Some(row) = rows.next()? {
        output.insert(crate::rows::parsed(row, 0)?);
    }
    output.insert(authenticated.clone());
    Ok(output)
}

fn reviewer_threads<'a>(
    snapshot: &'a WorkflowSnapshot,
    reviewers: &'a BTreeSet<UserId>,
) -> impl Iterator<Item = VerifiedThread<'a>> {
    snapshot.discussions.iter().filter_map(|discussion| {
        let root = discussion.root_note_id.as_ref()?;
        let note = discussion
            .notes
            .iter()
            .find(|note| note.id == *root && reviewers.contains(&note.author))?;
        Some(VerifiedThread {
            note,
            discussion,
            finding_ids: &[],
        })
    })
}

pub(crate) fn save_selection(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    threads: Vec<VerifiedThread<'_>>,
) -> Result<(), Error> {
    for thread in &threads {
        save_thread(db, review, generation, thread, true, None)?;
    }
    Ok(())
}

/// The selection of a stored generation as a command carries it: each selected original note
/// found in the live read by its ID and grouped by its discussion, with the findings its notes
/// answer. `PayloadTooLarge` over 500 selected notes; `Conflict` when a note is gone.
pub(crate) fn stored_selection(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    snapshot: &WorkflowSnapshot,
) -> Result<Vec<Selection>, Error> {
    let mut findings = db.prepare_cached(
        "SELECT finding_id FROM followup_thread_findings
         WHERE review_id=?1 AND generation=?2 AND original_note_id=?3 ORDER BY finding_id",
    )?;
    let mut output: Vec<Selection> = Vec::new();
    for row in selected(db, review, generation)? {
        let id = row
            .original
            .parse::<NoteId>()
            .map_err(|_| Error::Internal)?;
        let discussion = snapshot
            .discussions
            .iter()
            .find(|discussion| discussion.notes.iter().any(|note| note.id == id))
            .ok_or(Error::Conflict)?;
        let answered = findings
            .query_map(
                params![
                    review.as_str(),
                    generation.as_sqlite_integer(),
                    row.original
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let position = output
            .iter()
            .position(|selection| selection.discussion_id == discussion.id);
        let selection = match position {
            Some(index) => &mut output[index],
            None => {
                output.push(Selection {
                    discussion_id: discussion.id.clone(),
                    original_note_ids: Vec::new(),
                    finding_ids: Vec::new(),
                });
                output.last_mut().ok_or(Error::Internal)?
            }
        };
        selection.original_note_ids.push(id);
        for finding in answered {
            if !selection.finding_ids.contains(&finding) {
                selection.finding_ids.push(finding);
            }
        }
    }
    Ok(output)
}

/// Bounded auto selection never replaces an explicit choice for an original note.
pub(crate) fn add_reviewer_threads(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    snapshot: &WorkflowSnapshot,
    reviewers: &BTreeSet<UserId>,
    previous_complete_at: Option<i64>,
    selected: bool,
) -> Result<bool, Error> {
    let threads: Vec<_> = reviewer_threads(snapshot, reviewers).collect();
    let mut count: i64 = db.query_row(
        "SELECT count(*) FROM followup_threads WHERE review_id=?1 AND generation=?2",
        params![review.as_str(), generation.as_sqlite_integer()],
        |row| row.get(0),
    )?;
    let mut changed = false;
    for thread in &threads {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM followup_threads WHERE review_id=?1 AND generation=?2 AND original_note_id=?3)",
            params![review.as_str(), generation.as_sqlite_integer(), thread.note.id.as_str()],
            |row| row.get(0),
        )?;
        if exists {
            continue;
        }
        count += 1;
        if count > i64::from(MAX_SELECTED_NOTES) {
            return Err(Error::PayloadTooLarge);
        }
        save_thread(
            db,
            review,
            generation,
            thread,
            selected,
            previous_complete_at,
        )?;
        changed = true;
    }
    Ok(changed)
}

fn save_thread(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    thread: &VerifiedThread<'_>,
    selected: bool,
    previous_complete_at: Option<i64>,
) -> Result<(), Error> {
    let original = thread.note.id.as_str();
    let through = previous_complete_at.map(|previous| previous.max(thread.note.created_at_ms));
    let fingerprint = through.is_none().then(|| fingerprint(thread.discussion));
    db.prepare_cached(
        "INSERT INTO followup_threads(review_id, generation, original_note_id, discussion_id,
            reviewer_id, selected, discussion_version, baseline_sha256, resolved)
         VALUES(?1,?2,?3,?4,?5,?6,'1',?7,?8)",
    )?
    .execute(params![
        review.as_str(),
        generation.as_sqlite_integer(),
        original,
        thread.discussion.id,
        thread.note.author.as_str(),
        selected,
        fingerprint.as_ref().map(ReportHash::as_str),
        thread.discussion.resolution.resolved()
    ])?;
    for finding in thread.finding_ids {
        db.prepare_cached(
            "INSERT INTO followup_thread_findings(review_id,generation,original_note_id,finding_id)
             VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            review.as_str(),
            generation.as_sqlite_integer(),
            original,
            finding
        ])?;
    }
    if selected {
        save_notes(db, review, generation, original, thread.discussion, through)?;
    }
    Ok(())
}

fn save_notes(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    original: &str,
    discussion: &WorkflowDiscussion,
    through_ms: Option<i64>,
) -> Result<(), Error> {
    let mut insert = db.prepare_cached(
        "INSERT INTO followup_note_baselines(review_id,generation,original_note_id,note_id,body_sha256)
         VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(review_id,generation,original_note_id,note_id)
         DO UPDATE SET body_sha256=excluded.body_sha256",
    )?;
    for note in discussion
        .notes
        .iter()
        .filter(|note| through_ms.is_none_or(|end| note.created_at_ms <= end))
    {
        insert.execute(params![
            review.as_str(),
            generation.as_sqlite_integer(),
            original,
            note.id.as_str(),
            note.body_hash.as_str(),
        ])?;
    }
    Ok(())
}

pub(super) fn fingerprint(discussion: &WorkflowDiscussion) -> ReportHash {
    let mut notes: Vec<_> = discussion.notes.iter().collect();
    notes.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    let mut digest = Sha256::new();
    update_framed(&mut digest, discussion.id.as_bytes());
    digest.update([discussion.resolution.resolved().map_or(2, u8::from)]);
    for note in notes {
        note.id.hash_input(|bytes| digest.update(bytes));
        note.author.hash_input(|bytes| digest.update(bytes));
        update_framed(&mut digest, note.body_hash.as_str().as_bytes());
    }
    ReportHash::from_sha256(digest.finalize().into())
}

fn selected(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
) -> Result<Vec<SelectionRow>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT original_note_id, discussion_version, reviewer_id FROM followup_threads
         WHERE review_id=?1 AND generation=?2 AND selected=1 ORDER BY original_note_id LIMIT 501",
    )?;
    let rows = statement.query_map(
        params![review.as_str(), generation.as_sqlite_integer()],
        |row| {
            Ok(SelectionRow {
                original: row.get(0)?,
                version: row.get(1)?,
                reviewer: row.get(2)?,
            })
        },
    )?;
    let output = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if output.len() > 500 {
        return Err(Error::PayloadTooLarge);
    }
    Ok(output)
}

fn exact_discussion<'a>(
    row: &SelectionRow,
    snapshot: &'a WorkflowSnapshot,
) -> Result<&'a WorkflowDiscussion, Error> {
    let id = row
        .original
        .parse::<NoteId>()
        .map_err(|_| Error::Internal)?;
    let reviewer = row
        .reviewer
        .parse::<UserId>()
        .map_err(|_| Error::Internal)?;
    snapshot
        .discussions
        .iter()
        .find(|discussion| {
            discussion
                .notes
                .iter()
                .any(|note| note.id == id && note.author == reviewer)
        })
        .ok_or(Error::Conflict)
}

pub(crate) fn require_known_threads(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    snapshot: &WorkflowSnapshot,
    reviewers: &BTreeSet<UserId>,
) -> Result<(), Error> {
    for row in selected(db, review, generation)? {
        if !row
            .reviewer
            .parse::<UserId>()
            .is_ok_and(|actor| reviewers.contains(&actor))
        {
            return Err(Error::Conflict);
        }
        exact_discussion(&row, snapshot)?;
    }
    Ok(())
}

pub(crate) fn review_now(
    db: &Connection,
    review: &ReviewId,
    run: &RunId,
    generation: Revision,
    submission: &str,
    snapshot: &WorkflowSnapshot,
    time: i64,
) -> Result<String, Error> {
    let selection = selected(db, review, generation)?;
    if selection.is_empty() {
        return Err(Error::Conflict);
    }
    let batch = open_batch(db, review, run, generation, time, true)?;
    let mut by_discussion: HashMap<&String, String> = HashMap::new();
    for row in selection {
        let discussion = exact_discussion(&row, snapshot)?;
        if let Some(id) = by_discussion.get(&discussion.id) {
            link_original(db, review, generation, id, &row.original)?;
            continue;
        }
        let observation = Uuid::new_v4().to_string();
        let fingerprint = fingerprint(discussion);
        db.prepare_cached(
            "INSERT INTO followup_observations(observation_id,review_id,generation,original_note_id,
                discussion_id,discussion_version,occurrence_key,kind,actor_id,observed_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        )?.execute(params![
            observation, review.as_str(), generation.as_sqlite_integer(), row.original,
            discussion.id, format!("{}:{}", row.version, fingerprint), format!("request:{submission}"),
            ObservationKind::Requested.as_str(), snapshot.authenticated_actor.to_string(),
            snapshot.observed_at_ms,
        ])?;
        attach(db, review, &batch, &observation)?;
        link_original(db, review, generation, &observation, &row.original)?;
        by_discussion.insert(&discussion.id, observation);
    }
    Ok(batch)
}

fn link_original(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    observation: &str,
    original: &str,
) -> Result<(), Error> {
    db.prepare_cached(
        "INSERT INTO followup_observation_origins(review_id,observation_id,generation,original_note_id)
         VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",
    )?.execute(params![review.as_str(),observation,generation.as_sqlite_integer(),original])?;
    Ok(())
}

pub(crate) fn same_enrollment(
    db: &Connection,
    review: &ReviewId,
    generation: Revision,
    requested: &[VerifiedThread<'_>],
) -> Result<bool, Error> {
    let mut statement = db.prepare_cached(
        "SELECT t.original_note_id,t.discussion_id,
          (SELECT json_group_array(f.finding_id) FROM (SELECT finding_id
             FROM followup_thread_findings WHERE review_id=t.review_id AND generation=t.generation
               AND original_note_id=t.original_note_id ORDER BY length(finding_id), finding_id) f)
         FROM followup_threads t WHERE t.review_id=?1 AND t.generation=?2 AND t.selected=1 LIMIT 501",
    )?;
    let mut rows = statement.query(params![review.as_str(), generation.as_sqlite_integer()])?;
    let mut current = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let original: String = row.get(0)?;
        let discussion: Option<String> = row.get(1)?;
        let findings: Vec<String> =
            serde_json::from_str(crate::rows::text(row, 2)?).map_err(|_| Error::Internal)?;
        current.insert(original, (discussion, findings));
    }
    let next: BTreeMap<_, _> = requested
        .iter()
        .map(|item| {
            let mut findings = item.finding_ids.to_vec();
            findings.sort();
            findings.dedup();
            (
                item.note.id.to_string(),
                (Some(item.discussion.id.clone()), findings),
            )
        })
        .collect();
    Ok(current == next)
}

fn attach(db: &Connection, review: &ReviewId, batch: &str, observation: &str) -> Result<(), Error> {
    db.prepare_cached(
        "INSERT INTO followup_members(review_id,batch_id,observation_id)
         VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
    )?
    .execute(params![review.as_str(), batch, observation])?;
    Ok(())
}

/// Moves the members of batch `old` to a pending batch of `generation`, opened by the first
/// member kept: each observation whose originals the generation still selects, by the same
/// reviewer, copied into it when it was seen under another generation.
pub(super) fn transfer(
    db: &Connection,
    review: &ReviewId,
    run: &RunId,
    old: &str,
    generation: Revision,
    time: i64,
    manual: bool,
) -> Result<(), Error> {
    let mut statement = db.prepare_cached(
        "SELECT o.observation_id,o.generation,o.discussion_id,o.discussion_version,o.occurrence_key,
            o.kind,o.actor_id,o.note_id,o.observed_at_ms,
          (SELECT json_group_array(n.original_note_id) FROM followup_observation_origins g
            JOIN followup_threads n ON n.review_id=g.review_id AND n.original_note_id=g.original_note_id
            JOIN followup_threads p ON p.review_id=g.review_id AND p.generation=g.generation AND p.original_note_id=g.original_note_id
            WHERE g.review_id=o.review_id AND g.observation_id=o.observation_id
              AND n.generation=?3 AND n.selected=1 AND n.discussion_id=o.discussion_id AND n.reviewer_id=p.reviewer_id)
         FROM followup_members m JOIN followup_observations o USING(review_id,observation_id)
         WHERE m.review_id=?1 AND m.batch_id=?2 ORDER BY o.observation_id",
    )?;
    let mut rows = statement.query(params![
        review.as_str(),
        old,
        generation.as_sqlite_integer()
    ])?;
    let mut next = None;
    while let Some(row) = rows.next()? {
        let prior: String = row.get(0)?;
        let mut origins: Vec<String> =
            serde_json::from_str(crate::rows::text(row, 9)?).map_err(|_| Error::Internal)?;
        origins.sort_unstable();
        let Some(original) = origins.first() else {
            continue;
        };
        let observed_generation: i64 = row.get(1)?;
        let id = if observed_generation == generation.as_sqlite_integer() {
            prior.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            let occurrence: String = row.get(4)?;
            db.prepare_cached(
                "INSERT INTO followup_observations(observation_id,review_id,generation,original_note_id,
                    discussion_id,discussion_version,occurrence_key,kind,actor_id,note_id,observed_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                 ON CONFLICT(review_id,generation,original_note_id,occurrence_key) DO NOTHING",
            )?.execute(params![id,review.as_str(),generation.as_sqlite_integer(),original,
                row.get::<_,String>(2)?,row.get::<_,String>(3)?,occurrence,
                ObservationKind::parse(crate::rows::text(row, 5)?)?.as_str(),
                row.get::<_,Option<String>>(6)?,row.get::<_,Option<String>>(7)?,row.get::<_,i64>(8)?])?;
            let id: String = db.query_row(
                "SELECT observation_id FROM followup_observations WHERE review_id=?1 AND generation=?2
                 AND original_note_id=?3 AND occurrence_key=?4 AND discussion_id=?5 AND discussion_version=?6",
                params![review.as_str(),generation.as_sqlite_integer(),original,occurrence,row.get::<_,String>(2)?,
                    row.get::<_,String>(3)?], |row| row.get(0),
            )?;
            for original in origins {
                link_original(db, review, generation, &id, &original)?;
            }
            id
        };
        let next_batch = match &next {
            Some(id) => id,
            None => next.insert(open_batch(db, review, run, generation, time, manual)?),
        };
        attach(db, review, next_batch, &id)?;
        db.prepare_cached(
            "INSERT INTO followup_member_predecessors(review_id,batch_id,observation_id,
                predecessor_batch_id,predecessor_observation_id) VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
        )?.execute(params![review.as_str(),next_batch,id,old,prior])?;
    }
    Ok(())
}

pub(crate) fn adopt_remote(
    db: &Connection,
    target: &MonitoredReview,
    snapshot: &WorkflowSnapshot,
    reviewers: &BTreeSet<UserId>,
    time: i64,
) -> Result<bool, Error> {
    let mut changed = false;
    let mut batch_id = None;
    let mut occurrences: HashMap<(&String, ObservationKind, Option<&NoteId>), String> =
        HashMap::new();
    for row in selected(db, &target.review, target.generation)? {
        let Ok(discussion) = exact_discussion(&row, snapshot) else {
            continue;
        };
        let previous: (Option<String>, Option<bool>) = db.query_row(
            "SELECT baseline_sha256,resolved FROM followup_threads
             WHERE review_id=?1 AND generation=?2 AND original_note_id=?3",
            params![
                target.review.as_str(),
                target.generation.as_sqlite_integer(),
                row.original
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let current_hash = fingerprint(discussion);
        if previous.0.as_deref() == Some(current_hash.as_str()) {
            continue;
        }
        let version = row
            .version
            .parse::<u64>()
            .map_err(|_| Error::Internal)?
            .checked_add(1)
            .ok_or(Error::Internal)?;
        let mut observed = Vec::new();
        if let (Some(prior), Some(resolved)) = (previous.1, discussion.resolution.resolved())
            && prior != resolved
            && !discussion
                .resolved_by
                .as_ref()
                .is_some_and(|actor| reviewers.contains(actor))
        {
            observed.push(if resolved {
                (
                    ObservationKind::Resolved,
                    NotificationKind::Resolved,
                    None,
                    discussion.resolved_by.as_ref(),
                )
            } else {
                (
                    ObservationKind::Reopened,
                    NotificationKind::Reopened,
                    None,
                    discussion.resolved_by.as_ref(),
                )
            });
        }
        let mut stored = db.prepare_cached(
            "SELECT body_sha256 FROM followup_note_baselines WHERE review_id=?1 AND generation=?2
             AND original_note_id=?3 AND note_id=?4",
        )?;
        for note in &discussion.notes {
            if reviewers.contains(&note.author) {
                continue;
            }
            let prior = stored
                .query_row(
                    params![
                        target.review.as_str(),
                        target.generation.as_sqlite_integer(),
                        row.original,
                        note.id.to_string()
                    ],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            match prior.as_deref() {
                Some(before) if before == note.body_hash.as_str() => {}
                Some(_) => observed.push((
                    ObservationKind::Edit,
                    NotificationKind::EditedReply,
                    Some(&note.id),
                    Some(&note.author),
                )),
                None => observed.push((
                    ObservationKind::Reply,
                    NotificationKind::Reply,
                    Some(&note.id),
                    Some(&note.author),
                )),
            }
        }
        save_notes(
            db,
            &target.review,
            target.generation,
            &row.original,
            discussion,
            None,
        )?;
        db.execute(
            "UPDATE followup_threads SET discussion_id=?4,discussion_version=?5,baseline_sha256=?6,
                 resolved=coalesce(?7,resolved)
             WHERE review_id=?1 AND generation=?2 AND original_note_id=?3",
            params![
                target.review.as_str(),
                target.generation.as_sqlite_integer(),
                row.original,
                discussion.id,
                version.to_string(),
                current_hash.as_str(),
                discussion.resolution.resolved()
            ],
        )?;
        for (kind, inbox_kind, note, actor) in observed {
            let key = (&discussion.id, kind, note);
            if let Some(existing) = occurrences.get(&key) {
                link_original(
                    db,
                    &target.review,
                    target.generation,
                    existing,
                    &row.original,
                )?;
                continue;
            }
            let id = Uuid::new_v4().to_string();
            let provenance = format!(
                "{}:{version}:{}",
                kind.as_str(),
                note.map_or("0", NoteId::as_str)
            );
            let hash = note
                .and_then(|id| discussion.notes.iter().find(|note| note.id == *id))
                .map(|note| note.body_hash.as_str());
            let notification = crate::notifications::occurrence_for(
                db,
                &target.review,
                &discussion.id,
                inbox_kind,
                note,
                hash,
                snapshot.observed_at_ms,
            )?;
            db.prepare_cached(
                "INSERT INTO followup_observations(observation_id,review_id,generation,original_note_id,
                    discussion_id,discussion_version,occurrence_key,kind,actor_id,note_id,observed_at_ms,notification_id)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            )?.execute(params![
                id,target.review.as_str(),target.generation.as_sqlite_integer(),row.original,
                discussion.id,format!("{version}:{current_hash}"),provenance,kind.as_str(),
                actor.map(|id|id.to_string()),note.map(|id|id.to_string()),snapshot.observed_at_ms,
                notification.as_ref().map(|id|id.as_str()),
            ])?;
            let batch = match &batch_id {
                Some(id) => id,
                None => batch_id.insert(open_batch(
                    db,
                    &target.review,
                    &target.run,
                    target.generation,
                    time,
                    false,
                )?),
            };
            attach(db, &target.review, batch, &id)?;
            link_original(db, &target.review, target.generation, &id, &row.original)?;
            occurrences.insert(key, id);
            changed = true;
        }
    }
    Ok(changed)
}
