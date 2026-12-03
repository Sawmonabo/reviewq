use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::actor::{Actor, ActorScope};
use reviewq_core::providers::agents::identity::AgentIdentity;
use reviewq_core::providers::agents::provider::AgentQuestions;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::sessions::questions::{project, validate_request};
use reviewq_core::sessions::{ObservedAgentQuestion, QuestionAccess, QuestionAnswer, QuestionForm};
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::ids::{InputId, RunId, SessionKey, SubmissionId, TurnId};
use serde::Deserialize;

use super::error::{ApiBytes, ApiPath as Path, ApiQuery as Query};
use super::pages::{parse, success};
use super::{ApiError, Entry};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Address {
    request_id: Option<String>,
}

pub(super) async fn list(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<Address>,
) -> Result<Json<dto::FormsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    Ok(Json(
        read(
            &entry,
            actor,
            parse(&run)?,
            parse(&session)?,
            query.request_id,
        )
        .await?,
    ))
}

pub(super) async fn read(
    entry: &Entry,
    actor: Actor,
    run: RunId,
    session: SessionKey,
    request: Option<String>,
) -> Result<dto::FormsResponse, Error> {
    validate_request(request.as_deref())?;
    let stored = entry
        .core
        .transcripts()
        .session(actor.clone(), run.clone(), session.clone())
        .await?;
    let host = question_port(entry, stored.value.binding.identity());
    let mut forms = match host {
        Some(host) => {
            host.questions(
                QuestionAccess::new(actor.clone(), stored.value.clone(), entry.core.clone()),
                request.clone(),
            )
            .await?
        }
        None if stored.value.binding.identity().provider() == HostProvider::Codex => entry
            .core
            .sessions()
            .question_attempts(actor.clone(), stored.value.clone(), request.clone())
            .await?
            .into_iter()
            .map(|receipt| receipt.form())
            .collect(),
        None => Vec::new(),
    };
    if stored.value.binding.identity().provider() == HostProvider::Codex {
        let known = entry
            .core
            .sessions()
            .observed_agent_questions(actor.clone(), stored.value.clone(), request.clone())
            .await?;
        let observed = match entry
            .async_questions
            .async_questions(stored.value.clone(), known, request.clone())
            .await
        {
            Ok(observed) => observed,
            Err(_) if !forms.is_empty() => Vec::new(),
            Err(error) => return Err(error),
        };
        for form in observed {
            if let Some(prior) = forms.iter_mut().find(|prior| prior.request == form.request) {
                *prior = form;
            } else {
                forms.push(form);
            }
        }
        forms.sort_by_key(|form| {
            !matches!(
                form.state,
                QuestionState::Pending | QuestionState::Submitting
            )
        });
        forms.truncate(8);
    }
    let local_operator = matches!(actor.scope(), ActorScope::LocalOperator);
    let can_answer = entry.sends_allowed
        && host.is_some()
        && (stored.value.binding.identity().provider() == HostProvider::Codex || local_operator);
    if entry
        .core
        .transcripts()
        .session(actor, run.clone(), session.clone())
        .await?
        .value
        != stored.value
    {
        return Err(Error::StaleRevision);
    }
    let available = host.is_some() || !forms.is_empty();
    if available && request.is_some() && forms.is_empty() {
        return Err(Error::NotFound);
    }
    let items = forms
        .into_iter()
        .map(|form| {
            project(
                &entry.core,
                &run,
                &session,
                form,
                can_answer,
                local_operator,
            )
        })
        .collect::<Result<_, _>>()?;
    success(
        dto::Forms {
            run_id: run.clone(),
            session_key: session.clone(),
            available,
            items,
        },
        stored.cursor,
    )
}

pub(super) async fn answer(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session, request)): Path<(String, String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::AnswerResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input = serde_json::from_slice::<dto::Answer>(&bytes).map_err(|_| Error::InvalidRequest)?;
    Ok(Json(
        respond(
            &entry,
            actor,
            parse(&run)?,
            parse(&session)?,
            Submission {
                request,
                id: parse(input.submission_id.as_str())?,
                answers: input.answers,
                address: Some((
                    parse(input.turn_id.as_str())?,
                    parse(input.item_id.as_str())?,
                )),
            },
        )
        .await?,
    ))
}

pub(super) struct Submission {
    pub request: String,
    pub id: SubmissionId,
    pub answers: BTreeMap<String, dto::Values>,
    pub address: Option<(TurnId, InputId)>,
}

pub(super) async fn respond(
    entry: &Entry,
    actor: Actor,
    run: RunId,
    session: SessionKey,
    input: Submission,
) -> Result<dto::AnswerResponse, Error> {
    if !entry.sends_allowed {
        return Err(Error::Forbidden);
    }
    validate_request(Some(&input.request))?;
    let stored = entry
        .core
        .transcripts()
        .session(actor.clone(), run.clone(), session.clone())
        .await?;
    let identity = stored.value.binding.identity();
    let known = if identity.provider() == HostProvider::Codex {
        entry
            .core
            .sessions()
            .observed_agent_questions(
                actor.clone(),
                stored.value.clone(),
                Some(input.request.clone()),
            )
            .await?
            .pop()
    } else {
        if input.address.is_none() || !matches!(actor.scope(), ActorScope::LocalOperator) {
            return Err(Error::Forbidden);
        }
        None
    };
    let host = question_port(entry, identity).ok_or(Error::Unavailable)?;
    let answers = input
        .answers
        .into_iter()
        .map(|(id, value)| (id, value.answers))
        .collect();
    let local_operator = matches!(actor.scope(), ActorScope::LocalOperator);
    let answer = QuestionAnswer::new(
        input.request,
        input.id,
        answers,
        QuestionAccess::new(actor.clone(), stored.value, entry.core.clone()),
        input.address,
    );
    let form = match known {
        Some(evidence) => respond_async(entry, actor, answer, evidence).await?,
        None => host.answer_question(answer).await?,
    };
    success(
        project(&entry.core, &run, &session, form, true, local_operator)?,
        stored.cursor,
    )
}

async fn respond_async(
    entry: &Entry,
    actor: Actor,
    answer: QuestionAnswer,
    evidence: ObservedAgentQuestion,
) -> Result<QuestionForm, Error> {
    answer.check_address(
        &evidence.key.request,
        &evidence.key.turn,
        &evidence.key.item,
    )?;
    let digest = answer.digest()?;
    let session = answer.session().clone();
    if let Some(state) = entry
        .core
        .sessions()
        .replay_agent_answer(
            actor.clone(),
            session.clone(),
            answer.submission.clone(),
            answer.request.clone(),
            digest,
        )
        .await?
    {
        let bare = evidence.form(state);
        let form = entry
            .async_questions
            .async_questions(session, vec![evidence], Some(answer.request))
            .await
            .ok()
            .and_then(|mut forms| forms.pop())
            .unwrap_or(bare);
        return Ok(QuestionForm { state, ..form });
    }
    let mut form = entry
        .async_questions
        .prove_async_question(session.clone(), evidence.clone())
        .await?
        .ok_or(Error::Unavailable)?;
    if form.state != QuestionState::Pending {
        return Err(Error::PreconditionFailed);
    }
    let body = answer.async_body(&form)?;
    form.state = entry
        .core
        .sessions()
        .admit_agent_answer(actor, session, answer.submission, evidence, body, digest)
        .await?;
    Ok(form)
}

fn question_port<'a>(entry: &'a Entry, identity: &AgentIdentity) -> Option<&'a dyn AgentQuestions> {
    let port: &dyn AgentQuestions = match identity.provider() {
        HostProvider::Codex => entry.host.as_deref()?,
        HostProvider::Claude => entry.claude.as_deref()?,
    };
    port.supports_questions(identity).then_some(port)
}
