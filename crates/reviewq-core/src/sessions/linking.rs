//! Registering and linking a proven agent session as its run's lead, and the checks that a
//! lead is the one its run names and that an actor may reach it.

use std::os::unix::ffi::OsStrExt;

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, ReviewId, RunId, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::actor::{Actor, ActorScope};
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::{AgentBinding, AgentIdentity, SessionTarget};
use crate::providers::agents::provider::SessionProof;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue;
use crate::queue::resolve::{ReviewResolution, resolve_review};
use crate::rows::parse;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::session_state::{
    HostActivity, MetadataUpdate, SessionMetadata, activity_columns, record_metadata,
    record_session_state, session_facts,
};
use crate::sessions::{LeadStore, NativeLink};
use crate::{Core, Error};

/// The provider-verified review and lead to register in one transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisterLead {
    pub expected_settings: Revision,
    pub review: ReviewSource,
    pub provider: HostProvider,
    pub profile: AbsolutePath,
    pub native_id: AgentSessionId,
    pub session_key: SessionKey,
    pub cwd: AbsolutePath,
    pub native_source: Option<AbsolutePath>,
    pub activity: Option<HostActivity>,
    pub metadata: SessionMetadata,
}

/// The stored review `actor` may register a lead on, in a configured project, with the
/// settings revision it was read under.
pub async fn authorize_registration(
    core: &Core,
    actor: Actor,
    review: ReviewId,
) -> Result<(Revision, ReviewSource), Error> {
    let (revision, source) = core
        .queue()
        .authorized_source(actor.clone(), review)
        .await?
        .value;
    let mr = &source.identity;
    let workspace = core.settings().workspace(actor).await?.value;
    if revision != workspace.revision {
        return Err(Error::StaleRevision);
    }
    if !workspace
        .projects
        .iter()
        .any(|project| project.origin == *mr.origin() && project.project_id == mr.project_id())
    {
        return Err(Error::NotFound);
    }
    Ok((revision, source))
}

/// One binding operation for operator selection and host-issued terminal links.
pub async fn register_proven(
    store: &(impl LeadStore + ?Sized),
    proof: SessionProof,
    review: ReviewSource,
    expected_settings: Revision,
) -> Result<Snapshot<LeadTarget>, Error> {
    let identity = proof.binding.identity();
    let session_key = identity
        .provider()
        .session_key(identity.native_id())
        .map_err(|_| Error::InvalidRequest)?;
    store
        .register_lead(
            Actor::agent_session(identity.clone()),
            RegisterLead {
                expected_settings,
                review,
                provider: identity.provider(),
                profile: identity.profile().clone(),
                native_id: identity.native_id().clone(),
                session_key,
                cwd: proof.binding.cwd().clone(),
                native_source: proof.source,
                activity: proof.activity,
                metadata: proof.metadata,
            },
        )
        .await
}

/// Links either provider using its independently verified native identity, to the review the
/// app already holds for `target` when it holds exactly one, otherwise to what the source
/// resolves.
pub async fn link_proven(
    core: &Core,
    source: &dyn ReviewListing,
    proof: SessionProof,
    target: String,
) -> Result<NativeLink, Error> {
    let workspace = core
        .settings()
        .workspace(Actor::local_operator())
        .await?
        .value;
    let review = match resolve_review(core, source, workspace.projects, target).await? {
        ReviewResolution::Found(review) => review,
        ReviewResolution::Ambiguous(urls) => return Ok(NativeLink::Ambiguous(urls)),
    };
    register_proven(core, proof, review, workspace.revision)
        .await
        .map(NativeLink::Linked)
}

pub(crate) fn register(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    input: RegisterLead,
) -> Result<Snapshot<LeadTarget>, Error> {
    if crate::settings::revision(tx)? != input.expected_settings {
        return Err(Error::StaleRevision);
    }
    let identity = AgentIdentity::new(input.provider, input.profile, input.native_id);
    let binding = AgentBinding::new(identity, input.cwd);
    match actor.scope() {
        ActorScope::LocalOperator => {}
        ActorScope::Agent => {
            if !queue::configured(tx, &input.review.identity)? {
                return Err(Error::NotFound);
            }
        }
        ActorScope::AgentSession(native) => {
            if native != binding.identity() || !queue::configured(tx, &input.review.identity)? {
                return Err(Error::Forbidden);
            }
        }
    }

    let native = binding.identity();
    let metadata_update = match native.provider() {
        HostProvider::Codex => MetadataUpdate::Full,
        HostProvider::Claude => MetadataUpdate::Partial,
    };
    if let Some(target) = lead_for_agent_session(tx, native)? {
        if target.binding() != &binding
            || queue::identity(tx, target.review_id())? != input.review.identity
        {
            return Err(Error::Conflict);
        }
        if let Some(source) = &input.native_source {
            tx.execute(
                "UPDATE sessions SET source_path=?2 WHERE session_key=?1 AND source_path IS NOT ?2",
                params![target.session_key().as_str(), bytes(source)],
            )?;
        }
        let metadata_changed = record_metadata(
            tx,
            target.session_key().as_str(),
            &input.metadata,
            metadata_update,
        )?;
        if metadata_changed {
            crate::events::record(
                tx,
                &[
                    ResourceKey::Queue,
                    ResourceKey::Run(Some(target.run_id().clone())),
                ],
            )?;
        }
        if let Some(activity) = input.activity {
            let (phase, questions) = activity_columns(Some(activity));
            if record_session_state(tx, target.session_key().as_str(), phase, questions)? {
                queue::advance(tx)?;
                crate::events::record(
                    tx,
                    &[
                        ResourceKey::Queue,
                        ResourceKey::Run(Some(target.run_id().clone())),
                    ],
                )?;
            }
        }
        return snapshot(tx, target);
    }

    let session_key_used = tx
        .query_row(
            "SELECT 1 FROM sessions WHERE session_key=?1",
            [input.session_key.as_str()],
            row_exists,
        )
        .optional()?
        .is_some();
    if session_key_used {
        return Err(Error::Conflict);
    }

    let (review_id, _) = queue::save_review(tx, &input.review, false)?;
    let run_id: RunId = parse(&Uuid::new_v4().to_string())?;
    tx.execute(
        "INSERT INTO runs(run_id, review_id, lead_session_key, started_at_ms) VALUES (?1, ?2, ?3, ?4)",
        params![run_id.as_str(), review_id.as_str(), input.session_key.as_str(), unix_millis().ok_or(Error::Internal)?],
    )?;
    let (phase, questions) = activity_columns(input.activity);
    let facts = session_facts(native.provider());
    tx.execute(
        "INSERT INTO sessions(session_key, run_id, provider, agent_home, agent_id, cwd, source_path, state, questions_pending,
           delivery, reports_presence, run_activity_holds_messages)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            input.session_key.as_str(),
            run_id.as_str(),
            native.provider().as_str(),
            bytes(native.profile()),
            native.native_id().as_str(),
            bytes(binding.cwd()),
            input.native_source.as_ref().map(bytes), phase, questions,
            facts.delivery, facts.reports_presence, facts.run_activity_holds_messages
        ],
    )?;
    record_metadata(
        tx,
        input.session_key.as_str(),
        &input.metadata,
        metadata_update,
    )?;
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Review(Some(review_id.clone())),
            ResourceKey::Run(Some(run_id.clone())),
            ResourceKey::Session(Some(input.session_key.clone())),
        ],
    )?;
    let target = LeadTarget::new(
        SessionTarget::new(review_id, run_id, input.session_key),
        binding,
    );
    snapshot(tx, target)
}

pub(in crate::sessions) fn lead_for_agent_session(
    tx: &Connection,
    identity: &AgentIdentity,
) -> Result<Option<LeadTarget>, Error> {
    let existing = tx.query_row(
        "SELECT run_id,parent_session_key FROM sessions WHERE provider=?1 AND agent_home=?2 AND agent_id=?3",
        params![identity.provider().as_str(), bytes(identity.profile()), identity.native_id().as_str()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
    ).optional()?;
    let Some((run, parent)) = existing else {
        return Ok(None);
    };
    if parent.is_some() {
        return Err(Error::Conflict);
    }
    let target = queue::lead_for_run(tx, &parse(&run)?)?.ok_or(Error::Conflict)?;
    Ok(Some(target))
}

pub(in crate::sessions) fn bytes(path: &reviewq_utils::fs::AbsolutePath) -> &[u8] {
    path.as_path().as_os_str().as_bytes()
}

fn row_exists(_: &rusqlite::Row<'_>) -> rusqlite::Result<()> {
    Ok(())
}

pub(in crate::sessions) fn allow_target(
    connection: &Connection,
    actor: &Actor,
    target: &LeadTarget,
) -> Result<(), Error> {
    let access = queue::scope(connection, actor)?;
    let source = queue::identity(connection, target.review_id())?;
    queue::allow_review(connection, access, target.review_id(), &source)?;
    if let ActorScope::AgentSession(identity) = actor.scope()
        && identity != target.binding().identity()
    {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub(crate) fn ensure_lead(db: &Connection, lead: &LeadTarget) -> Result<(), Error> {
    let native = lead.binding().identity();
    if native.provider() != HostProvider::Claude
        || queue::lead_for_run(db, lead.run_id())?.as_ref() != Some(lead)
    {
        return Err(Error::NotFound);
    }
    allow_target(db, &Actor::agent_session(native.clone()), lead)
}
