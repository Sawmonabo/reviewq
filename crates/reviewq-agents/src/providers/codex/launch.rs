use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::launch::{
    Invocation, LaunchCheck, LaunchCheckResult, LaunchInput, LaunchOutcome, LaunchProgress,
    ObservedLaunchSettings,
};
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{AgentLauncher, Model, SkillOption};
use reviewq_core::sessions::ObservedInput;
use reviewq_protocol::ids::DeliveryId;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::fs::AbsolutePath;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::Codex;
use super::connection::{CallError, Tools};
use super::delivery::turn_marker;
use super::session::Item;
use super::session::{Thread, ThreadState, canonical_cwd};

use crate::providers::codex::descriptor::DESCRIPTOR;

/// The first pause before sending a first turn refused as busy again; each later pause
/// doubles, up to `TURN_RETRY_LAST_PAUSE`.
const TURN_RETRY_PAUSE: Duration = Duration::from_millis(250);
const TURN_RETRY_LAST_PAUSE: Duration = Duration::from_secs(2);

/// How long a request that only helps, such as writing the conversation's name, may wait to
/// be written. It never holds the launch for long.
const ASIDE_LIMIT: Duration = Duration::from_secs(5);

/// How many conversations a launch starts at most, each after the one before it was given up
/// because ReviewQ's tools did not connect in it. A review never runs without them.
const TOOL_TRIES: u32 = 3;

/// The pause before the first conversation started again, longer by as much before each next.
/// Codex's own handshake tries end within about 1.3 seconds, so a burst of new connections
/// that refused them has passed by then.
const TOOL_RETRY_PAUSE: Duration = Duration::from_secs(1);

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

impl AgentLauncher for Codex {
    fn models(&self, _checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<Model>, Error>> {
        self.list_models()
    }

    fn skills(&self, checkout: AbsolutePath) -> BoxFuture<'_, Result<Vec<SkillOption>, Error>> {
        self.list_skills(checkout)
    }

    /// Codex runs the skill named beside the prompt, so the prompt is the arguments alone.
    fn skill_prompt(&self, _skill: &str, args: Option<&str>) -> String {
        args.unwrap_or_default().to_owned()
    }

    fn launch(&self, input: LaunchInput, progress: LaunchProgress) -> BoxFuture<'_, LaunchOutcome> {
        Box::pin(self.start_review(input, progress))
    }

    /// What the lead's conversation shows of the attempt: its first turn, or no turn at all.
    /// A check that names no lead cannot tell.
    fn check_launch(&self, check: LaunchCheck) -> BoxFuture<'_, Result<LaunchCheckResult, Error>> {
        Box::pin(async move {
            let Some(target) = check.target else {
                return Ok(LaunchCheckResult::Unknown);
            };
            if let Some(input) = self.launch_input(target.clone(), check.delivery).await? {
                return Ok(LaunchCheckResult::TurnStarted(input));
            }
            Ok(if self.never_turned(&target).await {
                LaunchCheckResult::NoTurn
            } else {
                LaunchCheckResult::Unknown
            })
        })
    }
}

impl Codex {
    async fn start_review(&self, input: LaunchInput, progress: LaunchProgress) -> LaunchOutcome {
        if canonical_cwd(input.checkout.root.as_path().to_owned())
            .await
            .as_ref()
            .ok()
            != Some(&input.checkout.root)
        {
            return LaunchOutcome::Rejected;
        }
        // A new thread reads Codex's config from disk, so ReviewQ's hooks are trusted first.
        let _ = self.approve_own_hooks().await;
        // Until the first turn is written, nothing of the review has reached Codex, so every
        // failure before it ends "never started" and the review can be launched again. A
        // conversation Codex made meanwhile holds no turn and is harmless: one left unknown
        // stays empty, and one registered stays a run of the review, as one the person opened
        // would.
        let StartedThread {
            thread,
            cwd,
            model,
            reasoning_effort,
        } = match self.start_thread(&input, &progress).await {
            Ok(started) => started,
            Err(result) => return result,
        };
        let Ok(thread_id) = thread.id.parse() else {
            return LaunchOutcome::NeverStarted;
        };
        let Ok(proof) = self.proof(thread, thread_id).await else {
            return LaunchOutcome::NeverStarted;
        };
        if proof.binding.cwd() != &input.checkout.root || cwd != input.checkout.root.as_path() {
            return LaunchOutcome::NeverStarted;
        }
        let observed = ObservedLaunchSettings {
            model: model.clone(),
            effort: reasoning_effort.clone(),
        };
        let Ok(lead) = progress.register(proof, Some(observed)).await else {
            return LaunchOutcome::NeverStarted;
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
            return LaunchOutcome::NeverStarted;
        }
        let thread_id = lead.binding().identity().agent_session_id();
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
        let _: Result<(Value, _), _> = self
            .connection
            .launch(
                "thread/name/set",
                json!({"threadId":thread_id.as_str(),"name":name}),
                progress.clone(),
                Some(Instant::now() + ASIDE_LIMIT),
            )
            .await;
        if !self
            .verified_thread(&lead)
            .await
            .is_ok_and(|thread| matches!(thread.status, ThreadState::Idle))
        {
            return LaunchOutcome::NeverStarted;
        }
        if !self
            .turns(thread_id.as_str(), None, true, 1, false)
            .await
            .is_ok_and(|page| page.data.is_empty())
        {
            return LaunchOutcome::NeverStarted;
        }
        let delivery = progress.id();
        let mut items = vec![json!({"type":"text","text":input.prompt(self),"text_elements":[]})];
        if let Invocation::Skill { skill, .. } = &input.invocation {
            items.push(json!({"type":"skill","name":skill.name,"path":skill.path.as_path()}));
        }
        let mut params = json!({
            "threadId":thread_id.as_str(), "input":items, "clientUserMessageId":delivery.as_str(),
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
            return LaunchOutcome::NeverStarted;
        }
        match self.launch_input(lead, delivery).await {
            Ok(Some(input)) => {
                if progress.record_observed_input(input).await.is_ok() {
                    LaunchOutcome::Confirmed
                } else {
                    LaunchOutcome::Uncertain
                }
            }
            // Codex answered the start with an error and the conversation shows no turn of it,
            // so the review did not start.
            Ok(None) if started == TurnStart::Refused => LaunchOutcome::NeverStarted,
            _ => LaunchOutcome::Uncertain,
        }
    }

    /// Starts the review's conversation and waits until Codex reported how ReviewQ's tools
    /// started in it, before anything registers it as a run, so a conversation given up never
    /// becomes one. A conversation whose tools failed to start keeps none for its whole life,
    /// so it is let go and another is started, up to `TOOL_TRIES` in all; a launch whose last
    /// try fails too never started. Only a reported failure, or a start reported with no end
    /// in time, counts as failed: a conversation Codex reported nothing of is used as it is,
    /// with one line in the journal. The launch holds its slot through this, and the load its
    /// place among the conversations loading (`connection::loads`). `Err` is how the launch
    /// ends without one.
    async fn start_thread(
        &self,
        input: &LaunchInput,
        progress: &LaunchProgress,
    ) -> Result<StartedThread, LaunchOutcome> {
        let mut params = json!({"cwd":input.checkout.root.as_path(),"ephemeral":false});
        if let Some(model) = &input.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &input.effort {
            params["config"] = json!({"model_reasoning_effort":effort});
        }
        let mut tries = 0;
        loop {
            tries += 1;
            let (started, tools): (StartedThread, _) = match self
                .connection
                .start_thread(params.clone(), progress.clone())
                .await
            {
                Ok(value) => value,
                // Nothing was sent: a busy ReviewQ, or a Codex daemon it could not reach, leaves
                // the launch to be started again, and any other refusal ends it.
                Err(
                    CallError::BeforeSend(Error::Busy | Error::Unavailable)
                    | CallError::Denied(Error::Busy),
                ) => {
                    return Err(LaunchOutcome::NotStarted);
                }
                Err(CallError::BeforeSend(_) | CallError::Denied(_)) => {
                    return Err(LaunchOutcome::Rejected);
                }
                Err(CallError::Remote(_) | CallError::Uncertain) => {
                    return Err(LaunchOutcome::NeverStarted);
                }
            };
            let thread = started.thread.id.clone();
            let reason = match tools {
                Tools::Ready => return Ok(started),
                Tools::Unreported(reason) => {
                    eprintln!(
                        "Codex reported nothing of ReviewQ's tools in conversation {thread} ({reason}); delivery {} goes on with it.",
                        progress.id()
                    );
                    return Ok(started);
                }
                Tools::Failed(reason) => reason,
            };
            eprintln!(
                "ReviewQ's tools did not connect in Codex conversation {thread} ({reason}), try {tries} of {TOOL_TRIES} for delivery {}.",
                progress.id()
            );
            // The conversation holds no turn, so Codex has written no history of it yet (it
            // does with the first turn), and it unloads the conversation once no connection
            // has subscribed to it for its unload delay.
            self.connection.let_go(&thread).await;
            if tries == TOOL_TRIES {
                return Err(LaunchOutcome::NeverStarted);
            }
            sleep(TOOL_RETRY_PAUSE * tries).await;
        }
    }

    /// Sends the review's first turn, `params`, within one deadline, `LONG` from now.
    /// A start that ReviewQ was too busy to send is known unsent, so it is sent again while
    /// time remains, and so a turn is never sent twice.
    async fn start_turn(&self, params: Value, progress: &LaunchProgress) -> TurnStart {
        let turn_by = Instant::now() + LONG;
        let mut pause = TURN_RETRY_PAUSE;
        loop {
            let started: Result<(Value, _), _> = self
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
                    CallError::BeforeSend(Error::Busy | Error::Unavailable)
                    | CallError::Denied(Error::Busy),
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
        if !DESCRIPTOR.owns(identity.provider()) || identity.agent_home() != &self.home {
            return false;
        }
        let Ok(thread) = self.read_thread(identity.agent_session_id()).await else {
            return false;
        };
        matches!(thread.status, ThreadState::Idle | ThreadState::NotLoaded)
            && self
                .turns(&thread.id, None, false, 1, false)
                .await
                .is_ok_and(|page| page.data.is_empty())
    }

    async fn launch_input(
        &self,
        lead: LeadTarget,
        id: DeliveryId,
    ) -> Result<Option<ObservedInput>, Error> {
        let identity = lead.binding().identity();
        if !DESCRIPTOR.owns(identity.provider()) || identity.agent_home() != &self.home {
            return Ok(None);
        }
        let thread = self.read_thread(identity.agent_session_id()).await?;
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

/// Whether Codex's own record shows that `turn` was started by the launch `delivery`, from the
/// trigger the request carried.
async fn proved_new_turn(
    lead: &LeadTarget,
    path: &Option<PathBuf>,
    turn: String,
    delivery: &DeliveryId,
) -> bool {
    let Some(path) = path.clone() else {
        return false;
    };
    matches!(
        crate::providers::codex::transcript::turns::codex_turn_started(
            lead.binding().clone(),
            path,
            turn,
            turn_marker(delivery)
        )
        .await,
        Ok(Some(true))
    )
}
