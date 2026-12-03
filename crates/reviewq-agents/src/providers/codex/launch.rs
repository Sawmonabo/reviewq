use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::launch::{
    Invocation, LaunchAsk, LaunchCheck, LaunchHandOver, LaunchInput, LaunchOutcome, LaunchProgress,
    LaunchRead, ObservedLaunchSettings,
};
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{AgentLauncher, Model, SkillOption};
use reviewq_core::sessions::arrival::from_reply;
use reviewq_core::sessions::{
    AgentReply, Arrival, ArrivedInput, NextRead, NoProofCause, SettleRead,
};
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::ids::DeliveryId;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::fs::AbsolutePath;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::Codex;
use super::connection::{CallError, Tools};
use super::delivery::reply;
use super::session::Item;
use super::session::{Thread, ThreadState, canonical_cwd};

use crate::providers::codex::descriptor::DESCRIPTOR;
use crate::providers::codex::transcript::turns::codex_first_turn;

#[cfg(test)]
mod tests;

/// The first pause before sending a first turn refused as busy again; each later pause
/// doubles, up to `TURN_RETRY_LAST_PAUSE`.
const TURN_RETRY_PAUSE: Duration = Duration::from_millis(250);
const TURN_RETRY_LAST_PAUSE: Duration = Duration::from_secs(2);

/// How long a request that only helps, such as writing the conversation's name, may wait to
/// be written. It never holds the launch for long.
const ASIDE_LIMIT: Duration = Duration::from_secs(5);

/// How long a launch waits for its first turn's reply before it hands the attempt to the
/// settling task, which keeps the reply and reads Codex's record.
const HAND_OVER_AFTER: Duration = Duration::from_secs(5);

/// How many conversations a launch starts at most, each after the one before it was given up
/// because ReviewQ's tools did not connect in it. A review never runs without them.
const TOOL_TRIES: u32 = 3;

/// The pause before the first conversation started again, longer by as much before each next.
/// Codex's own handshake tries end within about 1.3 seconds, so a burst of new connections
/// that refused them has passed by then.
const TOOL_RETRY_PAUSE: Duration = Duration::from_secs(1);

/// How sending the review's first turn ended.
enum TurnStart {
    /// It was never written to Codex.
    Unsent,
    /// It was written: its reply, or `AgentReply::None` at the connection's end, and the
    /// server process that holds it.
    Written {
        reply: BoxFuture<'static, AgentReply>,
        server: Option<ProcessIdentity>,
    },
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

    /// What Codex's record shows of a launch the settling task holds: the arrival rule's
    /// result for its first turn, or, for a launch the upgrade found open, its conversation's
    /// first turn.
    fn settle_launch(&self, check: LaunchCheck) -> BoxFuture<'_, LaunchRead> {
        Box::pin(async move {
            let Some(target) = check.target else {
                return LaunchRead::Absent { empty: false };
            };
            match check.ask {
                LaunchAsk::Rule(read) => {
                    let mut next = read.next.clone();
                    let arrival = self
                        .arrival(&target, &check.delivery, *read, &mut next)
                        .await;
                    LaunchRead::Arrival(arrival, Box::new(next))
                }
                LaunchAsk::Converted => self.first_turn(&target, &check.delivery).await,
                LaunchAsk::Listed => LaunchRead::Absent { empty: false },
            }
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
        // The server that holds the conversation, whose end ends the watch of a first turn
        // nothing proves.
        let server = self
            .connection
            .served()
            .and_then(|served| served.server.process.clone());
        let registered = server.clone();
        let Ok(lead) = progress.register(proof, Some(observed), server).await else {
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
        // Taken before the write, so no turn the conversation finished before it holds the
        // launch's input.
        let written_at_ms = unix_millis();
        let TurnStart::Written { mut reply, server } =
            self.start_turn(params, &progress, registered).await
        else {
            return LaunchOutcome::NeverStarted;
        };
        let read = SettleRead {
            turn: None,
            server,
            watching: false,
            latest_only: true,
            written_at_ms,
            next: NextRead::default(),
        };
        match tokio::time::timeout(HAND_OVER_AFTER, &mut reply).await {
            Ok(replied) => self.first_look(&lead, &delivery, read, replied).await,
            // The reply is late: the settling task keeps it, and the launch gives its slot back.
            Err(_) => LaunchOutcome::Handed(Box::new(LaunchHandOver::Written {
                reply: Some(reply),
                read: Box::new(SettleRead {
                    latest_only: false,
                    ..read
                }),
            })),
        }
    }

    /// The arrival rule's first look at a first turn whose reply came in time: Codex's record
    /// read at once. A look that cannot decide yet hands the attempt to the settling task.
    async fn first_look(
        &self,
        lead: &LeadTarget,
        delivery: &DeliveryId,
        mut read: SettleRead,
        replied: AgentReply,
    ) -> LaunchOutcome {
        match from_reply(None, &replied) {
            Some(Arrival::Arrived { input, .. }) => return LaunchOutcome::Arrived(input),
            Some(Arrival::Pending { turn }) => read.turn = turn,
            _ => {
                if let AgentReply::Error(error) = replied {
                    read.next.reply = Some(error);
                }
            }
        }
        let later = |read: SettleRead| SettleRead {
            latest_only: false,
            ..read
        };
        let mut next = read.next.clone();
        let arrival = self.arrival(lead, delivery, read.clone(), &mut next).await;
        // The settling task's reads go on from where this one got.
        read.next = next;
        match arrival {
            Arrival::Arrived { input, .. } => LaunchOutcome::Arrived(input),
            Arrival::Retry { .. } => LaunchOutcome::NotStarted,
            Arrival::Refused { .. }
            | Arrival::NoProof {
                cause: NoProofCause::ServerGone,
                ..
            } => LaunchOutcome::NeverStarted,
            Arrival::NoProof { .. } => LaunchOutcome::Unproved(Box::new(later(read))),
            Arrival::Pending { turn } => {
                read.turn = turn.or(read.turn);
                LaunchOutcome::Handed(Box::new(LaunchHandOver::Written {
                    reply: None,
                    read: Box::new(later(read)),
                }))
            }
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

    /// Sends the review's first turn, `params`, written within one deadline, `LONG` from now.
    /// A start that ReviewQ was too busy to send is known unsent, so it is sent again while
    /// time remains, and so a turn is never sent twice. Once written, its reply has no
    /// deadline: it comes, or the connection ends.
    async fn start_turn(
        &self,
        params: Value,
        progress: &LaunchProgress,
        server: Option<ProcessIdentity>,
    ) -> TurnStart {
        let turn_by = Instant::now() + LONG;
        let mut pause = TURN_RETRY_PAUSE;
        loop {
            let outstanding = self.connection.outstanding(progress.id());
            let started = self
                .connection
                .submit_launch(params.clone(), progress.clone(), turn_by)
                .await;
            match started {
                Ok(sent) => {
                    let server = sent.session.server.process.clone().or(server);
                    return TurnStart::Written {
                        reply: Box::pin(reply(sent, outstanding)),
                        server,
                    };
                }
                Err(
                    CallError::BeforeSend(Error::Busy | Error::Unavailable)
                    | CallError::Denied(Error::Busy),
                ) if Instant::now() + pause < turn_by => {
                    drop(outstanding);
                    sleep(pause).await;
                    pause = (pause * 2).min(TURN_RETRY_LAST_PAUSE);
                }
                Err(CallError::BeforeSend(_) | CallError::Denied(_)) => return TurnStart::Unsent,
                // Taken to be written, with no reply to come here, by the server that holds the
                // conversation.
                Err(CallError::Remote(_) | CallError::Uncertain) => {
                    return TurnStart::Written {
                        reply: Box::pin(async move {
                            drop(outstanding);
                            AgentReply::None
                        }),
                        server: server.clone(),
                    };
                }
            }
        }
    }

    /// The one read of a launch the upgrade found open: its conversation's first turn from
    /// Codex, with its entry when the turn holds the attempt's input; else, when Codex cannot be
    /// asked or gives no usable answer, from the conversation's rollout. A conversation Codex
    /// shows idle with no turn at all, or with no rollout, is empty; a rollout that cannot be
    /// read shows nothing.
    async fn first_turn(&self, lead: &LeadTarget, delivery: &DeliveryId) -> LaunchRead {
        let identity = lead.binding().identity();
        if !DESCRIPTOR.owns(identity.provider()) || identity.agent_home() != &self.home {
            return LaunchRead::Absent { empty: false };
        }
        if let Ok(thread) = self.read_thread(identity.agent_session_id()).await
            && let Ok(page) = self.turns(&thread.id, None, true, 1, true).await
        {
            match page.data.into_iter().next() {
                Some(turn) => {
                    if let Ok(turn_id) = turn.id.parse() {
                        let entry_id = turn.items.into_iter().find_map(|item| match item {
                            Item::UserMessage {
                                id,
                                client_id: Some(marker),
                                ..
                            } if marker == delivery.as_str() => id.parse().ok(),
                            _ => None,
                        });
                        return LaunchRead::Turn(ArrivedInput { turn_id, entry_id });
                    }
                }
                None if matches!(thread.status, ThreadState::Idle | ThreadState::NotLoaded) => {
                    return LaunchRead::Absent { empty: true };
                }
                None => {}
            }
        }
        match codex_first_turn(lead.binding().clone()).await {
            Ok(Some(turn)) => match turn.parse() {
                Ok(turn_id) => LaunchRead::Turn(ArrivedInput {
                    turn_id,
                    entry_id: None,
                }),
                Err(_) => LaunchRead::Absent { empty: false },
            },
            Ok(None) => LaunchRead::Absent { empty: true },
            Err(_) => LaunchRead::Absent { empty: false },
        }
    }
}
