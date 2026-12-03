//! One listed review: its columns, how its row is read, and its wire form, which the queue,
//! run and archive pages, the overview and the agent tools share.

use reviewq_protocol::api::queue as dto;
use reviewq_protocol::api::reports::Coverage;
use reviewq_protocol::api::sessions::HostProviderDto;
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::ids::{GitSha, ReviewId, RunId, SessionKey, TicketKey};
use reviewq_protocol::timestamp::Timestamp;
use rusqlite::Row;
use serde::{Deserialize, Serialize};

use super::PageContext;
use super::reviews::row_identity;
use crate::Error;
use crate::decisions::{self, Decision};
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::rows::{parse, parsed, parsed_optional, text};
use crate::sessions::SessionState;
use crate::sessions::identity::HostProvider;

pub(super) const ITEM_COLUMNS: &str =
    "r.review_id, r.origin, r.project_id, r.iid, r.project_path, r.title, r.head_sha, r.state, r.updated_at_ms,
     (SELECT count(*) FROM runs WHERE runs.review_id=r.review_id),
     coalesce(d.revision, 0), d.disposition, d.reviewed_sha, d.reviewed_at_ms,
     (SELECT json_group_array(json_array(ticket_key,title)) FROM (
         SELECT ticket_key, coalesce(min(CASE WHEN retained THEN title END), min(title)) AS title
         FROM (
             SELECT i.ticket_key, i.title, 0 AS retained FROM scoped_review_issues si
             JOIN scoped_issues i USING(board_id,ticket_key) WHERE si.review_id=r.review_id
             UNION ALL SELECT ticket_key, title, 1 FROM retained_review_tickets WHERE review_id=r.review_id
         ) GROUP BY ticket_key ORDER BY ticket_key)), r.author_id, r.author_username, r.draft,
     f.own, f.personal_approval, f.our_comments, f.unread_replies, f.has_questions,
     f.stage_reason, f.queue_state, f.focus_run, f.focus_session, f.full_mr_reviewed_sha, f.coverage, f.last_activity";
pub(super) const ITEM_FROM: &str =
    "FROM reviews AS r LEFT JOIN review_decisions AS d USING(review_id)
                         JOIN review_activity AS f ON f.review_id=r.review_id";
pub(super) const CACHED_ITEM_FROM: &str =
    "FROM reviews AS r LEFT JOIN review_decisions AS d USING(review_id)
                         JOIN queue_projection AS f ON f.review_id=r.review_id";
pub(super) const SCOPE_PREDICATE: &str =
    "(((?1 = 0 OR ?1 = 1)
       AND EXISTS (SELECT 1 FROM settings_projects c WHERE c.origin=r.origin AND c.project_id=r.project_id)
       AND (EXISTS (SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
            OR EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=r.review_id)))
      OR (?1 = 0 AND EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=r.review_id))
      OR (?1 = 2 AND r.review_id=?2))";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueueItem {
    pub review_id: ReviewId,
    pub source: ReviewSource,
    pub tickets: Vec<CompactTicket>,
    pub registered_lead_count: u64,
    pub decision: Decision,
    pub signals: ReviewSignals,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactTicket {
    pub key: TicketKey,
    pub title: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewSignals {
    pub own: bool,
    pub personal_approval: Option<bool>,
    pub our_comments: u64,
    pub unread_replies: u64,
    pub has_questions: bool,
    pub stage_reason: Option<String>,
    pub queue_state: String,
    pub run: Option<RunId>,
    pub focus: Option<SessionKey>,
    pub focused_provider: Option<HostProvider>,
    pub focused_lead_name: Option<String>,
    pub focused_activity: Option<SessionState>,
    pub registered_providers: Vec<HostProvider>,
    pub unread_non_reply_count: u64,
    pub focused_launch: Option<FocusedLaunch>,
    pub focused_report_reviewed_sha: Option<GitSha>,
    pub full_mr_reviewed_sha: Option<GitSha>,
    pub coverage: Option<String>,
    pub last_activity_ms: i64,
}

/// Original invocation settings for the focused run's managed launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FocusedLaunch {
    pub observed_model: Option<String>,
    pub observed_effort: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
}

/// A page's context as a page cursor carries it.
#[derive(Serialize, Deserialize)]
pub struct Context {
    generation: u64,
    authority: [u8; 32],
    limit: u16,
    projection: Option<i64>,
}

impl From<PageContext> for Context {
    fn from(context: PageContext) -> Self {
        Self {
            generation: context.generation.get(),
            authority: context.authority,
            limit: context.limit,
            projection: context.projection,
        }
    }
}

impl TryFrom<Context> for PageContext {
    type Error = Error;

    fn try_from(context: Context) -> Result<Self, Error> {
        Ok(Self {
            generation: context
                .generation
                .try_into()
                .map_err(|_| Error::CursorExpired)?,
            authority: context.authority,
            limit: context.limit,
            projection: context.projection,
        })
    }
}

/// One listed review as the queue, run and archive pages and the agent tools reply with it.
pub fn project_review(item: &QueueItem) -> Result<dto::MergeRequestRow, Error> {
    let source = &item.source;
    let mr_state = source.state;
    let signals = &item.signals;
    let (run_stage, reason_kind) = match signals
        .stage_reason
        .as_deref()
        .and_then(|value| value.split_once('/'))
    {
        Some((stage, reason)) => {
            let stage = match stage {
                "archived" => dto::RunStage::Archived,
                "working" => dto::RunStage::Working,
                "waiting" => dto::RunStage::Waiting,
                "needs_input" => dto::RunStage::NeedsInput,
                _ => return Err(Error::Internal),
            };
            let reason = reason
                .parse::<dto::StageReason>()
                .map_err(|_| Error::Internal)?;
            (Some(stage), Some(reason))
        }
        None => (None, None),
    };
    Ok(dto::MergeRequestRow {
        review_id: item.review_id.clone(),
        project_id: source.identity.project_id(),
        project_path: source.project_path.clone(),
        iid: source.identity.iid(),
        title: source.title.clone(),
        tickets: item
            .tickets
            .iter()
            .map(|ticket| {
                Ok(dto::CompactTicket {
                    key: ticket.key.clone(),
                    title: ticket.title.clone(),
                })
            })
            .collect::<Result<_, Error>>()?,
        author: source
            .author
            .as_ref()
            .map(|author| {
                Ok::<_, Error>(dto::NamedUpstreamId {
                    id: UpstreamIdDto::try_from(author.id).map_err(|_| Error::Internal)?,
                    label: author.username.clone(),
                })
            })
            .transpose()?,
        source_sha: source.head_sha.clone(),
        mr_state,
        queue_state: match signals.queue_state.as_str() {
            "archive" => dto::QueueStatus::Archive,
            "needs_review" => dto::QueueStatus::NeedsReview,
            "followup" => dto::QueueStatus::Followup,
            "reviewed" => dto::QueueStatus::Reviewed,
            "waiting_author" => dto::QueueStatus::WaitingAuthor,
            _ => return Err(Error::Internal),
        },
        updated_at: Timestamp::from_unix_milliseconds(source.updated_at_ms)
            .ok_or(Error::Internal)?,
        draft: source.draft,
        own: signals.own,
        our_comments: SafeCount::new(signals.our_comments).ok_or(Error::Internal)?,
        unread_replies: SafeCount::new(signals.unread_replies).ok_or(Error::Internal)?,
        personal_approval: signals.personal_approval,
        registered_lead_count: SafeCount::new(item.registered_lead_count).ok_or(Error::Internal)?,
        run_stage,
        reason_kind,
        has_agent_questions: signals.has_questions,
        focused_run_id: signals.run.clone(),
        focus_session_key: signals.focus.clone(),
        focused_provider: signals.focused_provider.map(provider),
        focused_activity: signals.focused_activity.map(|phase| match phase {
            SessionState::Idle => dto::FocusedActivity::Idle,
            SessionState::Working => dto::FocusedActivity::Working,
            SessionState::Blocked => dto::FocusedActivity::Blocked,
            SessionState::Failed => dto::FocusedActivity::Failed,
        }),
        registered_providers: signals
            .registered_providers
            .iter()
            .copied()
            .map(provider)
            .collect(),
        unread_non_reply_count: SafeCount::new(signals.unread_non_reply_count)
            .ok_or(Error::Internal)?,
        current_disposition: item
            .decision
            .disposition
            .filter(|_| item.decision.reviewed_sha.as_ref() == Some(&source.head_sha)),
        focused_lead_name: signals.focused_lead_name.clone(),
        focused_launch: signals
            .focused_launch
            .as_ref()
            .map(|launch| dto::FocusedLaunch {
                observed_model: launch.observed_model.clone(),
                observed_effort: launch.observed_effort.clone(),
                requested_model: launch.requested_model.clone(),
                requested_effort: launch.requested_effort.clone(),
            }),
        focused_report_reviewed_sha: signals.focused_report_reviewed_sha.clone(),
        full_mr_reviewed_sha: signals.full_mr_reviewed_sha.clone(),
        coverage: match signals.coverage.as_deref() {
            Some("full_mr") => Some(Coverage::FullMr),
            Some("selected_threads") => Some(Coverage::SelectedThreads),
            None => None,
            _ => return Err(Error::Internal),
        },
        last_activity_at: signals
            .run
            .as_ref()
            .and_then(|_| Timestamp::from_unix_milliseconds(signals.last_activity_ms)),
    })
}

/// The wire form of an agent's kind.
pub fn provider(value: HostProvider) -> HostProviderDto {
    match value {
        HostProvider::Codex => HostProviderDto::Codex,
        HostProvider::Claude => HostProviderDto::Claude,
    }
}

pub(super) fn queue_item(row: &Row<'_>) -> Result<QueueItem, Error> {
    let tickets = serde_json::from_str::<Vec<(String, String)>>(text(row, 14)?)
        .map_err(|_| Error::Internal)?
        .into_iter()
        .map(|(key, title)| {
            Ok(CompactTicket {
                key: parse(&key)?,
                title,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(QueueItem {
        review_id: parse(text(row, 0)?)?,
        source: ReviewSource {
            identity: row_identity(row, 1)?,
            project_path: row.get(4)?,
            title: row.get(5)?,
            head_sha: parse(text(row, 6)?)?,
            state: parsed(row, 7)?,
            updated_at_ms: row.get(8)?,
            author: super::reviews::read_author(row, 15)?,
            draft: row.get(17)?,
        },
        tickets,
        registered_lead_count: u64::try_from(row.get::<_, i64>(9)?).map_err(|_| Error::Internal)?,
        decision: decisions::decode(row, 10)?,
        signals: ReviewSignals {
            own: row.get(18)?,
            personal_approval: row.get(19)?,
            our_comments: u64::try_from(row.get::<_, i64>(20)?).map_err(|_| Error::Internal)?,
            unread_replies: u64::try_from(row.get::<_, i64>(21)?).map_err(|_| Error::Internal)?,
            has_questions: row.get(22)?,
            stage_reason: row.get(23)?,
            queue_state: row.get(24)?,
            run: parsed_optional(row, 25)?,
            focus: parsed_optional(row, 26)?,
            focused_provider: None,
            focused_lead_name: None,
            focused_activity: None,
            registered_providers: Vec::new(),
            unread_non_reply_count: 0,
            focused_launch: None,
            focused_report_reviewed_sha: None,
            full_mr_reviewed_sha: parsed_optional(row, 27)?,
            coverage: row.get(28)?,
            last_activity_ms: row.get(29)?,
        },
    })
}
