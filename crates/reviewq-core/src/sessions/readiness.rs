//! Whether a lead is ready for an automatic message, and the durable admission of one: the
//! evidence an automatic message carries, its guard, and the checks that it still holds.

use std::sync::LazyLock;

use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{NoteId, UserId};
use reviewq_protocol::ids::{
    ActionId, AgentSessionId, DeliveryId, GitSha, InputId, SubmissionId, TurnId,
};
use reviewq_store::WriteTransaction;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::actor::Actor;
use crate::followups::LEAD_CONTEXT_READY;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::git_hosting::MrIdentity;
use crate::queue;
use crate::rows::{listed, parse, text};
use crate::sessions::delivery::{
    self, Delivery, emit_delivery, find_receipt, insert_intent, purpose_label, request_hasher,
    validate_target,
};
use crate::sessions::linking::bytes;
use crate::sessions::questions::agent_questions;
use crate::sessions::{
    DeliveryClaim, DeliveryState, DeliveryWork, MessageBody, MessagePurpose, Sessions,
    SubmitMessage,
};
use crate::{Core, Error, settings};

/// Whether review `?1` is still open at head `?2` in a configured project, with no user message
/// of session `?4` of run `?3` still on its way and no session of the run asking or blocked.
static STILL_OPEN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT EXISTS(SELECT 1 FROM reviews r JOIN settings_projects p USING(origin,project_id)
         WHERE r.review_id=?1 AND r.head_sha=?2 AND r.state='open')
         AND NOT EXISTS(SELECT 1 FROM messages m JOIN outbox o ON o.delivery_id=m.message_id
             WHERE m.run_id=?3 AND m.session_key=?4 AND m.purpose IN ('user','report_feedback')
               AND m.state IN ({}))
         AND NOT EXISTS(SELECT 1 FROM sessions WHERE run_id=?3 AND (questions_pending=1 OR state='blocked'))",
        listed(DeliveryState::PENDING)
    )
});

pub enum Readiness {
    Ready(ReadyWorkflow),
    Held(ReadinessHold),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadyWorkflow {
    pub model: String,
    pub effort: String,
    pub latest_user_entry_id: Option<InputId>,
    pub latest_user_turn_id: Option<TurnId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadinessHold {
    ProviderUnavailable,
    SessionNotLoaded,
    ActiveWork,
    PendingInput,
    UnknownSettings,
    PresenceUnavailable,
    IdleSendUnavailable,
}

/// What a lead is asked to be ready for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadinessCheck {
    /// A message sent now.
    Dispatch,
    /// A follow-up check, which may resume a lead its agent has not loaded.
    Followup,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadinessBinding {
    Action(ActionId),
    Followup(String),
    Recovery(crate::sessions::recovery::RecoveryAuthorization),
}

impl ReadinessBinding {
    pub fn message_purpose(&self) -> MessagePurpose {
        match self {
            Self::Action(_) => MessagePurpose::Publication,
            Self::Followup(_) => MessagePurpose::ThreadFollowup,
            Self::Recovery(_) => MessagePurpose::Recovery,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessageReadiness {
    pub binding: ReadinessBinding,
    pub authority_revision: Revision,
    pub settings: Revision,
    pub head: GitSha,
    pub ready: ReadyWorkflow,
}

pub struct MessageAdmission {
    pub target: LeadTarget,
    pub submission: SubmissionId,
    pub body: MessageBody,
    pub binding: ReadinessBinding,
    pub settings: Revision,
    pub head: GitSha,
    pub ready: ReadyWorkflow,
}

pub struct ReadinessRequirements {
    pub identity: MrIdentity,
    pub reviewer_id: UserId,
    pub requirement: Requirement,
}

impl ReadinessRequirements {
    pub(crate) fn check_review(
        &self,
        identity: &MrIdentity,
        head: &GitSha,
        state: MergeRequestState,
        actor: &UserId,
        pinned_head: &GitSha,
    ) -> Result<(), Error> {
        if identity != &self.identity
            || head != pinned_head
            || state != MergeRequestState::Open
            || *actor != self.reviewer_id
        {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }

    /// Verifies fresh provider evidence immediately before a workflow input may be sent.
    pub fn check(
        &self,
        source: &crate::providers::git_hosting::provider::WorkflowSnapshot,
        pinned_head: &GitSha,
    ) -> Result<(), Error> {
        self.check_review(
            &source.review.identity,
            &source.review.head_sha,
            source.review.state,
            &source.authenticated_actor,
            pinned_head,
        )?;
        match &self.requirement {
            Requirement::Recovery => {}
            Requirement::Publication {
                remaining_targets,
                approval_pending,
            } => {
                if (*approval_pending && source.personal_approval != Some(false))
                    || remaining_targets.iter().any(|target| {
                        !crate::actions::proves_target_absence(source, target, pinned_head)
                    })
                {
                    return Err(Error::Conflict);
                }
            }
            Requirement::Followup {
                discussions,
                configured_reviewers,
            } => {
                if source.reviewer_approval(configured_reviewers) != Some(false)
                    || discussions.iter().any(|expected| {
                        !source.discussions.iter().any(|actual| {
                            actual.id == expected.discussion_id
                                && expected.originals.iter().all(|original| {
                                    configured_reviewers.contains(&original.reviewer_id)
                                        && actual.notes.iter().any(|note| {
                                            note.id == original.note_id
                                                && note.author == original.reviewer_id
                                        })
                                })
                        })
                    })
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }
}

pub enum Requirement {
    Publication {
        remaining_targets: Vec<crate::actions::CommentTarget>,
        approval_pending: bool,
    },
    Recovery,
    Followup {
        discussions: Vec<SelectedDiscussion>,
        configured_reviewers: std::collections::BTreeSet<UserId>,
    },
}

pub struct SelectedDiscussion {
    pub discussion_id: String,
    pub originals: Vec<SelectedNote>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SelectedNote {
    pub note_id: NoteId,
    pub reviewer_id: UserId,
}

impl Sessions<'_> {
    /// Checks the review of an automatic claim at the Git host and answers the head it read.
    /// With `check_settings` (the direct send) the settings must still be `guard`'s and
    /// collection on; the polling send checks neither, as it never has. A `Recovery` claim
    /// reads the authenticated review head, every other the workflow snapshot.
    pub async fn verify_source(
        &self,
        claim: &DeliveryClaim,
        guard: &MessageReadiness,
        check_settings: bool,
    ) -> Result<GitSha, Error> {
        let checked = if check_settings {
            let views = self.core.settings().connections().await?;
            if views.revision != guard.settings || !views.collection_enabled {
                return Err(Error::StaleRevision);
            }
            Some(views.reader.ok_or(Error::Unavailable)?.reviews)
        } else {
            None
        };
        let requirements = self.workflow_requirements(claim).await?;
        let reader = match checked {
            Some(reader) => reader,
            None => self.core.settings().reader().await?,
        };
        if matches!(requirements.requirement, Requirement::Recovery) {
            let live = reader
                .authenticated_review_head(requirements.identity.clone())
                .await?;
            requirements.check_review(
                &live.identity,
                &live.head_sha,
                live.state,
                &live.authenticated_actor,
                &guard.head,
            )?;
            return Ok(live.head_sha);
        }
        let snapshot = reader
            .workflow_snapshot(requirements.identity.clone())
            .await?;
        requirements.check(&snapshot, &guard.head)?;
        Ok(snapshot.review.head_sha)
    }
}

/// Whether `lead` is ready for `check`, asked of its agent. A lead whose agent this
/// installation does not have is held: as `PresenceUnavailable` when the agent reports its
/// presence, else as `ProviderUnavailable`.
pub(crate) async fn ask(
    core: &Core,
    lead: &LeadTarget,
    check: ReadinessCheck,
) -> Result<Readiness, Error> {
    let agent = &core
        .providers()?
        .agents()
        .get(lead.binding().identity().provider())?
        .provider;
    if !agent.present() {
        return Ok(Readiness::Held(
            if agent.descriptor().capabilities.reports_presence {
                ReadinessHold::PresenceUnavailable
            } else {
                ReadinessHold::ProviderUnavailable
            },
        ));
    }
    agent.sessions().readiness(lead, check).await
}

pub(crate) fn admit_automatic_message(
    tx: &mut WriteTransaction<'_>,
    command: MessageAdmission,
) -> Result<DeliveryId, Error> {
    let authority_revision = authority_revision(tx, &command.binding)?;
    let guard = MessageReadiness {
        authority_revision,
        binding: command.binding,
        settings: command.settings,
        head: command.head,
        ready: command.ready,
    };
    let (operation, batch, action, recovery) = match &guard.binding {
        ReadinessBinding::Action(id) => ("publication_retry", None, Some(id.as_str()), None),
        ReadinessBinding::Followup(id) => ("followup_dispatch", Some(id.as_str()), None, None),
        ReadinessBinding::Recovery(auth) => ("recovery", None, None, Some(auth.episode.as_str())),
    };
    if guard.ready.model.is_empty()
        || guard.ready.model.len() > 128
        || guard.ready.effort.is_empty()
        || guard.ready.effort.len() > 64
        || batch.is_some_and(|id| id.is_empty() || id.len() > 512)
    {
        return Err(Error::InvalidRequest);
    }
    let actor = Actor::local_operator();
    let target = validate_target(tx, &actor, command.target.target())?;
    if target != command.target {
        return Err(Error::Conflict);
    }
    let input = SubmitMessage {
        target,
        submission_id: command.submission,
        text: command.body,
        purpose: guard.binding.message_purpose(),
        report_ref: None,
    };
    let digest = workflow_digest(&guard, &input);
    if let Some((id, previous)) = find_receipt(tx, &actor.key(), operation, &input.submission_id)? {
        if previous.as_slice() != digest {
            return Err(Error::IdempotencyConflict);
        }
        return Ok(id);
    }
    if !current(tx, &input.target, &input.submission_id, &guard)? {
        return Err(Error::StaleRevision);
    }
    let (id, _) = insert_intent(tx, &actor, &input, operation, &digest, None, batch)?;
    tx.execute(
        "INSERT INTO message_readiness(delivery_id,review_id,action_id,batch_id,settings_revision,head_sha,
              model,effort,latest_user_item_id,latest_user_turn_id,authority_revision,recovery_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![id.as_str(),input.target.review_id().as_str(),action,batch,guard.settings.as_sqlite_integer(),
            guard.head.as_str(),guard.ready.model,guard.ready.effort,
            guard.ready.latest_user_entry_id.as_ref().map(|id|id.as_str()),
            guard.ready.latest_user_turn_id.as_ref().map(|id|id.as_str()), guard.authority_revision.as_sqlite_integer(),recovery],
    )?;
    emit_delivery(tx, input.target.target())?;
    Ok(id)
}

pub(in crate::sessions) fn authorize_followup_dispatch(
    db: &Connection,
    claim: DeliveryClaim,
    pending_threads: Vec<AgentSessionId>,
    followups: bool,
) -> Result<(), Error> {
    let target = &claim.target;
    let identity = target.binding().identity();
    if claim.purpose != MessagePurpose::ThreadFollowup || !followups {
        return Err(Error::Forbidden);
    }
    if !pending_threads.is_empty() {
        let ids: Vec<_> = pending_threads.iter().map(AgentSessionId::as_str).collect();
        let ids = serde_json::to_string(&ids).map_err(|_| Error::Internal)?;
        let pending: bool = db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM json_each(?3) pending CROSS JOIN sessions s
             WHERE s.run_id=?1 AND s.provider=?4 AND s.agent_home=?2 AND s.agent_id=pending.value)",
            )?
            .query_row(
                params![
                    target.run_id().as_str(),
                    bytes(identity.agent_home()),
                    ids,
                    identity.provider().as_str()
                ],
                |row| row.get(0),
            )?;
        if pending {
            return Err(Error::PreconditionFailed);
        }
    }
    delivery::authorize_dispatch(db, claim)
}

/// The digest an automatic message's receipt holds: the message's review, run, session, purpose
/// and text, then its readiness row's binding (action, batch or recovery episode), head, model,
/// effort, latest user item and turn (empty when absent), and settings revision. Admission
/// compares a replay with it; converting an older database recomputes stored digests with it.
pub fn automatic_message_digest(
    message: [&str; 5],
    readiness: [&str; 6],
    settings_revision: u64,
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(request_hasher(message).finalize());
    for field in readiness {
        update_framed(&mut digest, field.as_bytes());
    }
    digest.update(settings_revision.to_be_bytes());
    digest.finalize().into()
}

pub(in crate::sessions) fn read_guard(
    db: &Connection,
    id: &DeliveryId,
) -> Result<Option<MessageReadiness>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT action_id,batch_id,settings_revision,head_sha,model,effort,latest_user_item_id,latest_user_turn_id,authority_revision,recovery_id
         FROM message_readiness WHERE delivery_id=?1",
    )?;
    let mut rows = statement.query([id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let binding = match (
        row.get::<_, Option<String>>(0)?,
        row.get::<_, Option<String>>(1)?,
        row.get::<_, Option<String>>(9)?,
    ) {
        (Some(action), None, None) => ReadinessBinding::Action(parse(&action)?),
        (None, Some(batch), None) => ReadinessBinding::Followup(batch),
        (None, None, Some(id)) => {
            ReadinessBinding::Recovery(crate::sessions::recovery::read_authorization(db, &id)?)
        }
        _ => return Err(Error::Internal),
    };
    Ok(Some(MessageReadiness {
        binding,
        authority_revision: Revision::try_from(row.get::<_, i64>(8)?)
            .map_err(|_| Error::Internal)?,
        settings: Revision::try_from(row.get::<_, i64>(2)?).map_err(|_| Error::Internal)?,
        head: parse(text(row, 3)?)?,
        ready: ReadyWorkflow {
            model: row.get(4)?,
            effort: row.get(5)?,
            latest_user_entry_id: row
                .get::<_, Option<String>>(6)?
                .as_deref()
                .map(parse)
                .transpose()?,
            latest_user_turn_id: row
                .get::<_, Option<String>>(7)?
                .as_deref()
                .map(parse)
                .transpose()?,
        },
    }))
}

pub(in crate::sessions) fn current(
    db: &Connection,
    target: &LeadTarget,
    submission: &SubmissionId,
    guard: &MessageReadiness,
) -> Result<bool, Error> {
    if settings::revision(db)? != guard.settings
        || authority_revision(db, &guard.binding)? != guard.authority_revision
    {
        return Ok(false);
    }
    let open: bool = db.query_row(
        STILL_OPEN.as_str(),
        params![
            target.review_id().as_str(),
            guard.head.as_str(),
            target.run_id().as_str(),
            target.session_key().as_str()
        ],
        |row| row.get(0),
    )?;
    if !open {
        return Ok(false);
    }
    match &guard.binding {
        ReadinessBinding::Recovery(auth)=>crate::sessions::recovery::current(db,target,submission,auth),
        ReadinessBinding::Action(action) => Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM action_heads h JOIN actions a USING(run_id,action_id)
             WHERE h.run_id=?1 AND a.action_id=?2 AND a.lead_session_key=?3
               AND a.pending_submission_id=?4 AND a.reviewed_sha=?5 AND a.request_item_id=?6
               AND a.agent_turn_id=?7 AND a.settings_revision=?8
               AND a.state='retry_wait')",
            params![target.run_id().as_str(),action.as_str(),target.session_key().as_str(),
                submission.as_str(),guard.head.as_str(),
                guard.ready.latest_user_entry_id.as_ref().map(|id|id.as_str()),
                guard.ready.latest_user_turn_id.as_ref().map(|id|id.as_str()),guard.settings.as_sqlite_integer()],
            |row|row.get(0),
        )?),
        ReadinessBinding::Followup(batch) => Ok(db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM followup_batches b JOIN followup_monitors m USING(review_id)
             LEFT JOIN report_heads h ON h.run_id=b.run_id
             WHERE b.batch_id=?1 AND b.review_id=?2 AND b.run_id=?3 AND b.lead_session_key=?4
               AND b.submission_id=?5 AND b.source_sha=?6 AND b.authority_verified=1 AND b.state='reserved'
               AND b.holds_slot=1 AND m.binding_verified=1 AND m.run_id=b.run_id AND m.generation=b.generation
               AND m.reason IS NULL AND (m.state='enabled' AND coalesce(m.policy_override,
                 (SELECT automatic FROM followup_preferences WHERE singleton=1),0)=1
                 OR b.manual_requested=1 AND m.state IN ('enabled','paused'))
               AND b.base_receipt_id IS h.receipt_id AND b.disposition_version=coalesce(h.disposition_version,0)
               AND NOT EXISTS(SELECT 1 FROM review_passes p WHERE p.run_id=b.run_id
                   AND p.kind='full_review' AND p.state<>'closed')
               AND {LEAD_CONTEXT_READY})"),
            params![batch,target.review_id().as_str(),target.run_id().as_str(),target.session_key().as_str(),
                submission.as_str(),guard.head.as_str()],|row|row.get(0),
        )?),
    }
}

pub(in crate::sessions) fn requirements(
    db: &Connection,
    lead: &LeadTarget,
    guard: &MessageReadiness,
) -> Result<ReadinessRequirements, Error> {
    let identity = queue::identity(db, lead.review_id())?;
    match &guard.binding {
        ReadinessBinding::Recovery(auth) => {
            crate::sessions::recovery::requirements(db, identity, auth)
        }
        ReadinessBinding::Action(id) => {
            let (reviewer, approval): (String, String) = db.query_row(
                "SELECT authenticated_actor_id,approval_state FROM actions WHERE action_id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let mut statement = db.prepare_cached(
                "SELECT body_sha256,discussion_id FROM action_targets
                 WHERE action_id=?1 AND evidence_state='absent' ORDER BY ordinal",
            )?;
            let mut rows = statement.query([id.as_str()])?;
            let mut remaining = Vec::new();
            while let Some(row) = rows.next()? {
                remaining.push(crate::actions::CommentTarget {
                    hash: parse(text(row, 0)?)?,
                    discussion: row.get(1)?,
                });
            }
            let approval_pending = approval == "absent";
            if remaining.is_empty() && !approval_pending {
                return Err(Error::Conflict);
            }
            Ok(ReadinessRequirements {
                identity,
                reviewer_id: reviewer.parse().map_err(|_| Error::Internal)?,
                requirement: Requirement::Publication {
                    remaining_targets: remaining,
                    approval_pending,
                },
            })
        }
        ReadinessBinding::Followup(batch) => {
            use std::collections::{BTreeMap, BTreeSet};

            use crate::followups::FrozenManifest;

            let (manifest,reviewer):(String,String)=db.query_row(
                "SELECT b.private_manifest,m.reviewer_id FROM followup_batches b JOIN followup_monitors m USING(review_id)
                 WHERE b.batch_id=?1 AND b.review_id=?2",
                params![batch,lead.review_id().as_str()],|row|Ok((row.get(0)?,row.get(1)?)),
            )?;
            let manifest: FrozenManifest =
                serde_json::from_str(&manifest).map_err(|_| Error::Internal)?;
            let mut matched: BTreeMap<String, BTreeSet<crate::sessions::readiness::SelectedNote>> =
                BTreeMap::new();
            for observation in manifest.observations {
                let values = matched.entry(observation.discussion_id).or_default();
                values.extend(observation.originals.into_iter().map(|note| {
                    crate::sessions::readiness::SelectedNote {
                        note_id: note.note_id,
                        reviewer_id: note.reviewer_id,
                    }
                }));
            }
            let discussions = matched
                .into_iter()
                .map(|(discussion_id, originals)| SelectedDiscussion {
                    discussion_id,
                    originals: originals.into_iter().collect(),
                })
                .collect::<Vec<_>>();
            if discussions.is_empty() || discussions.iter().any(|item| item.originals.is_empty()) {
                return Err(Error::Conflict);
            }
            let reviewer_id = reviewer.parse().map_err(|_| Error::Internal)?;
            let configured_reviewers = crate::followups::monitored_reviewers(db, &reviewer_id)?;
            Ok(ReadinessRequirements {
                identity,
                reviewer_id,
                requirement: Requirement::Followup {
                    discussions,
                    configured_reviewers,
                },
            })
        }
    }
}

pub(in crate::sessions) fn workflow_authorized(
    db: &Connection,
    target: &LeadTarget,
    delivery: &Delivery,
    guard: Option<&MessageReadiness>,
) -> Result<bool, Error> {
    if delivery.operation == agent_questions::OPERATION {
        return Ok(guard.is_none()
            && agent_questions::review_open(db, target.target())?
            && agent_questions::for_delivery(db, target.target(), &delivery.receipt.delivery_id)?
                .is_some());
    }
    match guard {
        Some(guard) if guard.binding.message_purpose() == delivery.purpose => {
            current(db, target, &delivery.receipt.submission_id, guard)
        }
        Some(_) => Ok(false),
        None => Ok(!delivery.purpose.requires_new_turn()),
    }
}

pub(in crate::sessions) fn workflow_requirements(
    db: &Connection,
    claim: DeliveryClaim,
) -> Result<ReadinessRequirements, Error> {
    let DeliveryWork::Dispatch {
        workflow: Some(guard),
        ..
    } = &claim.work
    else {
        return Err(Error::Forbidden);
    };
    let target = claim.target.clone();
    let guard = guard.clone();
    delivery::authorize_dispatch(db, claim)?;
    requirements(db, &target, &guard)
}

pub(crate) fn pending_agent_input(
    db: &Connection,
    lead: &LeadTarget,
    turn: &TurnId,
) -> Result<Option<Error>, Error> {
    // A sent automatic message not yet settled, or rejected and still watched, may land in
    // the turn it was sent into or whose end decides it.
    let ambiguous = db
        .query_row(
            "SELECT o.turn_id IS ?3 FROM messages m JOIN outbox o ON o.delivery_id=m.message_id
         JOIN message_readiness w USING(delivery_id)
         WHERE m.run_id=?1 AND m.session_key=?2 AND m.state IN ('dispatching','rejected')
           AND (o.turn_id=?3 OR o.turn_id IS NULL)
         ORDER BY o.turn_id IS ?3 DESC LIMIT 1",
            params![
                lead.run_id().as_str(),
                lead.session_key().as_str(),
                turn.as_str()
            ],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    Ok(ambiguous.map(|in_turn| {
        if in_turn {
            Error::Conflict
        } else {
            Error::Busy
        }
    }))
}

fn workflow_digest(guard: &MessageReadiness, input: &SubmitMessage) -> [u8; 32] {
    let binding = match &guard.binding {
        ReadinessBinding::Action(action) => action.as_str(),
        ReadinessBinding::Followup(batch) => batch,
        ReadinessBinding::Recovery(auth) => auth.episode.as_str(),
    };
    let ready = &guard.ready;
    automatic_message_digest(
        [
            input.target.review_id().as_str(),
            input.target.run_id().as_str(),
            input.target.session_key().as_str(),
            purpose_label(input.purpose),
            input.text.as_str(),
        ],
        [
            binding,
            guard.head.as_str(),
            ready.model.as_str(),
            ready.effort.as_str(),
            ready
                .latest_user_entry_id
                .as_ref()
                .map_or("", |id| id.as_str()),
            ready
                .latest_user_turn_id
                .as_ref()
                .map_or("", |id| id.as_str()),
        ],
        guard.settings.get(),
    )
}

fn authority_revision(db: &Connection, binding: &ReadinessBinding) -> Result<Revision, Error> {
    let (query, id) = match binding {
        ReadinessBinding::Recovery(auth) => (
            "SELECT revision FROM recovery_episodes WHERE episode_id=?1",
            auth.episode.as_str(),
        ),
        ReadinessBinding::Action(id) => (
            "SELECT revision FROM actions WHERE action_id=?1",
            id.as_str(),
        ),
        ReadinessBinding::Followup(id) => (
            "SELECT CASE WHEN submission_id IS NOT NULL THEN 1 ELSE 0 END FROM followup_batches
             WHERE batch_id=?1 AND authority_verified=1",
            id.as_str(),
        ),
    };
    let revision: i64 = db
        .prepare_cached(query)?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(Error::Forbidden)?;
    if revision <= 0 {
        return Err(Error::Forbidden);
    }
    Revision::try_from(revision).map_err(|_| Error::Internal)
}
