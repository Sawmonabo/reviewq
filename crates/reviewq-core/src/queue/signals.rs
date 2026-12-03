//! What a workflow snapshot says about a review: its source signals, our discussions, and
//! the reviewers' latest comment.

use std::collections::BTreeSet;

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::UserId;
use reviewq_protocol::ids::{GitSha, ReviewId};
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, params};

use crate::Error;
use crate::providers::git_hosting::provider::WorkflowSnapshot;

pub(crate) struct ObservedComments {
    count: i64,
    total: i64,
    open: Option<i64>,
    latest_at: Option<i64>,
}

pub(crate) fn observe_source(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    settings: Revision,
    source: &WorkflowSnapshot,
    reviewers: &BTreeSet<UserId>,
) -> Result<(), Error> {
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM notification_observations n WHERE n.review_id=?1 AND n.observed_at_ms>?2)",
        params![review.as_str(), source.observed_at_ms],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let approval = source.reviewer_approval(reviewers);
    let comments = count_discussions(
        source.discussions.iter().map(|thread| {
            (
                thread.resolution,
                thread
                    .notes
                    .iter()
                    .map(|note| (&note.author, note.created_at_ms)),
            )
        }),
        reviewers,
    );
    observe_signals(
        tx,
        review,
        settings,
        &source.review.head_sha,
        source.observed_at_ms,
        approval,
        Some(comments),
    )?;
    super::record_discussions(
        tx,
        review,
        settings,
        source.observed_at_ms,
        source.discussion_fingerprint,
    )
}

/// Our notes and threads among `threads`, each a resolution and its notes' authors and
/// creation times.
pub(crate) fn count_discussions<'a, A: IntoIterator<Item = (&'a UserId, i64)>>(
    threads: impl Iterator<Item = (reviewq_protocol::api::changes::DiscussionResolution, A)>,
    reviewers: &BTreeSet<UserId>,
) -> ObservedComments {
    use reviewq_protocol::api::changes::DiscussionResolution;
    let mut result = ObservedComments {
        count: 0,
        total: 0,
        open: Some(0),
        latest_at: None,
    };
    for (resolution, notes) in threads {
        let mut ours = 0;
        for (_, created_at_ms) in notes
            .into_iter()
            .filter(|(author, _)| reviewers.contains(*author))
        {
            ours += 1;
            result.latest_at = result.latest_at.max(Some(created_at_ms));
        }
        if ours == 0 {
            continue;
        }
        result.count += ours;
        result.total += 1;
        match resolution {
            DiscussionResolution::Unknown => result.open = None,
            DiscussionResolution::Open => result.open = result.open.map(|open| open + 1),
            _ => {}
        }
    }
    result
}

pub(crate) fn observe_signals(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    settings: Revision,
    head: &GitSha,
    observed_at: i64,
    approval: Option<bool>,
    comments: Option<ObservedComments>,
) -> Result<(), Error> {
    let comments = comments.as_ref();
    let changed = tx.prepare_cached(
        "INSERT INTO review_signals
            (review_id, settings_revision, source_sha, personal_approval, our_comments,
             observed_at_ms, our_threads, open_threads)
         VALUES (?1, ?2, ?3, ?4, coalesce(?5,0), ?6, ?7, ?8)
         ON CONFLICT(review_id) DO UPDATE SET
           settings_revision = ?2, source_sha = ?3, observed_at_ms = ?6,
           personal_approval = coalesce(?4,
             CASE WHEN (settings_revision,source_sha)=(?2,?3) THEN personal_approval END),
           our_comments = coalesce(?5,
             CASE WHEN (settings_revision,source_sha)=(?2,?3) THEN our_comments END, 0),
           our_threads = coalesce(?7,
             CASE WHEN (settings_revision,source_sha)=(?2,?3) THEN our_threads END),
           open_threads = CASE WHEN ?7 IS NOT NULL THEN ?8
             WHEN (settings_revision,source_sha)=(?2,?3) THEN open_threads END
         WHERE (observed_at_ms < ?6 OR (observed_at_ms = ?6 AND our_threads IS NULL AND ?7 IS NOT NULL))
           AND ((settings_revision,source_sha) <> (?2,?3)
             OR (?4 IS NOT NULL AND personal_approval IS NOT ?4)
             OR (?7 IS NOT NULL AND (our_comments,our_threads,open_threads) IS NOT (?5,?7,?8)))"
    )?.execute(params![
        review.as_str(), settings.as_sqlite_integer(), head.as_str(), approval,
        comments.map(|value| value.count), observed_at,
        comments.map(|value| value.total), comments.and_then(|value| value.open),
    ])?;
    let handoff_changed = comments
        .map(|comments| {
            observe_reviewer_activity(tx, review, settings, head, observed_at, comments.latest_at)
        })
        .transpose()?
        .unwrap_or(false);
    if changed == 0 {
        // A later, identical snapshot must still fence out older observations.
        tx.execute(
            "UPDATE review_signals SET observed_at_ms=?2
                        WHERE review_id=?1 AND observed_at_ms<?2",
            params![review.as_str(), observed_at],
        )?;
    }
    if changed != 0 || handoff_changed {
        super::advance(tx)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Queue,
                ResourceKey::Review(Some(review.clone())),
            ],
        )?;
    }
    Ok(())
}

fn observe_reviewer_activity(
    db: &Connection,
    review: &ReviewId,
    settings: Revision,
    head: &GitSha,
    observed_at: i64,
    latest_comment: Option<i64>,
) -> Result<bool, Error> {
    let changed = db.prepare_cached(
        "INSERT INTO review_reviewer_activity VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(review_id) DO UPDATE SET settings_revision=?2,source_sha=?3,
            latest_comment_at_ms=?4,observed_at_ms=?5
         WHERE observed_at_ms<=?5 AND (settings_revision,source_sha,latest_comment_at_ms) IS NOT (?2,?3,?4)",
    )?.execute(params![review.as_str(), settings.as_sqlite_integer(), head.as_str(), latest_comment, observed_at])? != 0;
    if !changed {
        db.prepare_cached(
            "UPDATE review_reviewer_activity SET observed_at_ms=?2 WHERE review_id=?1 AND observed_at_ms<?2",
        )?.execute(params![review.as_str(), observed_at])?;
    }
    Ok(changed)
}
