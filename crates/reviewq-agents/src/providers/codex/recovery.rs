use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::sessions::interrupt::InterruptState;
use reviewq_core::sessions::readiness::{Readiness, ReadyWorkflow};
use reviewq_core::sessions::recovery::{RecoveryAuthorization, RecoveryKind};
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::{ReportHash, TurnId};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::Codex;
use super::session::{ThreadState, TurnState};

/// The kind of error Codex names in a failed turn's `codexErrorInfo`, read once from any
/// value: one that is not one of these texts, or not a text, is `Other`.
#[derive(Deserialize)]
#[serde(from = "Value")]
pub(super) enum CodexErrorInfo {
    UsageLimitExceeded,
    ServerOverloaded,
    FlexUnavailable,
    PolicyCapacityUnavailable,
    Unauthorized,
    Other,
}

impl From<Value> for CodexErrorInfo {
    fn from(value: Value) -> Self {
        match value.as_str() {
            Some("usageLimitExceeded") => Self::UsageLimitExceeded,
            Some("serverOverloaded") => Self::ServerOverloaded,
            Some("flexUnavailable") => Self::FlexUnavailable,
            Some("policyCapacityUnavailable") => Self::PolicyCapacityUnavailable,
            Some("unauthorized") => Self::Unauthorized,
            _ => Self::Other,
        }
    }
}

impl Codex {
    pub(super) async fn capacity(&self, fresh: bool) -> Result<Usage, Error> {
        let mut cached = self.capacity.lock().await;
        if !fresh
            && let Some((at, usage)) = cached.as_ref()
            && at.elapsed() < Duration::from_secs(3)
        {
            return Ok(usage.clone());
        }
        let observed: Result<Usage, _> = self
            .connection
            .read(
                "account/rateLimits/read",
                json!({"excludeResetCreditDetails":true}),
                None,
            )
            .await;
        *cached = observed
            .as_ref()
            .ok()
            .map(|usage| (Instant::now(), usage.clone()));
        observed
    }

    pub(crate) async fn prepare_continuation(
        &self,
        lead: &LeadTarget,
        episode: String,
        failed_turn: TurnId,
        kind: RecoveryKind,
        (account, provider): (Option<ReportHash>, Option<String>),
        fresh: bool,
    ) -> Result<(RecoveryAuthorization, ReadyWorkflow), Error> {
        let account = account.ok_or(Error::Unavailable)?;
        let model_provider = provider
            .filter(|value| value == "openai")
            .ok_or(Error::Unavailable)?;
        let thread = self.verified_thread(lead).await?;
        if thread.model_provider.as_ref() != Some(&model_provider) {
            return Err(Error::StaleRevision);
        }
        let mut page = self.turns(&thread.id, None, false, 1, false).await?;
        let turn = page.data.pop().ok_or(Error::Unavailable)?;
        if turn.id != failed_turn.as_str() || turn.status != TurnState::Failed {
            return Err(Error::StaleRevision);
        }
        if turn
            .error
            .as_ref()
            .and_then(|error| classify(error.codex_error_info.as_ref()?))
            != Some(kind)
        {
            return Err(Error::StaleRevision);
        }
        let root_turn = turn
            .root_turn_id
            .as_deref()
            .ok_or(Error::Unavailable)?
            .parse()
            .map_err(|_| Error::Unavailable)?;
        if self
            .connection
            .questions(&thread.id, None)?
            .iter()
            .any(|question| {
                matches!(
                    question.state,
                    QuestionState::Pending | QuestionState::Submitting | QuestionState::Uncertain
                )
            })
        {
            return Err(Error::Busy);
        }
        let Readiness::Ready(ready) = self
            .workflow_readiness(lead, &thread, Some(&failed_turn))
            .await?
        else {
            return Err(Error::Busy);
        };
        if ready.latest_user_turn_id.as_ref() != Some(&failed_turn)
            || ready.latest_user_entry_id.is_none()
        {
            return Err(Error::Unavailable);
        }
        if thread
            .model
            .as_ref()
            .is_some_and(|current| current != &ready.model)
            || thread
                .reasoning_effort
                .as_ref()
                .is_some_and(|current| current != &ready.effort)
        {
            return Err(Error::StaleRevision);
        }
        let usage = self.capacity(fresh).await?;
        if usage.account_hash().as_ref() != Some(&account) {
            return Err(Error::StaleRevision);
        }
        let capacity = usage.allowance(&ready.model).ok_or(Error::Busy)?;
        Ok((
            RecoveryAuthorization {
                episode,
                failed_turn,
                root_turn,
                kind,
                account,
                capacity,
                model_provider,
            },
            ready,
        ))
    }

    pub(super) async fn observe_exact_interrupt(
        &self,
        lead: LeadTarget,
        id: TurnId,
    ) -> Result<bool, Error> {
        let thread = self.retained_thread(&lead).await?;
        Ok(self
            .original_turn(&thread, &id)
            .await?
            .is_some_and(|turn| turn.status == TurnState::Interrupted))
    }

    pub(super) async fn active_managed_turn(
        &self,
        lead: &LeadTarget,
    ) -> Result<Option<TurnId>, Error> {
        let thread = self.verified_thread(lead).await?;
        match thread.status {
            ThreadState::Active { .. } => {}
            ThreadState::Idle => return Ok(None),
            _ => return Err(Error::Unavailable),
        }
        let latest = self.turns(&thread.id, None, false, 1, false).await?;
        latest
            .data
            .first()
            .filter(|turn| turn.status == TurnState::InProgress)
            .map(|turn| turn.id.parse().map_err(|_| Error::Unavailable))
            .transpose()
    }

    pub(super) async fn stop_exact_turn(
        &self,
        lead: LeadTarget,
        id: TurnId,
    ) -> Result<InterruptState, Error> {
        match self.active_managed_turn(&lead).await {
            Ok(Some(current)) if current == id => {}
            Ok(_) | Err(Error::Conflict | Error::Forbidden | Error::NotFound) => {
                return Ok(InterruptState::Rejected);
            }
            Err(_) => return Ok(InterruptState::Deferred),
        }
        let thread_id = lead.binding().identity().agent_session_id().as_str();
        match self
            .connection
            .interrupt(json!({"threadId":thread_id,"turnId":id.as_str()}))
            .await
        {
            Err(super::connection::CallError::BeforeSend(_)) => {
                return Ok(InterruptState::Deferred);
            }
            Err(super::connection::CallError::Denied(_)) => return Ok(InterruptState::Rejected),
            _ => {}
        }
        for delay in [0, 100, 250] {
            if delay != 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let Ok(found) = self.turns(thread_id, None, false, 1, false).await else {
                continue;
            };
            if found
                .data
                .first()
                .is_some_and(|turn| turn.id == id.as_str() && turn.status == TurnState::Interrupted)
            {
                return Ok(InterruptState::Interrupted);
            }
        }
        Ok(InterruptState::Uncertain)
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Usage {
    account_id: Option<String>,
    ordinary_usage_allowed: Option<bool>,
    rate_limits: Limit,
    rate_limits_by_limit_id: Option<BTreeMap<String, Limit>>,
}

impl Usage {
    pub(super) fn account_hash(&self) -> Option<ReportHash> {
        let id = self
            .account_id
            .as_deref()
            .filter(|id| !id.is_empty() && id.len() <= 256)?;
        Some(hash([b"codex-account", id.as_bytes()]))
    }

    pub(super) fn quota_episode(&self, failed: i64) -> Option<String> {
        let account = self.account_hash()?;
        let bucket = self
            .rate_limits
            .limit_id
            .as_deref()
            .filter(|id| !id.is_empty() && id.len() <= 128)?;
        let now = seconds()?;
        let mut exhausted = [
            self.rate_limits.primary.as_ref(),
            self.rate_limits.secondary.as_ref(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|window| {
            let reset = window.resets_at?;
            let duration = window.window_duration_mins?.checked_mul(60)?;
            (window.used_percent >= 100
                && duration > 0
                && reset > now
                && failed < reset
                && failed >= reset.checked_sub(duration)?)
            .then_some(reset)
        });
        let reset = exhausted.next()?;
        if exhausted.next().is_some_and(|other| other != reset) {
            return None;
        }
        Some(format!(
            "codex-quota:{}",
            hash([
                account.as_str().as_bytes(),
                bucket.as_bytes(),
                &reset.to_be_bytes()
            ])
        ))
    }

    fn allowance(&self, model: &str) -> Option<ReportHash> {
        if self.ordinary_usage_allowed != Some(true) {
            return None;
        }
        let account = self.account_hash()?;
        let mut exact = self
            .rate_limits_by_limit_id
            .iter()
            .flat_map(|list| list.values())
            .filter(|row| row.normal_model_slug.as_deref() == Some(model));
        let selected = match exact.next() {
            Some(selected) if exact.next().is_none() => selected,
            Some(_) => return None,
            None if self.rate_limits.normal_model_slug.as_deref() == Some(model)
                || self.rate_limits.normal_model_slug.is_none()
                    && self.rate_limits.limit_id.as_deref() == Some("codex") =>
            {
                &self.rate_limits
            }
            None => return None,
        };
        let bucket = selected
            .limit_id
            .as_deref()
            .filter(|id| !id.is_empty() && id.len() <= 128)?;
        if selected.spend_control_reached != Some(false) {
            return None;
        }
        let now = seconds()?;
        let mut boundaries = Vec::new();
        for window in [selected.primary.as_ref(), selected.secondary.as_ref()]
            .into_iter()
            .flatten()
        {
            let reset = window.resets_at?;
            let duration = window.window_duration_mins?;
            if reset <= now || duration <= 0 || !(0..100).contains(&window.used_percent) {
                return None;
            }
            boundaries.extend_from_slice(&reset.to_be_bytes());
            boundaries.extend_from_slice(&duration.to_be_bytes());
        }
        if boundaries.is_empty() {
            return None;
        }
        Some(hash([
            account.as_str().as_bytes(),
            bucket.as_bytes(),
            boundaries.as_slice(),
        ]))
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limit {
    limit_id: Option<String>,
    normal_model_slug: Option<String>,
    spend_control_reached: Option<bool>,
    primary: Option<Window>,
    secondary: Option<Window>,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    used_percent: i32,
    resets_at: Option<i64>,
    window_duration_mins: Option<i64>,
}

pub(super) fn classify(error: &CodexErrorInfo) -> Option<RecoveryKind> {
    match error {
        CodexErrorInfo::UsageLimitExceeded => Some(RecoveryKind::UsageLimit),
        CodexErrorInfo::ServerOverloaded
        | CodexErrorInfo::FlexUnavailable
        | CodexErrorInfo::PolicyCapacityUnavailable => Some(RecoveryKind::ModelCapacity),
        CodexErrorInfo::Unauthorized => Some(RecoveryKind::Access),
        CodexErrorInfo::Other => None,
    }
}

fn hash<const N: usize>(values: [&[u8]; N]) -> ReportHash {
    let mut digest = Sha256::new();
    for value in values {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value);
    }
    ReportHash::from_sha256(digest.finalize().into())
}
fn seconds() -> Option<i64> {
    i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}
