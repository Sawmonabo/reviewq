//! Finding a stored review: by merge request, by a link the last refresh read, by session, and
//! the lead a selection names.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReviewId, RunId, SessionKey};
use rusqlite::{Connection, OptionalExtension, params};

use super::management::{self, ManagementFilter, ManagementReviews, ManagementRuns};
use super::overview::lead_for_run;
use super::refresh::read_sync;
use super::reviews::{allow_review, find_review_id, scope};
use super::{check_limit, identity, source};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::hosts::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::MergeRequestAddress;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::rows::{parse, text};
use crate::settings;

/// One scoped review and its requested or default registered lead.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedLead {
    review_id: ReviewId,
    lead: Option<LeadTarget>,
}

impl SelectedLead {
    pub fn new(review_id: ReviewId, lead: Option<LeadTarget>) -> Result<Self, Error> {
        if lead
            .as_ref()
            .is_some_and(|target| target.review_id() != &review_id)
        {
            return Err(Error::NotFound);
        }
        Ok(Self { review_id, lead })
    }

    pub fn review_id(&self) -> &ReviewId {
        &self.review_id
    }

    pub fn lead(&self) -> Option<&LeadTarget> {
        self.lead.as_ref()
    }
}

/// Direct lookup used by review bookmarks and the selected-run browser path.
pub trait ReviewLookup: Send + Sync {
    fn review_by_mr(&self, actor: Actor, mr: MrIdentity) -> BoxFuture<'_, Result<ReviewId, Error>>;

    /// The stored review at `address` when the store can vouch that its path is the one
    /// GitLab gave at the last refresh: the last refresh under the current settings
    /// succeeded, the review is the only stored row with that origin, path and IID, and it
    /// is open and discovered in a configured project. `None` otherwise, so the caller asks
    /// the source.
    fn known_review(
        &self,
        address: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<Option<ReviewSource>, Error>>;

    fn authorized_source(
        &self,
        actor: Actor,
        review: ReviewId,
    ) -> BoxFuture<'_, Result<Snapshot<(Revision, ReviewSource)>, Error>>;

    fn registered_session(
        &self,
        actor: Actor,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Option<SessionTarget>, Error>>;

    fn run_for_session(
        &self,
        actor: Actor,
        review: ReviewId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<RunId, Error>>;

    /// A page of the reviews `filter` selects. A non-empty `search` also requires the text the
    /// dashboard's queue search matches, or the title of a finding a published version of one
    /// of the review's runs showed; it is at most 200 characters.
    fn management_reviews(
        &self,
        actor: Actor,
        filter: ManagementFilter,
        search: String,
        offset: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ManagementReviews>, Error>>;

    fn management_runs(
        &self,
        actor: Actor,
        review: ReviewId,
        offset: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ManagementRuns>, Error>>;

    /// An explicit missing or foreign run always returns scoped not-found.
    fn resolve_selection(
        &self,
        actor: Actor,
        review_id: ReviewId,
        run_id: Option<RunId>,
    ) -> BoxFuture<'_, Result<Snapshot<SelectedLead>, Error>>;
}

impl ReviewLookup for Core {
    fn management_reviews(
        &self,
        actor: Actor,
        filter: ManagementFilter,
        search: String,
        offset: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ManagementReviews>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |tx| {
                    let page = management::reviews(tx, actor, filter, search, offset, limit)?;
                    snapshot(tx, page)
                })
                .await
        })
    }

    fn management_runs(
        &self,
        actor: Actor,
        review: ReviewId,
        offset: u32,
        limit: u16,
    ) -> BoxFuture<'_, Result<Snapshot<ManagementRuns>, Error>> {
        Box::pin(async move {
            check_limit(limit)?;
            self.store()
                .read(move |tx| snapshot(tx, management::runs(tx, actor, review, offset, limit)?))
                .await
        })
    }

    fn review_by_mr(&self, actor: Actor, mr: MrIdentity) -> BoxFuture<'_, Result<ReviewId, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |connection| {
                    let access = scope(connection, &actor)?;
                    let id = find_review_id(connection, &mr)?.ok_or(Error::NotFound)?;
                    allow_review(connection, access, &id, &mr)?;
                    Ok(id)
                })
                .await
        })
    }

    fn known_review(
        &self,
        address: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<Option<ReviewSource>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| known_review(db, &address))
                .await
        })
    }

    fn authorized_source(
        &self,
        actor: Actor,
        review: ReviewId,
    ) -> BoxFuture<'_, Result<Snapshot<(Revision, ReviewSource)>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    let source = source(db, &review)?;
                    allow_review(db, scope(db, &actor)?, &review, &source.identity)?;
                    snapshot(db, (settings::revision(db)?, source))
                })
                .await
        })
    }

    fn registered_session(
        &self,
        actor: Actor,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Option<SessionTarget>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    let binding = db
                        .prepare_cached(
                            "SELECT r.review_id, r.run_id FROM sessions s JOIN runs r USING(run_id)
                     WHERE s.session_key=?1",
                        )?
                        .query_row([session.as_str()], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })
                        .optional()?;
                    let Some((review, run)) = binding else {
                        return Ok(None);
                    };
                    let review = parse(&review)?;
                    let mr = identity(db, &review)?;
                    allow_review(db, scope(db, &actor)?, &review, &mr)?;
                    Ok(Some(SessionTarget::new(review, parse(&run)?, session)))
                })
                .await
        })
    }

    fn run_for_session(
        &self,
        actor: Actor,
        review: ReviewId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<RunId, Error>> {
        Box::pin(async move {
            self.store().read(move |connection| {
                let access = scope(connection, &actor)?;
                let mr = identity(connection, &review)?;
                allow_review(connection, access, &review, &mr)?;
                let id = connection.query_row(
                    "SELECT r.run_id FROM runs r JOIN sessions s USING(run_id) WHERE r.review_id=?1 AND s.session_key=?2",
                    params![review.as_str(), session.as_str()],
                    |row| row.get::<_, String>(0),
                ).optional()?.ok_or(Error::NotFound)?;
                parse(&id)
            }).await
        })
    }

    fn resolve_selection(
        &self,
        actor: Actor,
        review_id: ReviewId,
        run_id: Option<RunId>,
    ) -> BoxFuture<'_, Result<Snapshot<SelectedLead>, Error>> {
        Box::pin(async move {
            self.store().read(move |tx| {
                let access = scope(tx, &actor)?;
                let identity = identity(tx, &review_id)?;
                allow_review(tx, access, &review_id, &identity)?;
                let chosen = match run_id {
                    Some(id) => {
                        let lead = lead_for_run(tx, &id)?.ok_or(Error::NotFound)?;
                        if lead.review_id() != &review_id {
                            return Err(Error::NotFound);
                        }
                        Some(lead)
                    }
                    None => {
                        let latest = tx.query_row(
                            "SELECT run_id FROM runs WHERE review_id=?1 ORDER BY started_at_ms DESC, run_id DESC LIMIT 1",
                            [review_id.as_str()], |row| row.get::<_, String>(0),
                        ).optional()?;
                        latest.map(|id| lead_for_run(tx, &parse(&id)?)).transpose()?.flatten()
                    }
                };
                snapshot(tx, SelectedLead::new(review_id, chosen)?)
            }).await
        })
    }
}

fn known_review(
    db: &Connection,
    address: &MergeRequestAddress,
) -> Result<Option<ReviewSource>, Error> {
    let sync = read_sync(db, settings::revision(db)?)?;
    if sync.last_success_at_ms.is_none() || sync.error.is_some() {
        return Ok(None);
    }
    let mut statement = db.prepare_cached(
        "SELECT r.review_id, r.state='open'
           AND EXISTS(SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
           AND EXISTS(SELECT 1 FROM settings_projects q WHERE (q.origin,q.project_id)=(r.origin,r.project_id))
         FROM reviews r WHERE r.origin=?1 AND r.project_path=?2 AND r.iid=?3 LIMIT 2",
    )?;
    let mut rows = statement.query(params![
        address.origin.as_str(),
        address.project_path,
        address.iid.as_sqlite_integer()
    ])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        found.push((text(row, 0)?.to_owned(), row.get::<_, bool>(1)?));
    }
    match found.as_slice() {
        [(id, true)] => source(db, &parse(id)?).map(Some),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use crate::Error;
    use crate::providers::git_hosting::GitHostingOrigin;
    use crate::providers::git_hosting::provider::MergeRequestAddress;
    use crate::queue::ReviewLookup;
    use reviewq_utils::fs::AbsolutePath;

    use crate::Core;

    /// A link uses a stored review only when its path is the one the last successful refresh
    /// read: open, discovered, in a configured project, and the only row at that path and IID.
    #[test]
    fn known_review_needs_a_current_unique_row() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let temp = tempfile::tempdir().unwrap();
            std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = AbsolutePath::from_canonical(temp.path().join("known.sqlite3")).unwrap();
            let store = Core::open(crate::Options {
                database: path,
                cursor_key: [0; 32],
            }).await.unwrap();
            store
                .store()
                .write(|tx| {
                    tx.execute_batch(
                        "INSERT INTO settings_projects VALUES('https://git.example',1);
                         INSERT INTO queue_refresh_attempts(id,settings_revision,state,started_at_ms,finished_at_ms,total_rows)
                           SELECT 1,revision,'succeeded',0,0,0 FROM settings_revision;
                         INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,state,updated_at_ms)
                           VALUES('current','https://git.example',1,7,'billing/api','Retries',printf('%040d',0),'open',0),
                                 ('foreign','https://git.example',2,7,'billing/old','Old',printf('%040d',0),'open',0),
                                 ('merged','https://git.example',1,6,'billing/api','Merged',printf('%040d',0),'merged',0),
                                 ('tracked','https://git.example',1,5,'billing/api','Tracked',printf('%040d',0),'open',0),
                                 ('renamed','https://git.example',1,8,'billing/api','Renamed',printf('%040d',0),'open',0),
                                 ('reused','https://git.example',3,8,'billing/api','Reused',printf('%040d',0),'open',0);
                         INSERT INTO review_discoveries VALUES('current'),('foreign'),('merged'),('renamed');
                         INSERT INTO review_tracking VALUES('tracked');",
                    )?;
                    Ok::<_, Error>(())
                })
                .await
                .unwrap();
            let known = async |path: &str, iid: &str| {
                let address = MergeRequestAddress {
                    origin: GitHostingOrigin::from_canonical("https://git.example").unwrap(),
                    project_path: path.into(),
                    iid: iid.parse().unwrap(),
                };
                let found = store.known_review(address).await.unwrap();
                found.map(|review| review.identity.iid().get())
            };
            assert_eq!(known("billing/api", "7").await, Some(7));
            assert_eq!(known("billing/old", "7").await, None);
            assert_eq!(known("billing/api", "6").await, None);
            assert_eq!(known("billing/api", "5").await, None);
            assert_eq!(known("billing/api", "8").await, None);
            store
                .store()
                .write(|tx| {
                    tx
                        .execute(
                            "INSERT INTO queue_refresh_attempts(id,settings_revision,state,started_at_ms,finished_at_ms,error)
                             SELECT 2,revision,'failed',0,0,'unavailable' FROM settings_revision",
                            [],
                        )?;
                    Ok::<_, Error>(())
                })
                .await
                .unwrap();
            assert_eq!(known("billing/api", "7").await, None);
            store.close().await.unwrap();
        });
    }
}
