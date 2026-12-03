//! `answer_agent_question`, whose body is still the transport's.

use reviewq_agents::tools::managing::{CHOICE_RUNS, alternatives, dashboard, run_summary};
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::queue::resolve::{self as targets, ResolvedReview, resolve};
use reviewq_core::sessions::Submission;
use reviewq_protocol::tools::managing::AnswerAgentQuestion;
use serde_json::{Value, json};

use super::services;
use crate::entry::Entry;
use crate::entry::pages::parse;

/// `answer_agent_question`: answers a question of the session the call names, or of the only
/// run's lead.
pub(super) async fn answer(
    entry: &Entry,
    actor: Actor,
    args: AnswerAgentQuestion,
) -> Result<Value, Error> {
    let tools = services(entry);
    let (review, target_session) =
        match resolve(&entry.core, &entry.source, &actor, &args.target).await? {
            ResolvedReview::Review(id, session) => (id, session),
            ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
        };
    let session = targets::session(
        target_session,
        args.session_key.as_ref().map(|key| key.as_str()),
    )?;
    let (run, session) = if let Some(session) = session {
        let run = entry
            .core
            .sessions()
            .run_for_session(actor.clone(), review.clone(), session.clone())
            .await?;
        (run, session)
    } else {
        let choices = entry
            .core
            .queue()
            .management_runs(actor.clone(), review.clone(), 0, CHOICE_RUNS)
            .await?
            .value;
        if choices.total > 1 {
            let choices: Vec<_> = choices
                .runs
                .iter()
                .map(|run| run_summary(tools, &review, run))
                .collect();
            return Ok(
                json!({"state":"ambiguous","choices":choices,"dashboard":dashboard(tools,&review,None)}),
            );
        }
        let selected = choices.runs.into_iter().next().ok_or(Error::NotFound)?;
        (selected.run_id, selected.lead_session_key)
    };
    let result = entry
        .core
        .sessions()
        .answer_question(
            actor,
            run,
            session,
            Submission {
                request: args.request_id.as_str().to_owned(),
                id: parse(args.submission_id.as_str())?,
                answers: args.answers,
                address: None,
            },
            &entry.transcripts,
            entry.sends_allowed,
        )
        .await?;
    serde_json::to_value(result.value).map_err(|_| Error::Internal)
}
