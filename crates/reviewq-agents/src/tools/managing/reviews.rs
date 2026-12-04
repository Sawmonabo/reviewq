//! The managing tools that read reviews and their published reports: `search_reviews`,
//! `get_review`, `get_findings`, the version list `get_review` reads with `report.kind`
//! `versions`, and the offset and cursor pages they answer with. Each reads through the read
//! the browser uses, so the actor's scope is the browser's. A page is encoded once for each
//! length tried while it is fitted, and the text that fits is the result.

use reviewq_core::actor::Actor;
use reviewq_core::launch::{LaunchFound, project_receipt};
use reviewq_core::page_fit::fit_page;
use reviewq_core::queue::{ManagementFilter, project_review, queue_sync};
use reviewq_core::reports::{
    Collection, ContextKey, ContextPosition, ContextRequest, FindingSelection, HistoryPosition,
    PageLimit, PublishedFinding,
};
use reviewq_core::sessions::messages;
use reviewq_core::{Error, Result};
use reviewq_protocol::api::queue::MergeRequestRow;
use reviewq_protocol::api::reports::{
    FindingBasis, FindingConclusion, FindingKind, FindingLocation, ReportReference, Severity,
};
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::{ReceiptId, RunId, SessionKey, SubmissionId};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_protocol::tools::managing::{
    FindingState, GetFindings, GetReview, ReportRead, ReviewFilter, SearchReviews,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use super::{
    DEFAULT_FINDINGS, DEFAULT_VERSIONS, ListedRun, Services, dashboard, dashboard_session, encoded,
    list_limit, measured, page_limit, run_summary, select, selection, target, unsaved_status,
};
use crate::mcp::server::fits;
use crate::tools::parse;

/// Where the next page of findings starts: the version the first page read, so a newer
/// version published meanwhile does not shift the list, and the last finding returned.
#[derive(Deserialize, Serialize)]
struct FindingsCursor {
    receipt: String,
    hash: String,
    revision: u64,
    after: String,
}

/// A page of `get_findings`: the run and session read, the version the findings belong to,
/// none when nothing is published, and where the next page starts.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FindingsPage<'a> {
    run_id: &'a str,
    session_key: &'a str,
    report: Option<&'a ReportVersion<'a>>,
    findings: Vec<&'a FindingReply>,
    next_cursor: Option<String>,
}

/// A published version a page of findings belongs to.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportVersion<'a> {
    receipt_id: &'a str,
    sha256: &'a str,
}

/// One finding as `get_findings` returns it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FindingReply {
    finding_id: String,
    title: String,
    severity: Severity,
    blocking: bool,
    kind: FindingKind,
    state: &'static str,
    outcome: Option<OutcomeReply>,
    user_decision: Option<DecisionReply>,
    locations: Vec<FindingLocation>,
    issue: Option<String>,
    consequence: String,
    evidence: FindingBasis,
    proposed_comment: Option<String>,
    reply_to_note: Option<String>,
    card: Option<CardReply>,
}

/// The outcome a version records for a finding.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeReply {
    conclusion: FindingConclusion,
    reason: String,
    checked_sha: Option<String>,
}

/// The user's decision on a finding.
#[derive(Serialize)]
struct DecisionReply {
    blocking: Option<bool>,
    publication: Option<String>,
    reason: String,
}

/// The range of a finding's card in its version's text, in code points.
#[derive(Serialize)]
struct CardReply {
    offset: SafeCount,
    length: SafeCount,
}

/// A page of `search_reviews`: the queue's sync state, the reviews and where the next page
/// starts.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewsPage<'a> {
    last_sync_at: Option<&'a Timestamp>,
    last_sync_attempt_at: Option<&'a Timestamp>,
    sync_failed: bool,
    reviews: &'a [ListedReview<'a>],
    total: u64,
    next_offset: Option<u32>,
}

/// One review of `search_reviews`, with its dashboard and the finding the search matched.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListedReview<'a> {
    summary: MergeRequestRow,
    dashboard: String,
    matched_finding: Option<MatchedFinding<'a>>,
}

/// The finding of a review a search matched.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MatchedFinding<'a> {
    finding_id: &'a str,
    title: &'a str,
    run_id: &'a str,
    session_key: &'a str,
    receipt_id: &'a str,
    current_version: bool,
}

/// `get_findings`: a page of the findings of the version the call names, or the current one,
/// of the run `get_review` would return a report for.
pub(super) async fn findings(
    services: Services<'_>,
    actor: Actor,
    args: GetFindings,
) -> Result<Box<RawValue>> {
    let core = services.core;
    let named = target(
        services,
        &actor,
        &args.target,
        args.session_key.as_ref(),
        args.lookup_cursor.clone(),
    );
    let (review, session) = match named.await? {
        Ok(found) => found,
        Err(choices) => return measured(&choices),
    };
    // The run `get_review` would return a report for: the session's, or the lead's.
    let (run, session) = select(services, &actor, review, session).await?;
    let limit = page_limit(args.limit, DEFAULT_FINDINGS)?;
    let selection = FindingSelection {
        state: args.state.unwrap_or(FindingState::All),
        kind: args.kind,
        full_text: true,
    };
    let purpose = format!("mcp-findings:{run}:{selection:?}:{limit}");
    let after = args
        .cursor
        .as_deref()
        .map(|token| {
            let page: FindingsCursor = core.decode_cursor(purpose.as_bytes(), token)?;
            Ok::<_, Error>(ContextPosition {
                report: ReportReference {
                    receipt_id: parse(&page.receipt)?,
                    sha256: parse(&page.hash)?,
                },
                disposition_version: Revision::try_from(page.revision)
                    .map_err(|_| Error::CursorExpired)?,
                key: ContextKey::Identity(page.after),
            })
        })
        .transpose()?;
    let receipt: Option<ReceiptId> = args.receipt_id.map(|id| parse(id.as_str())).transpose()?;
    let context = core
        .reports()
        .read_findings(
            actor,
            run.clone(),
            ContextRequest {
                receipt,
                collection: Collection::Findings,
                findings: selection,
                after,
                limit: PageLimit::new(Some(limit))?,
            },
        )
        .await?
        .value;
    // A run with nothing published has no findings, which is not an error: `get_review` reads
    // its summary as `report: null` too. A receipt the call names that does not exist was
    // refused by the read.
    let Some(report) = context.report else {
        return measured(&FindingsPage {
            run_id: run.as_str(),
            session_key: session.as_str(),
            report: None,
            findings: Vec::new(),
            next_cursor: None,
        });
    };
    let mut items = Vec::with_capacity(context.items.len());
    for (item, key) in context.items {
        let ContextKey::Identity(id) = key else {
            return Err(Error::Internal);
        };
        items.push((finding(item)?, id));
    }
    let cursor = |id: &String| {
        core.encode_cursor(
            purpose.as_bytes(),
            &FindingsCursor {
                receipt: report.receipt_id.to_string(),
                hash: report.sha256.to_string(),
                revision: context.disposition_version.get(),
                after: id.clone(),
            },
        )
    };
    let version = ReportVersion {
        receipt_id: report.receipt_id.as_str(),
        sha256: report.sha256.as_str(),
    };
    cursor_page(
        &items,
        context.more,
        cursor,
        |findings, next_cursor| {
            encoded(&FindingsPage {
                run_id: run.as_str(),
                session_key: session.as_str(),
                report: Some(&version),
                findings,
                next_cursor,
            })
        },
        |text| fits(text),
    )
}

/// `get_review`: a review with its runs, and for the selected run its sessions, report,
/// questions, action, message delivery and recovery.
pub(super) async fn get(
    services: Services<'_>,
    actor: Actor,
    args: GetReview,
) -> Result<Box<RawValue>> {
    let core = services.core;
    let named = target(
        services,
        &actor,
        &args.target,
        args.session_key.as_ref(),
        args.lookup_cursor.clone(),
    );
    let (review, session) = match named.await? {
        Ok(found) => found,
        Err(choices) => return measured(&choices),
    };
    let limit = list_limit(args.limit)?;
    let offset = args.offset.unwrap_or(0);
    let launch = if let Some(id) = args.launch_submission_id {
        let submission: SubmissionId = parse(id.as_str())?;
        Some(
            match core
                .launch()
                .find(actor.clone(), &review, &submission)
                .await?
            {
                LaunchFound::Saved(stored) => serde_json::to_value(project_receipt(stored.value)?)
                    .map_err(|_| Error::Internal)?,
                LaunchFound::Unsaved(unsaved) => {
                    json!({"status": unsaved_status(services.names, unsaved)})
                }
            },
        )
    } else {
        None
    };
    let selected = selection(services, &actor, review.clone(), session).await?;
    let question_id = args.question_id.map(|id| id.as_str().to_owned());
    let (report, questions, action, sessions, recovery, delivery) =
        if let Some((run, session)) = &selected {
            let detail = core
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
            let recovery = core
                .sessions()
                .recovery(actor.clone(), run.clone(), lead.clone())
                .await?
                .data;
            let delivery = if let Some(submission) = args.message_submission_id {
                let stored = core
                    .sessions()
                    .receipt(
                        actor.clone(),
                        run.clone(),
                        lead.clone(),
                        parse(submission.as_str())?,
                    )
                    .await?;
                json!({"receipt":messages::project(stored)?.data})
            } else {
                let last = core
                    .sessions()
                    .read_messages(actor.clone(), run.clone(), lead, None, 1)
                    .await?
                    .value
                    .items
                    .into_iter()
                    .next();
                last.map_or(Value::Null, |value| {
                    json!({
                        "submissionId":value.submission_id.as_str(),
                        "state": value.state,
                        "serviceAdmitted":value.service_admitted,
                        "updatedAt":Timestamp::from_unix_milliseconds(value.updated_at_ms),
                        "outcomeDetail":value.outcome_detail,
                    })
                })
            };
            let report = read_report(services, actor.clone(), run.clone(), args.report).await?;
            let questions = core
                .sessions()
                .questions(actor.clone(), run.clone(), session.clone(), question_id)
                .await?
                .value;
            let action = core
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
    let followups = core
        .followups()
        .enrollment(actor.clone(), review.clone())
        .await?
        .value;
    let page = core
        .queue()
        .management_runs(actor, review.clone(), offset, limit)
        .await?
        .value;
    let runs: Vec<ListedRun<'_>> = page
        .runs
        .iter()
        .map(|run| run_summary(services, &review, run))
        .collect();
    let active = core.settings().connections().await?;
    if active.revision != page.settings {
        return Err(Error::StaleRevision);
    }
    let sync = queue_sync(core.providers()?, &active, page.sync);
    let item = project_review(page.item)?;
    offset_page(&runs, offset, page.total, |runs, next| {
        encoded(&json!({
            "review": item,
            "runs":runs, "total":page.total,
            "nextOffset": next,
            "lastSyncAt":sync.last_success_at, "syncFailed":sync.error.is_some(),
            "dashboard":dashboard_session(services,&review,selected.as_ref().map(|(run,_)|run),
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
        }))
    })
}

/// `search_reviews`: a page of the reviews the filter and search select, with the queue's sync
/// state.
pub(super) async fn list(
    services: Services<'_>,
    actor: Actor,
    args: SearchReviews,
) -> Result<Box<RawValue>> {
    let limit = list_limit(args.limit)?;
    let offset = args.offset.unwrap_or(0);
    let search = args.query.unwrap_or_default();
    // A search looks at every stage unless the caller narrows it: only Awaiting input, the
    // listing's default, would hide most matches.
    let default = if search.is_empty() {
        ReviewFilter::NeedsInput
    } else {
        ReviewFilter::All
    };
    let filter = match args.filter.unwrap_or(default) {
        ReviewFilter::All => ManagementFilter::All,
        ReviewFilter::NeedsInput => ManagementFilter::NeedsInput,
        ReviewFilter::AgentQuestions => ManagementFilter::AgentQuestions,
        ReviewFilter::Working => ManagementFilter::Working,
        ReviewFilter::Waiting => ManagementFilter::Waiting,
        ReviewFilter::Archived => ManagementFilter::Archived,
        ReviewFilter::Unstarted => ManagementFilter::Unstarted,
    };
    let page = services
        .core
        .queue()
        .management_reviews(actor, filter, search, offset, limit)
        .await?
        .value;
    let mut values = Vec::with_capacity(page.items.len());
    for item in page.items {
        let matched = page
            .findings
            .iter()
            .find(|found| found.review_id == item.review_id)
            .map(|found| MatchedFinding {
                finding_id: &found.finding_id,
                title: &found.title,
                run_id: found.run_id.as_str(),
                session_key: found.lead_session_key.as_str(),
                receipt_id: found.receipt_id.as_str(),
                current_version: found.current,
            });
        values.push(ListedReview {
            dashboard: dashboard(services, &item.review_id, None),
            summary: project_review(item)?,
            matched_finding: matched,
        });
    }
    let active = services.core.settings().connections().await?;
    if active.revision != page.settings {
        return Err(Error::StaleRevision);
    }
    let sync = queue_sync(services.core.providers()?, &active, page.sync);
    offset_page(&values, offset, page.total, |reviews, next_offset| {
        encoded(&ReviewsPage {
            last_sync_at: sync.last_success_at.as_ref(),
            last_sync_attempt_at: sync.last_attempt_at.as_ref(),
            sync_failed: sync.error.is_some(),
            reviews,
            total: page.total,
            next_offset,
        })
    })
}

/// The run's published versions, newest first, a page at a time, through the history read the
/// browser's version list uses. The run is the one `get_review` selected. The page sits inside
/// `get_review`'s, so each length tried is encoded only to measure it.
async fn versions(
    services: Services<'_>,
    actor: Actor,
    run: RunId,
    cursor: Option<String>,
    limit: Option<u16>,
) -> Result<Value> {
    let limit = page_limit(limit, DEFAULT_VERSIONS)?;
    let purpose = format!("mcp-report-versions:{limit}:{run}");
    let core = services.core;
    let after = cursor
        .as_deref()
        .map(|token| {
            let (time, receipt): (i64, String) = core.decode_cursor(purpose.as_bytes(), token)?;
            Ok::<_, Error>(HistoryPosition {
                published_at_ms: time,
                receipt_id: parse(&receipt)?,
            })
        })
        .transpose()?;
    let history = core
        .reports()
        .read_history(actor, run, after, PageLimit::new(Some(limit))?)
        .await?
        .value;
    let current = history.current_receipt_id.map(|id| id.to_string());
    let items = history
        .items
        .into_iter()
        .map(|(item, position)| {
            let value = serde_json::to_value(item).map_err(|_| Error::Internal)?;
            Ok::<_, Error>((value, position))
        })
        .collect::<Result<Vec<_>>>()?;
    let cursor = |position: &HistoryPosition| {
        core.encode_cursor(
            purpose.as_bytes(),
            &(position.published_at_ms, position.receipt_id.as_str()),
        )
    };
    cursor_page(
        &items,
        history.more,
        cursor,
        |versions, next| {
            Ok(json!({
                "kind": "versions",
                "value": {
                    "currentReceiptId": current,
                    "versions": versions,
                    "nextCursor": next,
                }
            }))
        },
        |page| fits(&encoded(page)?),
    )
}

/// An offset page's JSON text that fits a tool result: a shortened page continues after its
/// last item.
fn offset_page<T>(
    items: &[T],
    offset: u32,
    total: u64,
    project: impl Fn(&[T], Option<u32>) -> Result<Box<RawValue>>,
) -> Result<Box<RawValue>> {
    fit_page(
        items.len(),
        |count| {
            let next = offset.checked_add(count as u32);
            let next = next.filter(|position| u64::from(*position) < total);
            project(&items[..count], next)
        },
        |text| fits(text),
    )
}

/// A cursor page that `fits` a tool result: a shortened page continues after its last item, so
/// the continuation is always the position of the last item returned. Each item is
/// `(value, position)`, and `project` builds a page of them.
fn cursor_page<I, P, T>(
    items: &[(I, P)],
    more: bool,
    cursor: impl Fn(&P) -> Result<String>,
    project: impl Fn(Vec<&I>, Option<String>) -> Result<T>,
    fits: impl Fn(&T) -> Result<bool>,
) -> Result<T> {
    fit_page(
        items.len(),
        |count| {
            let kept = &items[..count];
            let next = match kept.last() {
                Some((_, position)) if more || count < items.len() => Some(cursor(position)?),
                _ => None,
            };
            project(kept.iter().map(|(value, _)| value).collect(), next)
        },
        fits,
    )
}

/// The report part `get_review` reads of `run`: the summary of the version the call names or
/// the current one, a window of its text, or a page of its versions.
async fn read_report(
    services: Services<'_>,
    actor: Actor,
    run: RunId,
    report: Option<ReportRead>,
) -> Result<Value> {
    match report.unwrap_or(ReportRead::Summary { receipt_id: None }) {
        ReportRead::Summary { receipt_id } => {
            let receipt = receipt_id.map(|id| parse(id.as_str())).transpose()?;
            let stored = services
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
            let stored = services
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
            versions(services, actor, run, cursor, limit).await
        }
    }
}

/// One finding as `get_findings` returns it. `card` is the range of its card in this
/// version's text, in code points, which `get_review` reads with `report.kind` `section`; a
/// retired finding's card is in the parent version.
fn finding(item: PublishedFinding) -> Result<FindingReply> {
    let PublishedFinding {
        id,
        title,
        severity,
        blocking,
        source,
        details,
        disposition,
        retired,
        outcome,
    } = item;
    let details = *details.ok_or(Error::Internal)?;
    Ok(FindingReply {
        finding_id: id,
        title,
        severity,
        blocking,
        kind: details.kind,
        state: if retired { "retired" } else { "open" },
        outcome: outcome.map(|outcome| OutcomeReply {
            conclusion: outcome.conclusion,
            reason: outcome.reason,
            checked_sha: outcome.checked_sha.map(|sha| sha.as_str().to_owned()),
        }),
        user_decision: disposition.map(|decision| DecisionReply {
            blocking: decision.blocking,
            publication: decision.publication.map(|value| value.to_string()),
            reason: decision.reason,
        }),
        locations: details.locations,
        issue: details.issue,
        consequence: details.consequence,
        evidence: details.evidence,
        proposed_comment: details.proposed_comment,
        reply_to_note: details.reply_to_note,
        card: source.map(|range| CardReply {
            offset: range.offset,
            length: range.length,
        }),
    })
}
