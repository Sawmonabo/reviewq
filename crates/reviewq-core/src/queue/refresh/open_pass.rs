//! The refresh's open pass over one project: the rows of its open lists that name a board
//! ticket, and the open ones among what changed while they were read. Each page is staged as it
//! arrives and matched to the staged board tickets in SQL, so the pass holds one page at a time.

use futures_util::future::{BoxFuture, try_join};
use futures_util::stream::{self, StreamExt};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::MergeRequestIid;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::MatchedReview;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::{
    HistoryCandidate, Listed, ListedReview, ProjectHistoryRow, ReviewList, ReviewListing,
};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::git_hosting::update_seek::UpdateSeek;
use crate::queue::history::{HISTORY_PAGES, HistorySource, Watch, changes_since, read_changes};
use crate::queue::reviews::author_id;
use crate::rows::{parse, text};
use crate::{Core, Error};

/// As many merge requests as one staged read hands over: one Git host page.
const BATCH: i64 = 100;

/// As many merge requests as are read on their own at a time: as many requests as ReviewQ
/// sends the Git host at once.
const AT_ONCE: usize = 4;

/// What a read of a project's changes notes, in staging under `owner`: the open rows that name
/// a ticket of the project's boards, for the open pass, or one no open merge request named, for
/// the closed pass.
pub(super) struct StagedWatch<'a> {
    pub(super) core: &'a Core,
    pub(super) owner: i64,
    pub(super) project: &'a ConfiguredProject,
    pub(super) open_pass: bool,
}

impl Watch for StagedWatch<'_> {
    fn note<'a>(&'a mut self, rows: &'a [ProjectHistoryRow]) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let page = Value::Array(
                rows.iter()
                    .map(|row| {
                        json!({
                            "iid": row.iid.as_str(),
                            "closed": row.closed,
                            "updated": row.updated_at_ms,
                            "keys": keys(&row.keys),
                        })
                    })
                    .collect(),
            )
            .to_string();
            let (owner, open_pass) = (self.owner, self.open_pass);
            let (origin, project) = place(self.project);
            self.core
                .store()
                .write(move |tx| {
                    let args = params![owner, origin, project, page];
                    tx.prepare_cached(
                        "DELETE FROM staged_changes WHERE (owner,origin,project_id)=(?1,?2,?3)
                         AND iid IN (SELECT value->>'iid' FROM json_each(?4))",
                    )?
                    .execute(args)?;
                    let watched = watched("k.value", open_pass);
                    tx.prepare_cached(&format!(
                        "INSERT INTO staged_changes(owner,origin,project_id,iid,keys,updated_at_ms)
                         SELECT ?1,?2,?3,r.value->>'iid',
                           (SELECT json_group_array(k.value) FROM json_each(r.value->'keys') k
                            WHERE {watched}),
                           r.value->>'updated'
                         FROM json_each(?4) r WHERE NOT (r.value->>'closed') AND EXISTS (
                           SELECT 1 FROM json_each(r.value->'keys') k WHERE {watched})
                         ON CONFLICT DO UPDATE SET keys=excluded.keys,
                           updated_at_ms=excluded.updated_at_ms"
                    ))?
                    .execute(args)?;
                    Ok(())
                })
                .await
        })
    }
}

/// The open pass over `project`: its open list and the list of those being merged, read at
/// the same time, then what changed since the earlier of their first answers. One that moved
/// between the two lists while they were read is in neither, and the Git host records the move
/// as an update, so it is among those changes. Everything found is staged under `owner` with
/// its board tickets. More changes than [`HISTORY_PAGES`] hold in that time are
/// `PayloadTooLarge`, as nothing of that read is kept.
pub(super) async fn open_pass(
    core: &Core,
    source: HistorySource<'_>,
    owner: i64,
    project: &ConfiguredProject,
) -> Result<(), Error> {
    let listing = source.listing;
    let path = listing.project_path(project.clone()).await?;
    let (opened_at, locked_at) = try_join(
        stage_list(core, listing, owner, project, &path, ReviewList::Open),
        stage_list(core, listing, owner, project, &path, ReviewList::Merging),
    )
    .await?;
    let since = changes_since(opened_at, locked_at, source.short_name)?;
    let mut watch = StagedWatch {
        core,
        owner,
        project,
        open_pass: true,
    };
    let mut seek = UpdateSeek::new(Some(since));
    let mut read = false;
    for _ in 0..HISTORY_PAGES {
        if !read_changes(&mut watch, listing, project, &mut seek)
            .await?
            .more
        {
            read = true;
            break;
        }
    }
    if !read {
        return Err(Error::PayloadTooLarge);
    }
    fill_heads(core, listing, owner, project).await?;
    let (origin, id) = place(project);
    core.store()
        .write(move |tx| settle(tx, owner, &origin, &id))
        .await?;
    // One closed since is not open now; the saved scan before the closed pass holds it.
    verify_changes(core, listing, owner, project, true).await
}

/// Reads the merge requests `watch` noted in staging for `project`, a page at a time, in their
/// current state, and stages those that still name a watched ticket with their tickets: for
/// the open pass only those open now. The noted ones are then forgotten.
pub(super) async fn verify_changes(
    core: &Core,
    listing: &dyn ReviewListing,
    owner: i64,
    project: &ConfiguredProject,
    open_pass: bool,
) -> Result<(), Error> {
    let (origin, id) = place(project);
    let mut after = String::new();
    loop {
        let (origin, id, from) = (origin.clone(), id.clone(), after.clone());
        let batch = core
            .store()
            .read(move |db| noted(db, owner, &origin, &id, &from))
            .await?;
        let Some(last) = batch.last() else {
            break;
        };
        after = last.iid.to_string();
        let found = listing
            .verify_history_candidates(project.clone(), batch)
            .await?
            .into_iter()
            .filter(|found| {
                !open_pass
                    || found
                        .review
                        .as_ref()
                        .is_none_or(|review| review.state == MergeRequestState::Open)
            })
            .collect();
        stage_reviews(core, owner, found, true, open_pass).await?;
    }
    core.store()
        .write(move |tx| {
            tx.prepare_cached(
                "DELETE FROM staged_changes WHERE (owner,origin,project_id)=(?1,?2,?3)",
            )?
            .execute(params![owner, origin, id])?;
            Ok(())
        })
        .await
}

/// Stages `found` under `owner`, each once, with the board tickets it names: for the closed
/// pass only those no open merge request named. `discovered` is false for one read only because
/// the reviewer keeps it. One in a state ReviewQ does not know is staged as stored, and for the
/// open pass only when it was stored open.
pub(super) async fn stage_reviews(
    core: &Core,
    owner: i64,
    found: Vec<MatchedReview>,
    discovered: bool,
    open_pass: bool,
) -> Result<(), Error> {
    if found.is_empty() {
        return Ok(());
    }
    let stored = found.iter().any(|found| found.review.is_none());
    let page = Value::Array(
        found
            .iter()
            .map(|found| match &found.review {
                Some(review) => review_json(review, &found.keys),
                None => json!({
                    "origin": found.identity.origin().as_str(),
                    "project_id": found.identity.project_id().as_str(),
                    "iid": found.identity.iid().as_str(),
                    "keys": keys(&found.keys),
                    "stored": true,
                }),
            })
            .collect(),
    )
    .to_string();
    core.store()
        .write(move |tx| {
            tx.prepare_cached(
                "INSERT INTO staged_reviews(owner,origin,project_id,iid,project_path,title,head_sha,
                   state,updated_at_ms,author_id,author_username,draft,discovered)
                 SELECT ?1,r.value->>'origin',r.value->>'project_id',r.value->>'iid',
                   r.value->>'path',r.value->>'title',r.value->>'head',r.value->>'state',
                   r.value->>'updated',r.value->>'author_id',r.value->>'author',r.value->>'draft',?3
                 FROM json_each(?2) r WHERE r.value->>'stored' IS NULL ON CONFLICT DO NOTHING",
            )?
            .execute(params![owner, page, discovered])?;
            if stored {
                tx.prepare_cached(
                    "INSERT INTO staged_reviews(owner,origin,project_id,iid,project_path,title,
                       head_sha,state,updated_at_ms,author_id,author_username,draft,discovered)
                     SELECT ?1,s.origin,s.project_id,s.iid,s.project_path,s.title,s.head_sha,
                       s.state,s.updated_at_ms,s.author_id,s.author_username,s.draft,?3
                     FROM json_each(?2) r CROSS JOIN reviews s ON (s.origin,s.project_id,s.iid)
                       =(r.value->>'origin',r.value->>'project_id',r.value->>'iid')
                     WHERE r.value->>'stored' AND (NOT ?4 OR s.state=?5)
                     ON CONFLICT DO NOTHING",
                )?
                .execute(params![
                    owner,
                    page,
                    discovered,
                    open_pass,
                    MergeRequestState::Open.as_str()
                ])?;
            }
            let needed = needed("i", open_pass);
            tx.prepare_cached(&format!(
                "INSERT INTO staged_links(owner,origin,project_id,iid,board_id,ticket_key,open_pass)
                 SELECT ?1,r.value->>'origin',r.value->>'project_id',r.value->>'iid',
                   i.board_id,i.ticket_key,?3
                 FROM json_each(?2) r CROSS JOIN json_each(r.value->'keys') k
                 CROSS JOIN staged_issues i ON (i.owner,i.ticket_key)=(?1,k.value)
                 CROSS JOIN staged_board_projects b ON (b.owner,b.board_id,b.origin,b.project_id)
                   =(?1,i.board_id,r.value->>'origin',r.value->>'project_id')
                 WHERE {needed} AND (r.value->>'stored' IS NULL OR EXISTS (
                   SELECT 1 FROM staged_reviews q WHERE (q.owner,q.origin,q.project_id,q.iid)
                     =(?1,r.value->>'origin',r.value->>'project_id',r.value->>'iid')))
                 ON CONFLICT DO UPDATE SET open_pass=max(open_pass,excluded.open_pass)"
            ))?
            .execute(params![owner, page, open_pass])?;
            Ok(())
        })
        .await
}

/// A review as a staged write reads it, with the tickets it names.
pub(super) fn review_json(review: &ReviewSource, named: &[TicketKey]) -> Value {
    json!({
        "origin": review.identity.origin().as_str(),
        "project_id": review.identity.project_id().as_str(),
        "iid": review.identity.iid().as_str(),
        "path": review.project_path,
        "title": review.title,
        "head": review.head_sha.as_str(),
        "state": review.state.as_str(),
        "updated": review.updated_at_ms,
        "author_id": author_id(review),
        "author": review.author.as_ref().map(|author| author.username.as_str()),
        "draft": review.draft,
        "keys": keys(named),
    })
}

/// The SQL condition that `key` names a ticket of a board of the project `?2`,`?3` staged under
/// `?1`: for the closed pass, one no open merge request named on that board.
pub(super) fn watched(key: &str, open_pass: bool) -> String {
    let needed = needed("i", open_pass);
    format!(
        "EXISTS (SELECT 1 FROM staged_issues i JOIN staged_board_projects b
           ON (b.owner,b.board_id,b.origin,b.project_id)=(i.owner,i.board_id,?2,?3)
         WHERE (i.owner,i.ticket_key)=(?1,{key}) AND {needed})"
    )
}

/// The SQL condition that the staged board ticket `issue` is one a pass looks for: any for the
/// open pass, and for the closed pass one no open merge request named.
pub(super) fn needed(issue: &str, open_pass: bool) -> String {
    if open_pass {
        return "true".to_owned();
    }
    format!(
        "NOT EXISTS (SELECT 1 FROM staged_links l
           WHERE (l.owner,l.board_id,l.ticket_key,l.open_pass)=(?1,{issue}.board_id,{issue}.ticket_key,1))"
    )
}

/// The origin and ID of `project`, as staged rows hold them.
pub(super) fn place(project: &ConfiguredProject) -> (String, String) {
    (
        project.origin.as_str().to_owned(),
        project.project_id.as_str().to_owned(),
    )
}

/// Stages each page of `list` as it is read: a row that is open and names a ticket of the
/// project's boards replaces what the list held of it before, and any other row removes that.
/// It answers the Git host's clock when it answered the first read, when it sent one.
async fn stage_list(
    core: &Core,
    listing: &dyn ReviewListing,
    owner: i64,
    project: &ConfiguredProject,
    path: &str,
    list: ReviewList,
) -> Result<Option<i64>, Error> {
    let number = i64::from(list == ReviewList::Merging);
    let (origin, id) = place(project);
    let mut seek = UpdateSeek::new(None);
    let mut first_answer = None;
    loop {
        let page = listing
            .review_page(project.clone(), path.to_owned(), list, seek)
            .await?;
        seek = page.next;
        first_answer.get_or_insert(page.answered_at_ms);
        let stored = page
            .rows
            .iter()
            .any(|row| matches!(row.listed, Listed::UnknownState));
        let rows =
            Value::Array(page.rows.iter().map(|row| listed_json(row, path)).collect()).to_string();
        let (origin, id) = (origin.clone(), id.clone());
        core.store()
            .write(move |tx| stage_listed(tx, owner, &origin, &id, (number, stored), &rows))
            .await?;
        if !page.more {
            return Ok(first_answer.flatten());
        }
    }
}

/// One listed row as [`stage_listed`] reads it: whether it is open, the tickets it names, and
/// its facts, with no head commit for one listed without it. One in a state ReviewQ does not
/// know is `stored`: it is open if its stored row is, with that row's facts.
fn listed_json(row: &ListedReview, path: &str) -> Value {
    match &row.listed {
        Listed::Review(review) if review.state == MergeRequestState::Open => {
            let mut value = review_json(review, &row.keys);
            value["open"] = Value::Bool(true);
            value
        }
        Listed::HeadMissing(MergeRequestState::Open) => json!({
            "iid": row.iid.as_str(),
            "open": true,
            "keys": keys(&row.keys),
            "path": path,
            "title": "",
            "head": null,
            "updated": 0,
            "draft": false,
        }),
        // One in a state ReviewQ does not know is as last stored.
        Listed::UnknownState => json!({
            "iid": row.iid.as_str(),
            "open": false,
            "stored": true,
            "keys": keys(&row.keys),
        }),
        _ => json!({ "iid": row.iid.as_str(), "open": false }),
    }
}

fn stage_listed(
    db: &Connection,
    owner: i64,
    origin: &str,
    project: &str,
    (list, stored): (i64, bool),
    rows: &str,
) -> Result<(), Error> {
    let args = params![owner, origin, project, list, rows];
    db.prepare_cached(
        "DELETE FROM staged_listed WHERE (owner,origin,project_id,list)=(?1,?2,?3,?4)
         AND iid IN (SELECT value->>'iid' FROM json_each(?5))",
    )?
    .execute(args)?;
    let watched = watched("k.value", true);
    db.prepare_cached(&format!(
        "INSERT INTO staged_listed(owner,origin,project_id,iid,list,project_path,title,head_sha,
           updated_at_ms,author_id,author_username,draft)
         SELECT ?1,?2,?3,r.value->>'iid',?4,r.value->>'path',r.value->>'title',r.value->>'head',
           r.value->>'updated',r.value->>'author_id',r.value->>'author',r.value->>'draft'
         FROM json_each(?5) r WHERE r.value->>'open' AND EXISTS (
           SELECT 1 FROM json_each(r.value->'keys') k WHERE {watched})
         ON CONFLICT DO NOTHING"
    ))?
    .execute(args)?;
    if stored {
        db.prepare_cached(&format!(
        "INSERT INTO staged_listed(owner,origin,project_id,iid,list,project_path,title,head_sha,
           updated_at_ms,author_id,author_username,draft)
         SELECT ?1,?2,?3,s.iid,?4,s.project_path,s.title,s.head_sha,s.updated_at_ms,s.author_id,
           s.author_username,s.draft
         FROM json_each(?5) r CROSS JOIN reviews s
           ON (s.origin,s.project_id,s.iid)=(?2,?3,r.value->>'iid')
         WHERE r.value->>'stored' AND s.state=?6 AND EXISTS (
           SELECT 1 FROM json_each(r.value->'keys') k WHERE {watched})
         ON CONFLICT DO NOTHING"
    ))?
        .execute(params![
            owner,
            origin,
            project,
            list,
            rows,
            MergeRequestState::Open.as_str()
        ])?;
    }
    db.prepare_cached(
        "INSERT INTO staged_listed_links(owner,origin,project_id,iid,list,board_id,ticket_key)
         SELECT ?1,?2,?3,r.value->>'iid',?4,i.board_id,i.ticket_key
         FROM json_each(?5) r CROSS JOIN json_each(r.value->'keys') k
         CROSS JOIN staged_issues i ON (i.owner,i.ticket_key)=(?1,k.value)
         CROSS JOIN staged_board_projects b
           ON (b.owner,b.board_id,b.origin,b.project_id)=(?1,i.board_id,?2,?3)
         WHERE EXISTS (SELECT 1 FROM staged_listed l
           WHERE (l.owner,l.origin,l.project_id,l.iid,l.list)=(?1,?2,?3,r.value->>'iid',?4))
         ON CONFLICT DO NOTHING",
    )?
    .execute(args)?;
    Ok(())
}

/// Reads on its own each staged row the lists held without a head commit, a page at a time.
/// One no longer open, or gone, has left the open lists: the read of what changed holds it. One
/// in a state ReviewQ does not know takes its stored row when that row is open.
async fn fill_heads(
    core: &Core,
    listing: &dyn ReviewListing,
    owner: i64,
    project: &ConfiguredProject,
) -> Result<(), Error> {
    let (origin, id) = place(project);
    loop {
        let (origin, id) = (origin.clone(), id.clone());
        let missing = core
            .store()
            .read(move |db| headless(db, owner, &origin, &id))
            .await?;
        if missing.is_empty() {
            return Ok(());
        }
        let reads: Vec<_> = missing
            .iter()
            .map(|iid| {
                listing.review(MrIdentity::new(
                    project.origin.clone(),
                    project.project_id.clone(),
                    iid.clone(),
                ))
            })
            .collect();
        let mut reads = stream::iter(reads)
            .buffered(AT_ONCE)
            .zip(stream::iter(&missing));
        let mut found = Vec::new();
        let mut stored = Vec::new();
        while let Some((read, iid)) = reads.next().await {
            match read {
                Ok(Some(review)) if review.state == MergeRequestState::Open => {
                    found.push(review_json(&review, &[]));
                }
                Ok(None) => stored.push(iid.as_str()),
                Ok(Some(_)) | Err(Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        let found = Value::Array(found).to_string();
        let stored = (!stored.is_empty())
            .then(|| serde_json::to_string(&stored))
            .transpose()
            .map_err(|_| Error::Internal)?;
        let gone = serde_json::to_string(
            &missing
                .iter()
                .map(MergeRequestIid::as_str)
                .collect::<Vec<_>>(),
        )
        .map_err(|_| Error::Internal)?;
        let (origin, id) = place(project);
        core.store()
            .write(move |tx| {
                tx.prepare_cached(
                    "UPDATE staged_listed SET project_path=j.value->>'path',title=j.value->>'title',
                       head_sha=j.value->>'head',updated_at_ms=j.value->>'updated',
                       author_id=j.value->>'author_id',author_username=j.value->>'author',
                       draft=j.value->>'draft'
                     FROM json_each(?4) j
                     WHERE (staged_listed.owner,staged_listed.origin,staged_listed.project_id)=(?1,?2,?3)
                       AND staged_listed.iid=j.value->>'iid' AND staged_listed.head_sha IS NULL",
                )?
                .execute(params![owner, origin, id, found])?;
                if let Some(stored) = &stored {
                    tx.prepare_cached(
                        "UPDATE staged_listed SET project_path=s.project_path,title=s.title,
                           head_sha=s.head_sha,updated_at_ms=s.updated_at_ms,
                           author_id=s.author_id,author_username=s.author_username,draft=s.draft
                         FROM json_each(?4) j CROSS JOIN reviews s
                           ON (s.origin,s.project_id,s.iid)=(?2,?3,j.value)
                         WHERE (staged_listed.owner,staged_listed.origin,staged_listed.project_id)
                           =(?1,?2,?3) AND staged_listed.iid=j.value
                           AND staged_listed.head_sha IS NULL AND s.state=?5",
                    )?
                    .execute(params![
                        owner,
                        origin,
                        id,
                        stored,
                        MergeRequestState::Open.as_str()
                    ])?;
                }
                tx.prepare_cached(
                    "DELETE FROM staged_listed WHERE (owner,origin,project_id)=(?1,?2,?3)
                     AND head_sha IS NULL AND iid IN (SELECT value FROM json_each(?4))",
                )?
                .execute(params![owner, origin, id, gone])?;
                Ok::<_, Error>(())
            })
            .await?;
    }
}

/// Up to a page of the IIDs staged for `project` with no head commit.
fn headless(
    db: &Connection,
    owner: i64,
    origin: &str,
    project: &str,
) -> Result<Vec<MergeRequestIid>, Error> {
    let mut query = db.prepare_cached(
        "SELECT DISTINCT iid FROM staged_listed
         WHERE (owner,origin,project_id)=(?1,?2,?3) AND head_sha IS NULL ORDER BY iid LIMIT ?4",
    )?;
    let mut rows = query.query(params![owner, origin, project, BATCH])?;
    let mut missing = Vec::new();
    while let Some(row) = rows.next()? {
        missing.push(parse(text(row, 0)?)?);
    }
    Ok(missing)
}

/// Moves the open pass's finds for the project into the staged reviews: every row of the open
/// list, and a row of the list being merged that the open list does not hold, as one that began
/// to merge between the two reads is in both. Each is open. Of what changed, those the lists
/// held are forgotten.
fn settle(db: &Connection, owner: i64, origin: &str, project: &str) -> Result<(), Error> {
    let args = params![owner, origin, project, MergeRequestState::Open.as_str()];
    let kept = "(s.list=0 OR NOT EXISTS (SELECT 1 FROM staged_listed o
        WHERE (o.owner,o.origin,o.project_id,o.iid,o.list)=(s.owner,s.origin,s.project_id,s.iid,0)))";
    db.prepare_cached(&format!(
        "INSERT INTO staged_reviews(owner,origin,project_id,iid,project_path,title,head_sha,state,
           updated_at_ms,author_id,author_username,draft,discovered)
         SELECT owner,origin,project_id,iid,project_path,title,head_sha,?4,updated_at_ms,
           author_id,author_username,draft,1
         FROM staged_listed s WHERE (s.owner,s.origin,s.project_id)=(?1,?2,?3) AND {kept}
         ON CONFLICT DO NOTHING"
    ))?
    .execute(args)?;
    db.prepare_cached(&format!(
        "INSERT INTO staged_links(owner,origin,project_id,iid,board_id,ticket_key,open_pass)
         SELECT owner,origin,project_id,iid,board_id,ticket_key,1
         FROM staged_listed_links s WHERE (s.owner,s.origin,s.project_id)=(?1,?2,?3) AND {kept}
         ON CONFLICT DO UPDATE SET open_pass=1"
    ))?
    .execute(params![owner, origin, project])?;
    db.prepare_cached(
        "DELETE FROM staged_changes WHERE (owner,origin,project_id)=(?1,?2,?3)
         AND iid IN (SELECT iid FROM staged_listed WHERE (owner,origin,project_id)=(?1,?2,?3))",
    )?
    .execute(params![owner, origin, project])?;
    db.prepare_cached("DELETE FROM staged_listed WHERE (owner,origin,project_id)=(?1,?2,?3)")?
        .execute(params![owner, origin, project])?;
    Ok(())
}

/// Up to a page of the merge requests noted for `project`, after the IID `after`, as candidates
/// with the watched tickets each names.
fn noted(
    db: &Connection,
    owner: i64,
    origin: &str,
    project: &str,
    after: &str,
) -> Result<Vec<HistoryCandidate>, Error> {
    let mut query = db.prepare_cached(
        "SELECT iid,keys,updated_at_ms FROM staged_changes
         WHERE (owner,origin,project_id)=(?1,?2,?3) AND iid>?4 ORDER BY iid LIMIT ?5",
    )?;
    let mut rows = query.query(params![owner, origin, project, after, BATCH])?;
    let mut batch = Vec::new();
    while let Some(row) = rows.next()? {
        let named: Vec<String> =
            serde_json::from_str(text(row, 1)?).map_err(|_| Error::Internal)?;
        batch.push(HistoryCandidate {
            iid: parse(text(row, 0)?)?,
            keys: named
                .iter()
                .map(|key| parse(key))
                .collect::<Result<_, _>>()?,
            updated_at_ms: row.get(2)?,
        });
    }
    Ok(batch)
}

fn keys(named: &[TicketKey]) -> Vec<&str> {
    named.iter().map(TicketKey::as_str).collect()
}
