//! `get_review`, whose body is still the transport's.

use reviewq_agents::tools::managing::reviews::{offset_page, versions};
use reviewq_agents::tools::managing::{
    alternatives, dashboard_session, list_limit, run_summary, selection, unsaved_status,
};
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::launch::{LaunchFound, project_receipt};
use reviewq_core::queue::project_review;
use reviewq_core::queue::resolve::{self as targets, ResolvedReview, resolve};
use reviewq_core::sessions::messages::{project, recorded_state};
use reviewq_protocol::ids::{RunId, SessionKey, SubmissionId};
use reviewq_protocol::tools::managing::{GetReview, ReportRead};
use serde_json::{Value, json};

use super::services;
use crate::entry::Entry;
use crate::entry::pages::parse;

/// `get_review`: a review with its runs, and for the selected run its sessions, report,
/// questions, action, message delivery and recovery.
pub(super) async fn get(entry: &Entry, actor: Actor, args: GetReview) -> Result<Value, Error> {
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
    let limit = list_limit(args.limit)?;
    let offset = args.offset.unwrap_or(0);
    let launch = if let Some(id) = args.launch_submission_id {
        let submission: SubmissionId = parse(id.as_str())?;
        Some(
            match entry
                .core
                .launch()
                .find(&entry.launch, actor.clone(), &review, &submission)
                .await?
            {
                LaunchFound::Saved(stored) => serde_json::to_value(project_receipt(stored.value)?)
                    .map_err(|_| Error::Internal)?,
                LaunchFound::Unsaved(unsaved) => {
                    json!({"status": unsaved_status(unsaved)})
                }
            },
        )
    } else {
        None
    };
    let selected = selection(tools, &actor, review.clone(), session).await?;
    let question_id = args.question_id.map(|id| id.as_str().to_owned());
    let (report, questions, action, sessions, recovery, delivery) = if let Some((run, session)) =
        &selected
    {
        let detail = entry
            .core
            .sessions()
            .run_detail(
                actor.clone(),
                run.clone(),
                args.session_cursor.as_ref().map(|id| id.as_str()),
                list_limit(args.session_limit)?,
            )
            .await?
            .value;
        let lead: SessionKey = parse(detail.lead_session_key.as_str())?;
        let recovery = entry
            .core
            .sessions()
            .recovery(actor.clone(), run.clone(), lead.clone())
            .await?
            .data;
        let delivery = if let Some(submission) = args.message_submission_id {
            let stored = entry
                .core
                .sessions()
                .receipt(
                    actor.clone(),
                    run.clone(),
                    lead.clone(),
                    parse(submission.as_str())?,
                )
                .await?;
            json!({"receipt":project(stored)?.data})
        } else {
            let last = entry
                .core
                .sessions()
                .read_messages(actor.clone(), run.clone(), lead, None, 1)
                .await?
                .value
                .items
                .into_iter()
                .next();
            last.map_or(Value::Null, |value| json!({
                "submissionId":value.submission_id.as_str(),
                "state": recorded_state(value.state),
                "serviceAdmitted":value.service_admitted,
                "updatedAt":reviewq_protocol::timestamp::Timestamp::from_unix_milliseconds(value.updated_at_ms),
                "outcomeDetail":value.outcome_detail,
            }))
        };
        let report = read_report(entry, actor.clone(), run.clone(), args.report).await?;
        let questions = entry
            .core
            .sessions()
            .questions(
                actor.clone(),
                run.clone(),
                session.clone(),
                question_id,
                &entry.transcripts,
                entry.sends_allowed,
            )
            .await?
            .value;
        let action = entry
            .core
            .actions()
            .current(actor.clone(), run.clone())
            .await?
            .value;
        (
            report,
            Some(questions),
            action,
            Some(detail.sessions),
            recovery,
            delivery,
        )
    } else {
        if args.report.is_some()
            || question_id.is_some()
            || args.session_cursor.is_some()
            || args.message_submission_id.is_some()
        {
            return Err(Error::NotFound);
        }
        (Value::Null, None, None, None, None, Value::Null)
    };
    let followups = entry
        .core
        .followups()
        .enrollment(actor.clone(), review.clone())
        .await?
        .value;
    let page = entry
        .core
        .queue()
        .management_runs(actor, review.clone(), offset, limit)
        .await?
        .value;
    let runs: Vec<Value> = page
        .runs
        .iter()
        .map(|run| run_summary(tools, &review, run))
        .collect();
    let active = entry.source.current().await?;
    if active.revision != page.settings {
        return Err(Error::StaleRevision);
    }
    let sync = reviewq_core::queue::queue_sync(&active, page.sync);
    let item = project_review(&page.item)?;
    offset_page(&runs, offset, page.total, |runs, next| {
        json!({
            "review": item,
            "runs":runs, "total":page.total,
            "nextOffset": next,
            "lastSyncAt":sync.last_success_at, "syncFailed":sync.error.is_some(),
            "dashboard":dashboard_session(tools,&review,selected.as_ref().map(|(run,_)|run),
                selected.as_ref().map(|(_,key)|key)),
            "selectedSessionKey": selected.as_ref().map(|(_, key)| key.as_str()),
            "launch": launch,
            "questions": questions,
            "report": report,
            "followups": followups,
            "action": action,
            "sessions": sessions,
            "delivery": delivery,
            "recovery": recovery,
        })
    })
}

async fn read_report(
    entry: &Entry,
    actor: Actor,
    run: RunId,
    report: Option<ReportRead>,
) -> Result<Value, Error> {
    match report.unwrap_or(ReportRead::Summary { receipt_id: None }) {
        ReportRead::Summary { receipt_id } => {
            let receipt = receipt_id.map(|id| parse(id.as_str())).transpose()?;
            let stored = entry
                .core
                .reports()
                .read_version(actor, run, receipt, false)
                .await?;
            Ok(json!({"kind":"summary","value":stored.value}))
        }
        ReportRead::Section {
            receipt_id,
            offset,
            characters,
        } => {
            let receipt = receipt_id.map(|id| parse(id.as_str())).transpose()?;
            let stored = entry
                .core
                .reports()
                .read_section(
                    actor,
                    run,
                    receipt,
                    offset.map_or(0, |size| size.get()),
                    characters.unwrap_or(6000),
                )
                .await?;
            Ok(json!({"kind":"section","value":stored.value}))
        }
        ReportRead::Versions { cursor, limit } => {
            versions(services(entry), actor, run, cursor, limit).await
        }
    }
}
