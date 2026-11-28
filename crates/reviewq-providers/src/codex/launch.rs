use std::path::PathBuf;
use std::time::Duration;

use reviewq_app::access::{AppError, AppFuture};
use reviewq_app::hosts::ObservedInput;
use reviewq_app::launch::{
    Invocation, LaunchInput, LaunchProgress, LaunchReadback, NativeLaunchResult, NativeLauncher,
    ObservedLaunchSettings,
};
use reviewq_app::wait;
use reviewq_domain::identity::DeliveryId;
use reviewq_domain::session::{HostProvider, LeadTarget};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::Codex;
use super::connection::CallError;
use super::delivery::proved_new_turn;
use super::history::Item;
use super::session::{Thread, ThreadStatus, canonical_cwd};

/// The first pause before sending a first turn refused as busy again; each later pause
/// doubles, up to `TURN_RETRY_LAST_PAUSE`.
const TURN_RETRY_PAUSE: Duration = Duration::from_millis(250);
const TURN_RETRY_LAST_PAUSE: Duration = Duration::from_secs(2);

/// How long the conversation's name may wait to be written. The name only helps the person
/// find the conversation, so it never holds the launch for long.
const NAME_LIMIT: Duration = Duration::from_secs(5);

/// How sending the review's first turn ended.
#[derive(Clone, Copy, Eq, PartialEq)]
enum TurnStart {
    /// It was never written to Codex.
    Unsent,
    /// Codex answered it with an error.
    Refused,
    /// Codex took it, or its reply did not come.
    MaybeSent,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartedThread {
    thread: Thread,
    cwd: PathBuf,
    model: String,
    reasoning_effort: Option<String>,
}

impl NativeLauncher for Codex {
    fn launch(
        &self,
        input: LaunchInput,
        progress: LaunchProgress,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = NativeLaunchResult> + Send + '_>> {
        Box::pin(self.start_review(input, progress))
    }

    fn reconcile(
        &self,
        target: LeadTarget,
        id: DeliveryId,
    ) -> AppFuture<'_, LaunchReadback<ObservedInput>> {
        Box::pin(async move {
            if let Some(input) = self.launch_input(target.clone(), id).await? {
                return Ok(LaunchReadback::Started(input));
            }
            Ok(if self.never_turned(&target).await {
                LaunchReadback::NeverStarted
            } else {
                LaunchReadback::Unknown
            })
        })
    }
}

impl Codex {
    async fn start_review(
        &self,
        input: LaunchInput,
        progress: LaunchProgress,
    ) -> NativeLaunchResult {
        if canonical_cwd(input.checkout.root.as_path().to_owned())
            .await
            .as_ref()
            .ok()
            != Some(&input.checkout.root)
        {
            return NativeLaunchResult::Rejected;
        }
        // A new thread reads Codex's config from disk, so ReviewQ's hooks are trusted first.
        let _ = self.approve_own_hooks().await;
        // Until the first turn is written, nothing of the review has reached Codex, so every
        // failure before it ends "never started" and the review can be launched again. A
        // conversation Codex made meanwhile holds no turn and is harmless: one left unknown
        // stays empty, and one registered stays a run of the review, as one the person opened
        // would.
        let mut params = json!({"cwd":input.checkout.root.as_path(),"ephemeral":false});
        if let Some(model) = &input.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &input.effort {
            params["config"] = json!({"model_reasoning_effort":effort});
        }
        let StartedThread {
            thread,
            cwd,
            model,
            reasoning_effort,
        } = match self
            .connection
            .launch("thread/start", params, progress.clone(), None)
            .await
        {
            Ok(value) => value,
            // Nothing was sent: a busy ReviewQ leaves the launch to be started again, and any
            // other refusal ends it.
            Err(CallError::BeforeSend(AppError::Busy) | CallError::Denied(AppError::Busy)) => {
                return NativeLaunchResult::NotStarted;
            }
            Err(CallError::BeforeSend(_) | CallError::Denied(_)) => {
                return NativeLaunchResult::Rejected;
            }
            Err(CallError::Remote(_) | CallError::Uncertain) => {
                return NativeLaunchResult::NeverStarted;
            }
        };
        let Ok(native) = thread.id.parse() else {
            return NativeLaunchResult::NeverStarted;
        };
        let Ok(proof) = self.proof(thread, native).await else {
            return NativeLaunchResult::NeverStarted;
        };
        if proof.binding.cwd() != &input.checkout.root || cwd != input.checkout.root.as_path() {
            return NativeLaunchResult::NeverStarted;
        }
        let observed = ObservedLaunchSettings {
            model: model.clone(),
            effort: reasoning_effort.clone(),
        };
        let Ok(lead) = progress.register(proof, Some(observed)).await else {
            return NativeLaunchResult::NeverStarted;
        };
        if model.is_empty()
            || input
                .model
                .as_ref()
                .is_some_and(|expected| expected != &model)
            || input
                .effort
                .as_ref()
                .is_some_and(|expected| reasoning_effort.as_ref() != Some(expected))
        {
            return NativeLaunchResult::NeverStarted;
        }
        let native = lead.binding().identity().native_id();
        let name: String = format!(
            "{}!{} {}",
            input.source.project_path,
            input.source.identity.iid(),
            input.source.title
        )
        .chars()
        .filter(|character| !character.is_control())
        .take(160)
        .collect();
        // The name only helps the person find the conversation, so a launch goes on without it.
        let _: Result<Value, _> = self
            .connection
            .launch(
                "thread/name/set",
                json!({"threadId":native.as_str(),"name":name}),
                progress.clone(),
                Some(Instant::now() + NAME_LIMIT),
            )
            .await;
        if !self
            .verified_thread(&lead)
            .await
            .is_ok_and(|thread| matches!(thread.status, ThreadStatus::Idle))
        {
            return NativeLaunchResult::NeverStarted;
        }
        if !self
            .turns(native.as_str(), None, true, 1, false)
            .await
            .is_ok_and(|page| page.data.is_empty())
        {
            return NativeLaunchResult::NeverStarted;
        }
        let delivery = progress.id();
        let mut items = vec![json!({"type":"text","text":input.prompt(),"text_elements":[]})];
        if let Invocation::Skill { skill, .. } = &input.invocation {
            items.push(json!({"type":"skill","name":skill.name,"path":skill.path.as_path()}));
        }
        let mut params = json!({
            "threadId":native.as_str(), "input":items, "clientUserMessageId":delivery.as_str(),
            "turnTrigger":format!("reviewq:{delivery}"),
        });
        if let Some(model) = input.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = input.effort {
            params["effort"] = json!(effort);
        }
        let started = self.start_turn(params, &progress).await;
        if started == TurnStart::Unsent {
            return NativeLaunchResult::NeverStarted;
        }
        match self.launch_input(lead, delivery).await {
            Ok(Some(input)) => {
                if progress.record_observed_input(input).await.is_ok() {
                    NativeLaunchResult::Confirmed
                } else {
                    NativeLaunchResult::Uncertain
                }
            }
            // Codex answered the start with an error and the conversation shows no turn of it,
            // so the review did not start.
            Ok(None) if started == TurnStart::Refused => NativeLaunchResult::NeverStarted,
            _ => NativeLaunchResult::Uncertain,
        }
    }

    /// Sends the review's first turn, `params`, within one deadline, `wait::LONGEST` from now.
    /// A start that ReviewQ was too busy to send is known unsent, so it is sent again while
    /// time remains, and so a turn is never sent twice.
    async fn start_turn(&self, params: Value, progress: &LaunchProgress) -> TurnStart {
        let turn_by = Instant::now() + wait::LONGEST;
        let mut pause = TURN_RETRY_PAUSE;
        loop {
            let started: Result<Value, _> = self
                .connection
                .launch(
                    "turn/start",
                    params.clone(),
                    progress.clone(),
                    Some(turn_by),
                )
                .await;
            match started {
                Err(
                    CallError::BeforeSend(AppError::Busy | AppError::Unavailable)
                    | CallError::Denied(AppError::Busy),
                ) if Instant::now() + pause < turn_by => {
                    sleep(pause).await;
                    pause = (pause * 2).min(TURN_RETRY_LAST_PAUSE);
                }
                Err(CallError::BeforeSend(_) | CallError::Denied(_)) => return TurnStart::Unsent,
                Err(CallError::Remote(_)) => return TurnStart::Refused,
                Ok(_) | Err(CallError::Uncertain) => return TurnStart::MaybeSent,
            }
        }
    }

    /// Whether the conversation of `lead` holds no turn at all, so the review's first turn
    /// never reached it: one idle, or not loaded since Codex restarted, that lists no turn.
    /// Codex 0.172 lists the turns of a saved conversation without loading it. A conversation
    /// Codex cannot read, including one it has no record of, or that holds any turn, tells
    /// nothing: when Codex first saves a conversation is not settled, so a missing record is
    /// never taken to mean the turn did not arrive.
    async fn never_turned(&self, lead: &LeadTarget) -> bool {
        let identity = lead.binding().identity();
        if identity.provider() != HostProvider::Codex || identity.profile() != &self.profile {
            return false;
        }
        let Ok(thread) = self.read_thread(identity.native_id()).await else {
            return false;
        };
        matches!(thread.status, ThreadStatus::Idle | ThreadStatus::NotLoaded)
            && self
                .turns(&thread.id, None, false, 1, false)
                .await
                .is_ok_and(|page| page.data.is_empty())
    }

    async fn launch_input(
        &self,
        lead: LeadTarget,
        id: DeliveryId,
    ) -> Result<Option<ObservedInput>, AppError> {
        let identity = lead.binding().identity();
        if identity.provider() != HostProvider::Codex || identity.profile() != &self.profile {
            return Ok(None);
        }
        let thread = self.read_thread(identity.native_id()).await?;
        if thread.cwd != lead.binding().cwd().as_path()
            && canonical_cwd(thread.cwd.clone()).await.as_ref().ok() != Some(lead.binding().cwd())
        {
            return Ok(None);
        }
        let mut turns = self.turns(&thread.id, None, true, 1, true).await?;
        let Some(turn) = turns.data.pop() else {
            return Ok(None);
        };
        let Some(entry) = turn.items.into_iter().find_map(|item| match item {
            Item::UserMessage {
                id: entry,
                client_id: Some(marker),
                ..
            } if marker == id.as_str() => Some(entry),
            _ => None,
        }) else {
            return Ok(None);
        };
        let (Ok(turn_id), Ok(entry_id)) = (turn.id.parse(), entry.parse()) else {
            return Ok(None);
        };
        if !proved_new_turn(&lead, &thread.path, turn.id, &id).await {
            return Ok(None);
        }
        Ok(Some(ObservedInput { turn_id, entry_id }))
    }
}
