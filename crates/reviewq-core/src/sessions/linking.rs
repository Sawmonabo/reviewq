//! Registering and linking a proven agent session as its run's lead, and the checks that a
//! lead is the one its run names and that an actor may reach it.

use std::os::unix::ffi::OsStrExt;

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, ReviewId, RunId, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::actor::{Actor, ActorScope};
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::capabilities::Metadata;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::identity::{AgentBinding, AgentIdentity, LeadTarget, SessionTarget};
use crate::providers::agents::provider::SessionProof;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue;
use crate::queue::RunSummary;
use crate::queue::resolve::{ReviewResolution, resolve_review};
use crate::rows::{parse, parsed, path, text};
use crate::sessions::Sessions;
use crate::sessions::session_state::{
    SessionActivity, SessionFacts, SessionMetadata, activity_columns, record_metadata,
    record_session_state,
};
use crate::{Core, Error};

/// The provider-verified review and lead to register in one transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisterLead {
    pub expected_settings: Revision,
    pub review: ReviewSource,
    pub provider: ProviderId,
    pub agent_home: AbsolutePath,
    pub agent_session_id: AgentSessionId,
    pub session_key: SessionKey,
    pub cwd: AbsolutePath,
    pub source_path: Option<AbsolutePath>,
    pub activity: Option<SessionActivity>,
    pub metadata: SessionMetadata,
    /// How much of `metadata` the session's agent tells, as its capabilities declare.
    pub metadata_told: Metadata,
    /// What the session's row keeps of its agent's registration.
    pub(crate) facts: SessionFacts,
}

/// The session a host hook names: the stop gate and the read-back after compaction. A hook
/// always speaks for the session's own agent, never for a subagent, so only a run's lead
/// session gets a block or a read-back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HookSession {
    /// A hook that names the ReviewQ session key of the linked conversation.
    Linked(SessionKey),
    /// A hook that names the agent's own session it ran for.
    Thread(ProviderId, AgentSessionId),
}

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

/// A lead registered from the browser, with the checkout of its review's repository when the
/// settings name one.
pub struct Registration {
    pub lead: LeadTarget,
    pub checkout: Option<String>,
}

/// What an actor may read.
pub(crate) enum ReadScope {
    /// The local operator: a retained review, or a discovered one in a configured project.
    Local,
    /// The agent tools: every configured project, never a retained review of one that is not.
    Agent,
    Review(ReviewId),
}

impl Sessions<'_> {
    /// Registers the session `agent_session` of `provider` as a lead of `review` from the
    /// browser: the review is in the actor's reach under the settings in use, and the agent,
    /// set up here, proves the session. An agent that must trust ReviewQ's hooks is then asked
    /// to, and what it answers does not change the registration.
    pub async fn register(
        &self,
        actor: Actor,
        review: ReviewId,
        provider: ProviderId,
        agent_session: AgentSessionId,
    ) -> Result<Snapshot<Registration>, Error> {
        let (revision, review) = authorize_registration(self.core, actor, review).await?;
        let source = self.core.settings().connections().await?;
        if source.revision != revision {
            return Err(Error::StaleRevision);
        }
        let checkout = source
            .scope
            .repositories
            .iter()
            .find(|repository| repository.project == *review.identity.project_id())
            .and_then(|repository| repository.checkout.as_ref())
            .map(|checkout| checkout.root.as_path().to_string_lossy().into_owned());
        let agent = &self.core.providers()?.agents().get(&provider)?.provider;
        if !agent.present() {
            return Err(Error::Unavailable);
        }
        let proof = agent.sessions().prove(agent_session.clone()).await?;
        if proof.binding.identity().provider() != &provider
            || proof.binding.identity().agent_session_id() != &agent_session
        {
            return Err(Error::Conflict);
        }
        let registered = register_proven(self.core, proof, review, revision).await?;
        if let Some(trust) = agent.hook_trust() {
            let _ = trust.approve_hooks().await;
        }
        Ok(Snapshot {
            value: Registration {
                lead: registered.value,
                checkout,
            },
            cursor: registered.cursor,
        })
    }

    /// Registers a proven lead, or returns the existing lead for an identical registration.
    pub(crate) async fn register_lead(
        &self,
        actor: Actor,
        input: RegisterLead,
    ) -> Result<Snapshot<LeadTarget>, Error> {
        self.core
            .store()
            .write(move |tx| register(tx, actor, input))
            .await
    }

    /// Rechecks actor scope and confirms the exact run/session is its lead.
    pub(in crate::sessions) async fn lookup_lead(
        &self,
        actor: Actor,
        run_id: RunId,
        session_key: SessionKey,
    ) -> Result<Snapshot<LeadTarget>, Error> {
        self.core
            .store()
            .read(move |tx| {
                let target = lead_for_run(tx, &run_id)?.ok_or(Error::NotFound)?;
                if target.session_key() != &session_key {
                    return Err(Error::NotFound);
                }
                allow_target(tx, &actor, &target)?;
                snapshot(tx, target)
            })
            .await
    }

    /// The lead registered for the agent session `binding` names, when its folder matches too.
    pub async fn lead(&self, binding: AgentBinding) -> Result<Snapshot<Option<LeadTarget>>, Error> {
        self.core
            .store()
            .read(move |tx| {
                let target = lead_for_agent_session(tx, binding.identity())?;
                if let Some(target) = &target {
                    if target.binding() != &binding {
                        return Err(Error::Forbidden);
                    }
                    allow_target(
                        tx,
                        &Actor::agent_session(binding.identity().clone()),
                        target,
                    )?;
                }
                snapshot(tx, target)
            })
            .await
    }

    /// The run and review of `session`, when `actor` may read them; `None` for a session in no
    /// run.
    pub(crate) async fn registered_session(
        &self,
        actor: Actor,
        session: SessionKey,
    ) -> Result<Option<SessionTarget>, Error> {
        self.core
            .store()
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
                let mr = queue::identity(db, &review)?;
                queue::allowed(db, scope(db, &actor)?, &review, &mr)?;
                Ok(Some(SessionTarget::new(review, parse(&run)?, session)))
            })
            .await
    }

    pub async fn run_for_session(
        &self,
        actor: Actor,
        review: ReviewId,
        session: SessionKey,
    ) -> Result<RunId, Error> {
        self.core.store().read(move |connection| {
            let access = scope(connection, &actor)?;
            let mr = queue::identity(connection, &review)?;
            queue::allowed(connection, access, &review, &mr)?;
            let id = connection.query_row(
                "SELECT r.run_id FROM runs r JOIN sessions s USING(run_id) WHERE r.review_id=?1 AND s.session_key=?2",
                params![review.as_str(), session.as_str()],
                |row| row.get::<_, String>(0),
            ).optional()?.ok_or(Error::NotFound)?;
            parse(&id)
        }).await
    }

    /// An explicit missing or foreign run always returns scoped not-found.
    pub async fn resolve_selection(
        &self,
        actor: Actor,
        review_id: ReviewId,
        run_id: Option<RunId>,
    ) -> Result<Snapshot<SelectedLead>, Error> {
        self.core.store().read(move |tx| {
            let access = scope(tx, &actor)?;
            let identity = queue::identity(tx, &review_id)?;
            queue::allowed(tx, access, &review_id, &identity)?;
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
    }
}

/// The descriptor of the agent `provider`, which keys its sessions and says how much of their
/// metadata it tells, and the facts its sessions' rows keep. Every listed agent is registered,
/// an absent one with its own descriptor.
pub(crate) fn lead_terms(
    core: &Core,
    provider: &ProviderId,
) -> Result<(&'static AgentDescriptor, SessionFacts), Error> {
    let agent = core.providers()?.agents().get(provider)?;
    Ok((agent.descriptor(), SessionFacts::of(agent)))
}

/// Links any agent's session using its independently verified identity, to the review the
/// app already holds for `target` when it holds exactly one, otherwise to what the source
/// resolves. A target that names several reviews is `Error::Ambiguous` with their addresses.
pub async fn link_proven(
    core: &Core,
    source: &dyn ReviewListing,
    proof: SessionProof,
    target: String,
) -> Result<Snapshot<LeadTarget>, Error> {
    let workspace = core
        .settings()
        .workspace(Actor::local_operator())
        .await?
        .value;
    let review = match resolve_review(core, source, workspace.projects, target).await? {
        ReviewResolution::Found(review) => review,
        ReviewResolution::Ambiguous(urls) => return Err(Error::Ambiguous(urls)),
    };
    register_proven(core, proof, review, workspace.revision).await
}

pub(crate) fn register(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    input: RegisterLead,
) -> Result<Snapshot<LeadTarget>, Error> {
    if crate::settings::revision(tx)? != input.expected_settings {
        return Err(Error::StaleRevision);
    }
    let identity = AgentIdentity::new(input.provider, input.agent_home, input.agent_session_id);
    let binding = AgentBinding::new(identity, input.cwd);
    match actor.scope() {
        ActorScope::LocalOperator => {}
        ActorScope::Agent => {
            if !queue::configured(tx, &input.review.identity)? {
                return Err(Error::NotFound);
            }
        }
        ActorScope::AgentSession(caller) => {
            if caller != binding.identity() || !queue::configured(tx, &input.review.identity)? {
                return Err(Error::Forbidden);
            }
        }
    }

    let identity = binding.identity();
    if let Some(target) = lead_for_agent_session(tx, identity)? {
        if target.binding() != &binding
            || queue::identity(tx, target.review_id())? != input.review.identity
        {
            return Err(Error::Conflict);
        }
        if let Some(source) = &input.source_path {
            tx.execute(
                "UPDATE sessions SET source_path=?2 WHERE session_key=?1 AND source_path IS NOT ?2",
                params![target.session_key().as_str(), bytes(source)],
            )?;
        }
        let metadata_changed = record_metadata(
            tx,
            target.session_key().as_str(),
            &input.metadata,
            input.metadata_told,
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

    let cursor = queue::next_cursor(tx)?;
    let (review_id, _) = queue::save_review(tx, &input.review, false, cursor)?;
    let run_id: RunId = parse(&Uuid::new_v4().to_string())?;
    tx.execute(
        "INSERT INTO runs(run_id, review_id, lead_session_key, started_at_ms) VALUES (?1, ?2, ?3, ?4)",
        params![run_id.as_str(), review_id.as_str(), input.session_key.as_str(), unix_millis().ok_or(Error::Internal)?],
    )?;
    let (phase, questions) = activity_columns(input.activity);
    let facts = input.facts;
    tx.execute(
        "INSERT INTO sessions(session_key, run_id, provider, agent_home, agent_id, cwd, source_path, state, questions_pending,
           delivery, reports_presence, run_activity_holds_messages)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            input.session_key.as_str(),
            run_id.as_str(),
            identity.provider().as_str(),
            bytes(identity.agent_home()),
            identity.agent_session_id().as_str(),
            bytes(binding.cwd()),
            input.source_path.as_ref().map(bytes), phase, questions,
            facts.delivery, facts.reports_presence, facts.run_activity_holds_messages
        ],
    )?;
    record_metadata(
        tx,
        input.session_key.as_str(),
        &input.metadata,
        input.metadata_told,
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

/// The registered lead of `run_id`, or `None` for a run with none.
pub fn lead_for_run(connection: &Connection, run_id: &RunId) -> Result<Option<LeadTarget>, Error> {
    Ok(current_lead(connection, run_id)?.map(|(lead, _)| lead))
}

/// The lead whose registered session of `provider` is `agent_id`, on a review of a configured
/// project. A session registered under two agent homes cannot be told apart and is
/// `Forbidden`.
pub fn lead_of_registered_session(
    db: &Connection,
    provider: &ProviderId,
    agent_id: &AgentSessionId,
) -> Result<Option<LeadTarget>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT s.session_key FROM sessions s
         JOIN runs u ON u.run_id=s.run_id AND u.lead_session_key=s.session_key
         JOIN reviews r ON r.review_id=u.review_id
         JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
         WHERE s.provider=?1 AND s.agent_id=?2
         LIMIT 2",
    )?;
    let keys: Vec<String> = statement
        .query_map(params![provider.as_str(), agent_id.as_str()], |row| {
            row.get(0)
        })?
        .collect::<Result<_, _>>()?;
    match keys.as_slice() {
        [] => Ok(None),
        [key] => match run_lead(db, &parse(key)?) {
            Ok(lead) => Ok(Some(lead)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        },
        _ => Err(Error::Forbidden),
    }
}

/// Up to `limit` runs of `review` after the first `offset`, newest first, each with its lead's
/// agent and name.
pub(crate) fn review_runs(
    db: &Connection,
    review: &ReviewId,
    offset: u32,
    limit: u16,
) -> Result<Vec<RunSummary>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT r.run_id,r.started_at_ms,r.lead_session_key,s.provider,s.agent_name
        FROM runs r JOIN sessions s ON s.run_id=r.run_id AND s.session_key=r.lead_session_key
        WHERE r.review_id=?1 ORDER BY r.started_at_ms DESC,r.run_id DESC LIMIT ?2 OFFSET ?3",
    )?;
    let mut rows = statement.query(params![review.as_str(), limit, offset])?;
    let mut runs = Vec::new();
    while let Some(row) = rows.next()? {
        runs.push(RunSummary {
            run_id: parse(text(row, 0)?)?,
            started_at_ms: row.get(1)?,
            lead_session_key: parse(text(row, 2)?)?,
            provider: parsed(row, 3)?,
            lead_name: row.get(4)?,
        });
    }
    Ok(runs)
}

/// The runs that recorded `agent_id`, a session of `provider`, as a subagent: at most two.
pub fn runs_with_subagent(
    db: &Connection,
    provider: &ProviderId,
    agent_id: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    subagent_runs(
        db,
        "SELECT DISTINCT run_id FROM sessions WHERE agent_id=?1 AND provider=?2
           AND parent_session_key IS NOT NULL LIMIT 2",
        provider,
        agent_id,
    )
}

/// The run of each recording of `agent_id`, a session of `provider`, as a subagent: at most two.
/// A session one run recorded twice, under two agent homes, gives that run twice.
pub fn subagent_recordings(
    db: &Connection,
    provider: &ProviderId,
    agent_id: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    subagent_runs(
        db,
        "SELECT run_id FROM sessions WHERE agent_id=?1 AND provider=?2
           AND parent_session_key IS NOT NULL LIMIT 2",
        provider,
        agent_id,
    )
}

/// The session a hook names, its run, and whether it is that run's registered lead. `None`
/// for a session in no run, or an agent's session that two agent homes share.
pub(crate) fn session_in_run(
    db: &Connection,
    session: &HookSession,
) -> Result<Option<(RunId, SessionKey, bool)>, Error> {
    let read = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    let rows: Vec<(String, String, bool)> = match session {
        HookSession::Linked(key) => db
            .prepare_cached(
                "SELECT s.run_id, s.session_key, r.lead_session_key=s.session_key
                 FROM sessions s JOIN runs r USING(run_id) WHERE s.session_key=?1",
            )?
            .query_map([key.as_str()], read)?
            .collect::<Result<_, _>>()?,
        HookSession::Thread(provider, thread) => db
            .prepare_cached(
                "SELECT s.run_id, s.session_key, r.lead_session_key=s.session_key
                 FROM sessions s JOIN runs r USING(run_id)
                 WHERE s.agent_id=?1 AND s.provider=?2 LIMIT 2",
            )?
            .query_map([thread.as_str(), provider.as_str()], read)?
            .collect::<Result<_, _>>()?,
    };
    match rows.as_slice() {
        [(run, session, lead)] => Ok(Some((parse(run)?, parse(session)?, *lead))),
        _ => Ok(None),
    }
}

/// The lead of the run whose registered lead session is `session`, or `NotFound`.
pub fn run_lead(db: &Connection, session: &SessionKey) -> Result<LeadTarget, Error> {
    let run = db
        .query_row(
            "SELECT r.run_id FROM sessions s
             JOIN runs r ON r.run_id=s.run_id AND r.lead_session_key=s.session_key
             WHERE s.session_key=?1",
            [session.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let lead = lead_for_run(db, &parse(&run)?)?.ok_or(Error::NotFound)?;
    if lead.session_key() != session {
        return Err(Error::NotFound);
    }
    Ok(lead)
}

/// Refuses a run `actor` may not read.
pub(crate) fn authorize_run(
    connection: &Connection,
    actor: &Actor,
    run: &RunId,
) -> Result<(), Error> {
    let access = scope(connection, actor)?;
    let review = if let ActorScope::AgentSession(identity) = actor.scope() {
        let lead = lead_for_run(connection, run)?.ok_or(Error::NotFound)?;
        if identity != lead.binding().identity() {
            return Err(Error::NotFound);
        }
        lead.review_id().clone()
    } else {
        let review = connection
            .query_row(
                "SELECT review_id FROM runs WHERE run_id=?1",
                [run.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        parse(&review)?
    };
    queue::allowed(
        connection,
        access,
        &review,
        &queue::identity(connection, &review)?,
    )
}

/// What `actor` may read: everything, the configured projects, or one review.
pub(crate) fn scope(connection: &Connection, actor: &Actor) -> Result<ReadScope, Error> {
    match actor.scope() {
        ActorScope::LocalOperator => Ok(ReadScope::Local),
        ActorScope::Agent => Ok(ReadScope::Agent),
        ActorScope::AgentSession(identity) => {
            session_review(connection, identity).map(ReadScope::Review)
        }
    }
}

pub(in crate::sessions) fn lead_for_agent_session(
    tx: &Connection,
    identity: &AgentIdentity,
) -> Result<Option<LeadTarget>, Error> {
    let existing = tx.query_row(
        "SELECT run_id,parent_session_key FROM sessions WHERE provider=?1 AND agent_home=?2 AND agent_id=?3",
        params![identity.provider().as_str(), bytes(identity.agent_home()), identity.agent_session_id().as_str()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
    ).optional()?;
    let Some((run, parent)) = existing else {
        return Ok(None);
    };
    if parent.is_some() {
        return Err(Error::Conflict);
    }
    let target = lead_for_run(tx, &parse(&run)?)?.ok_or(Error::Conflict)?;
    Ok(Some(target))
}

pub(in crate::sessions) fn bytes(path: &reviewq_utils::fs::AbsolutePath) -> &[u8] {
    path.as_path().as_os_str().as_bytes()
}

pub(in crate::sessions) fn allow_target(
    connection: &Connection,
    actor: &Actor,
    target: &LeadTarget,
) -> Result<(), Error> {
    let access = scope(connection, actor)?;
    let source = queue::identity(connection, target.review_id())?;
    queue::allowed(connection, access, target.review_id(), &source)?;
    if let ActorScope::AgentSession(identity) = actor.scope()
        && identity != target.binding().identity()
    {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Whether `lead` is a lead whose agent reports its presence, that is its run's current lead
/// and that its own session may reach; `NotFound` otherwise.
pub fn ensure_lead(db: &Connection, lead: &LeadTarget) -> Result<(), Error> {
    match current_lead(db, lead.run_id())? {
        Some((current, true)) if current == *lead => {}
        _ => return Err(Error::NotFound),
    }
    let identity = lead.binding().identity();
    allow_target(db, &Actor::agent_session(identity.clone()), lead)
}

/// The stored review `actor` may register a lead on, in a configured project, with the
/// settings revision it was read under.
async fn authorize_registration(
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
        .any(|project| project.origin == *mr.origin() && project.project_id == *mr.project_id())
    {
        return Err(Error::NotFound);
    }
    Ok((revision, source))
}

/// One binding operation for operator selection and host-issued terminal links.
async fn register_proven(
    core: &Core,
    proof: SessionProof,
    review: ReviewSource,
    expected_settings: Revision,
) -> Result<Snapshot<LeadTarget>, Error> {
    let identity = proof.binding.identity();
    let (descriptor, facts) = lead_terms(core, identity.provider())?;
    let session_key = descriptor
        .session_key(identity.agent_session_id())
        .map_err(|_| Error::InvalidRequest)?;
    core.sessions()
        .register_lead(
            Actor::agent_session(identity.clone()),
            RegisterLead {
                expected_settings,
                review,
                provider: identity.provider().clone(),
                agent_home: identity.agent_home().clone(),
                agent_session_id: identity.agent_session_id().clone(),
                session_key,
                cwd: proof.binding.cwd().clone(),
                source_path: proof.source,
                activity: proof.activity,
                metadata: proof.metadata,
                metadata_told: descriptor.capabilities.metadata,
                facts,
            },
        )
        .await
}

/// The registered lead of `run_id` and whether its agent reports its presence, from one row.
fn current_lead(
    connection: &Connection,
    run_id: &RunId,
) -> Result<Option<(LeadTarget, bool)>, Error> {
    let mut statement = connection.prepare_cached(
        "SELECT r.review_id, r.lead_session_key, s.provider, s.agent_home, s.agent_id, s.cwd,
                s.reports_presence
         FROM runs r JOIN sessions s ON s.run_id=r.run_id AND s.session_key=r.lead_session_key
         WHERE r.run_id=?1 AND s.parent_session_key IS NULL",
    )?;
    let mut rows = statement.query([run_id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let target = SessionTarget::new(parse(text(row, 0)?)?, run_id.clone(), parse(text(row, 1)?)?);
    let identity = AgentIdentity::new(parsed(row, 2)?, path(row.get(3)?)?, parse(text(row, 4)?)?);
    let lead = LeadTarget::new(target, AgentBinding::new(identity, path(row.get(5)?)?));
    Ok(Some((lead, row.get(6)?)))
}

fn row_exists(_: &rusqlite::Row<'_>) -> rusqlite::Result<()> {
    Ok(())
}

/// The one review of the run whose session the agent session `identity` is.
fn session_review(connection: &Connection, identity: &AgentIdentity) -> Result<ReviewId, Error> {
    let review = connection
        .query_row(
            "SELECT runs.review_id FROM sessions JOIN runs USING(run_id)
         WHERE provider=?1 AND agent_home=?2 AND agent_id=?3",
            params![
                identity.provider().as_str(),
                identity.agent_home().as_path().as_os_str().as_bytes(),
                identity.agent_session_id().as_str()
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    review.parse().map_err(|_| Error::Internal)
}

fn subagent_runs(
    db: &Connection,
    sql: &str,
    provider: &ProviderId,
    agent_id: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    let mut statement = db.prepare_cached(sql)?;
    let rows = statement.query_map(params![agent_id.as_str(), provider.as_str()], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|run| parse(&run?)).collect()
}
