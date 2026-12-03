//! Where a type writes its schema apart from its Serde form, the two can disagree. This builds
//! each such type's schema as the exporter does and checks that one sample of its JSON passes.

use std::collections::BTreeMap;

use reviewq_protocol::api::reports::{ReportRevision, Verdict};
use reviewq_protocol::api::sessions::QuestionMode;
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::api::sessions::questions::{Choice, Form, Question};
use reviewq_protocol::api::transcripts::navigation::{NavigationPage, PromptGroup, TranscriptPlan};
use reviewq_protocol::api::transcripts::{
    RecordedAnswer, TranscriptAvailability, TranscriptItem, TranscriptPage, TranscriptPart,
    TranscriptQuestionStatus, TranscriptText, TranscriptWindow,
};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{DeliveryFence, EventCursor, Revision, SafeCount};
use reviewq_protocol::ids::provider::{MergeRequestIid, NoteId, ProjectId, UpstreamIdDto};
use reviewq_protocol::ids::{
    ActionId, AgentSessionId, CheckpointId, DeliveryId, DiscussionId, FileId, FindingId, GitSha,
    InputId, MessageId, NotificationId, PageCursor, PatchETag, PatchRevision, ReceiptId,
    ReportHash, ResourceId, ReviewId, RunId, SessionKey, SubmissionId, TicketKey, TranscriptCursor,
    TranscriptGeneration, TranscriptItemId, TurnId,
};
use reviewq_protocol::message_text::MessageText;
use reviewq_protocol::timestamp::Timestamp;
use reviewq_protocol::tools::validate::Validators;
use reviewq_protocol::tools::{TOOLS, Tool, ToolGroup};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::contract_settings;
use super::ledger::release_names;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn every_schema_override_accepts_its_own_json() {
    let ids = [
        reads(&ReviewId::new("review-1").unwrap()),
        reads(&RunId::new("run 1").unwrap()),
        reads(&SessionKey::new("claude:session").unwrap()),
        reads(&AgentSessionId::new("thread-1").unwrap()),
        reads(&SubmissionId::new("5f0c1e9a-7f3e-4c55-9a1d-0e1f2a3b4c5d").unwrap()),
        reads(&ActionId::new("action-1").unwrap()),
        reads(&ReceiptId::new("receipt-1").unwrap()),
        reads(&ReportHash::new(DIGEST).unwrap()),
        reads(&TicketKey::new("ABC-12").unwrap()),
        reads(&NotificationId::new("notification-1").unwrap()),
        reads(&MessageId::new("message-1").unwrap()),
        reads(&DeliveryId::new("5f0c1e9a-7f3e-4c55-9a1d-0e1f2a3b4c5d").unwrap()),
        reads(&TurnId::new("turn-1").unwrap()),
        reads(&InputId::new("input-1").unwrap()),
        reads(&PatchRevision::new("revision-1").unwrap()),
        reads(&FileId::new("file-1").unwrap()),
        reads(&CheckpointId::new("checkpoint-1").unwrap()),
        reads(&TranscriptGeneration::new("generation-1").unwrap()),
        reads(&TranscriptItemId::new("item-1").unwrap()),
        reads(&ResourceId::new("resource-1").unwrap()),
        reads(&DiscussionId::new("D7").unwrap()),
        reads(&PageCursor::new("cursor").unwrap()),
        reads(&TranscriptCursor::new("cursor").unwrap()),
        reads(&PatchETag::new(&format!("\"{DIGEST}\"")).unwrap()),
        reads(&GitSha::new(SHA).unwrap()),
        reads(&FindingId::new(1).unwrap()),
        reads(&Revision::try_from(0_u64).unwrap()),
        reads(&EventCursor::try_from(9_223_372_036_854_775_807_u64).unwrap()),
        reads(&DeliveryFence::try_from(7_u64).unwrap()),
        reads(&ProjectId::try_from(42_u64).unwrap()),
        reads(&MergeRequestIid::try_from(1_u64).unwrap()),
        reads(&UpstreamIdDto::try_from(10_u64).unwrap()),
        reads(&NoteId::new("123456").unwrap()),
        reads(&SafeCount::new(9_007_199_254_740_991).unwrap()),
    ];
    let values = [
        accepts(&Timestamp::new("2026-12-02T10:00:00.000Z").unwrap()),
        reads(&MessageText::new("Please check the retry.").unwrap()),
        accepts(&ResourceKey::Queue),
        accepts(&ResourceKey::Review(Some(
            ReviewId::new("review-1").unwrap(),
        ))),
        reads(&Verdict::RequestChanges),
        accepts(&ReportRevision {
            sha: None,
            reason: Some("The checkout was gone.".into()),
        }),
        accepts(&transcript_page()),
        accepts(&question_part()),
        accepts(&TranscriptText::new("Visible text").unwrap()),
        accepts(&NavigationPage::Overview {
            total: SafeCount::new(1).unwrap(),
            groups: vec![PromptGroup {
                first: SafeCount::new(0).unwrap(),
                last: SafeCount::new(0).unwrap(),
                cursor: TranscriptCursor::new("cursor").unwrap(),
            }],
            next_window_cursor: Some(TranscriptCursor::new("next").unwrap()),
        }),
        accepts(&TranscriptPlan {
            run_id: RunId::new("run-1").unwrap(),
            session_key: SessionKey::new("session-1").unwrap(),
            generation: TranscriptGeneration::new("generation-1").unwrap(),
            availability: TranscriptAvailability::Available,
            plan: None,
            tasks: Some(Vec::new()),
            explanation: Some("Check the guard first.".into()),
        }),
        accepts(&form()),
        accepts(&choice()),
    ];
    let refused: Vec<_> = ids.into_iter().chain(values).flatten().collect();
    assert!(refused.is_empty(), "{refused:#?}");

    let samples = tool_inputs();
    let validators = Validators::new(&release_names());
    for (tool, input) in &samples {
        if let Err(errors) = validators.validate(*tool, input) {
            panic!("the {} sample is refused: {errors:?}", tool.name());
        }
    }
    for tool in TOOLS
        .into_iter()
        .filter(|tool| tool.group() == ToolGroup::Reviewing)
    {
        assert!(
            samples.iter().any(|(sampled, _)| *sampled == tool),
            "the {} tool has no sample input",
            tool.name()
        );
    }
}

/// The error text when the schema the exporter writes for `T` refuses `value`'s JSON.
fn accepts<T: JsonSchema + Serialize>(value: &T) -> Option<String> {
    let mut schema = contract_settings()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    drop_surrogates(&mut schema);
    let instance = serde_json::to_value(value).expect("the sample serializes");
    let validator = jsonschema::draft202012::new(&schema).expect("the schema compiles");
    let errors: Vec<_> = validator
        .iter_errors(&instance)
        .map(|error| error.to_string())
        .collect();
    (!errors.is_empty()).then(|| format!("{} {instance}: {errors:?}", T::schema_name()))
}

/// The error text when `value`'s JSON fails its schema or does not decode back, for a type
/// the service also reads.
fn reads<T: DeserializeOwned + JsonSchema + Serialize>(value: &T) -> Option<String> {
    accepts(value).or_else(|| {
        let json = serde_json::to_value(value).expect("the sample serializes");
        serde_json::from_value::<T>(json.clone())
            .err()
            .map(|error| format!("{} {json} does not decode: {error}", T::schema_name()))
    })
}

/// The browser schema keeps UTF-16 surrogate ranges in its patterns for JavaScript, which the
/// Rust regex engine refuses. A Rust string holds none, so leaving them out checks the same.
fn drop_surrogates(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            if let Some(Value::String(pattern)) = object.get_mut("pattern") {
                *pattern = pattern
                    .replace(r"[^\ud800-\udfff]", r"[\s\S]")
                    .replace(r"\ud800-\udfff", "");
            }
            object.values_mut().for_each(drop_surrogates);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_surrogates),
        _ => (),
    }
}

fn transcript_page() -> TranscriptPage {
    let item = TranscriptItem {
        entry_id: TranscriptItemId::new("item-1").unwrap(),
        turn_id: Some(TurnId::new("turn-1").unwrap()),
        message_id: Some(ResourceId::new("message-1").unwrap()),
        timestamp: None,
        parts: vec![TranscriptPart::UserPrompt {
            native_index: Some(SafeCount::new(3).unwrap()),
            text: TranscriptText::new("Review this change.").unwrap(),
            content_ref: None,
            display: None,
            text_bytes: None,
        }],
        parts_cursor: Some(TranscriptCursor::new("parts").unwrap()),
        content_ref: Some(TranscriptCursor::new("content").unwrap()),
        text_bytes: Some(SafeCount::new(19).unwrap()),
    };
    TranscriptPage {
        run_id: RunId::new("run-1").unwrap(),
        session_key: SessionKey::new("session-1").unwrap(),
        generation: TranscriptGeneration::new("generation-1").unwrap(),
        availability: TranscriptAvailability::Partial,
        reset: false,
        retry_after_ms: Some(SafeCount::new(500).unwrap()),
        window: TranscriptWindow::new(vec![item], None, None).unwrap(),
    }
}

fn question_part() -> TranscriptPart {
    TranscriptPart::UserQuestion {
        native_index: Some(SafeCount::new(4).unwrap()),
        request_id: ResourceId::new("request-1").unwrap(),
        questions: vec![question()],
        status: Some(TranscriptQuestionStatus::Answered),
        answers: Some(BTreeMap::from([(
            "q1".into(),
            RecordedAnswer {
                chosen: vec!["Yes".into()],
                written: Vec::new(),
            },
        )])),
    }
}

fn form() -> Form {
    Form {
        run_id: RunId::new("run-1").unwrap(),
        session_key: SessionKey::new("session-1").unwrap(),
        request_id: ResourceId::new("request-1").unwrap(),
        turn_id: TurnId::new("turn-1").unwrap(),
        item_id: TranscriptItemId::new("item-1").unwrap(),
        blocking: true,
        mode: QuestionMode::Async,
        answerable: true,
        status: QuestionState::Pending,
        answered_elsewhere: false,
        questions: vec![question()],
        locator: Some(TranscriptCursor::new("locator").unwrap()),
    }
}

fn question() -> Question {
    Question {
        id: "q1".into(),
        header: "Retry".into(),
        question: "Keep the original number?".into(),
        options: vec![choice()],
        is_other: false,
        is_secret: false,
        multi_select: false,
    }
}

fn choice() -> Choice {
    Choice {
        label: "Yes".into(),
        description: "Keep it.".into(),
        preview: Some("Number 7 stays.".into()),
    }
}

/// At least one input per reviewing tool, after the spec's worked calls. `submit_review` has
/// two, one for each of its shapes.
fn tool_inputs() -> [(Tool, Value); 7] {
    [
        (
            Tool::SaveFinding,
            json!({
                "title": "Retry writes the same invoice twice",
                "severity": "P1",
                "blocking": true,
                "kind": "functional",
                "locations": [{ "path": "src/invoices.rs", "line": 74 }],
                "issue": "The retry builds a fresh idempotency key after the first insert commits.",
                "consequence": "A lost acknowledgement creates a duplicate invoice.",
                "evidence": { "kind": "observed", "text": "Replaying the request inserted two rows." },
                "proposedComment": "Reuse the key stored with the first attempt.",
                "replyToNote": "9001",
            }),
        ),
        (
            Tool::SetFindingOutcome,
            json!({
                "id": "F-01",
                "expectedRevision": 1,
                "outcome": "fixed",
                "reason": "The retry now reuses the stored key.",
                "checkedSha": SHA,
            }),
        ),
        (
            Tool::SaveSection,
            json!({ "section": "summary", "body": "The MR retries invoice creation." }),
        ),
        (Tool::ReadDraft, json!({ "ids": ["F-01"] })),
        (
            Tool::SubmitReview,
            json!({ "verdict": "request_changes", "revision": { "sha": SHA } }),
        ),
        (
            Tool::SubmitReview,
            json!({
                "assessments": [{
                    "discussionId": "D7",
                    "conclusion": "still_present",
                    "reason": "The selected guard still permits an empty list.",
                    "findingIds": ["F-01"],
                    "nextAction": "waiting_author",
                }],
            }),
        ),
        (
            Tool::WaitForUser,
            json!({ "question": "Should a retried invoice keep its original number?" }),
        ),
    ]
}
