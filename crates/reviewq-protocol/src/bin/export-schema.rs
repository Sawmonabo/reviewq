//! Writes one schema of every registered API, event and fixed number type to the path it is
//! given. The Makefile writes it to `target/schema/api.schema.json`, and the browser types are
//! generated from it. A `--claude-…` mode instead writes one of the Claude plugin's tool modules
//! to standard output.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;

use reviewq_protocol::api::launch::LAUNCH_WAIT;
use reviewq_protocol::api::notifications::desktop::{BrowserFrame, DesktopFrame};
use reviewq_protocol::api::{
    actions, changes, decisions, followups, launch, notifications, queue, reports, sessions,
    settings, system, tickets, transcripts,
};
use reviewq_protocol::events::{Invalidation, ResetEvent};
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_protocol::{Failure, Success};
use schemars::{JsonSchema, generate::SchemaSettings, transform::RemoveRefSiblings};
use serde_json::{Value, json};

#[path = "export-schema/ledger.rs"]
mod ledger;
#[cfg(test)]
#[path = "export-schema/tests.rs"]
mod tests;

const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";
/// Where draft 2020-12 keeps shared definitions, as a key and as a reference prefix.
const DEFINITIONS: &str = "$defs";
const DEFINITION_PREFIX: &str = "#/$defs/";

/// The definitions written so far, and the feature each root was registered for.
#[derive(Default)]
struct Registry {
    definitions: BTreeMap<String, Value>,
    roots: BTreeMap<&'static str, &'static str>,
}

impl Registry {
    fn response<T: JsonSchema>(
        &mut self,
        feature: &'static str,
        name: &'static str,
    ) -> Result<(), Box<dyn Error>> {
        self.register::<T>(
            "responses",
            feature,
            name,
            contract_settings().for_serialize(),
        )
    }

    fn request<T: JsonSchema>(
        &mut self,
        feature: &'static str,
        name: &'static str,
    ) -> Result<(), Box<dyn Error>> {
        self.register::<T>(
            "requests",
            feature,
            name,
            contract_settings().for_deserialize(),
        )
    }

    fn event<T: JsonSchema>(
        &mut self,
        feature: &'static str,
        name: &'static str,
    ) -> Result<(), Box<dyn Error>> {
        self.register::<T>("events", feature, name, contract_settings().for_serialize())
    }

    fn register<T: JsonSchema>(
        &mut self,
        group: &'static str,
        feature: &'static str,
        name: &'static str,
        settings: SchemaSettings,
    ) -> Result<(), Box<dyn Error>> {
        if self.roots.insert(name, feature).is_some() {
            return Err(format!("duplicate {group} root {name}").into());
        }

        let schema = settings.into_generator().into_root_schema_for::<T>();
        let Value::Object(mut root) = schema.to_value() else {
            return Err(format!("expected object schema for {name}").into());
        };
        root.remove("$schema");
        let mut renames = BTreeMap::new();
        if let Some(Value::Object(definitions)) = root.remove(DEFINITIONS) {
            loop {
                let mut changed = false;
                for (field, definition) in &definitions {
                    if renames.contains_key(field) {
                        continue;
                    }
                    if field == name
                        || self.definitions.get(field).is_some_and(|existing| {
                            let mut incoming = definition.clone();
                            rewrite_references(&mut incoming, &renames);
                            existing != &incoming
                        })
                    {
                        renames.insert(field.clone(), format!("{name}{field}"));
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            for (definition_name, mut definition) in definitions {
                rewrite_references(&mut definition, &renames);
                if let Some(owner) = renames.get(&definition_name) {
                    if let Some(object) = definition.as_object_mut() {
                        object.insert("title".into(), json!(owner));
                    }
                    self.insert_definition(owner.clone(), definition)?;
                } else {
                    self.insert_definition(definition_name, definition)?;
                }
            }
        }
        root.insert("title".into(), json!(name));
        let mut root = Value::Object(root);
        rewrite_references(&mut root, &renames);
        self.insert_definition(name.into(), root)
    }

    /// A schema-only entry: an integer the browser keeps as a constant, so a drift fails its
    /// build. No request or reply carries it.
    fn fixed_number(&mut self, name: &'static str, value: u128) -> Result<(), Box<dyn Error>> {
        if self.roots.insert(name, "common").is_some() {
            return Err(format!("duplicate root {name}").into());
        }
        self.insert_definition(
            name.into(),
            json!({ "title": name, "type": "integer", "const": u64::try_from(value)? }),
        )
    }

    fn insert_definition(&mut self, name: String, schema: Value) -> Result<(), Box<dyn Error>> {
        if let Some(existing) = self.definitions.get(&name) {
            if existing != &schema {
                return Err(format!("incompatible schemas named {name}").into());
            }
        } else {
            self.definitions.insert(name, schema);
        }
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("give the path to write the schema to")?;
    // Until the agents crate writes them, the Claude plugin's tool modules are written here.
    if path.starts_with("--claude-") {
        return ledger::export(&path);
    }
    let mut text = serde_json::to_string_pretty(&schema()?)?;
    text.push('\n');
    fs::write(path, text)?;
    Ok(())
}

/// One draft 2020-12 schema whose definitions are every registered API, event and fixed
/// number type, each under its registered name.
fn schema() -> Result<Value, Box<dyn Error>> {
    let mut registry = Registry::default();
    registry.request::<EventCursor>("common", "EventReplayCursor")?;
    registry.response::<Failure>("common", "Failure")?;
    registry.event::<Invalidation>("common", "InvalidateEvent")?;
    registry.event::<ResetEvent>("common", "ResetEvent")?;
    registry.request::<BrowserFrame>("notifications", "BrowserFrame")?;
    registry.response::<DesktopFrame<'static>>("notifications", "DesktopFrame")?;
    registry.fixed_number("LongDeadlineMs", LONG.as_millis())?;
    registry.fixed_number("LaunchWaitMs", LAUNCH_WAIT.as_millis())?;
    registry.request::<settings::TestConnection>("settings", "TestConnection")?;
    registry.request::<settings::CatalogRequest>("settings", "CatalogRequest")?;
    registry.request::<settings::Disconnect>("settings", "DisconnectSettings")?;
    registry.response::<settings::SettingsResponse>("settings", "SettingsResponse")?;
    registry.response::<settings::VerifiedConnectionResponse>(
        "settings",
        "VerifiedConnectionResponse",
    )?;
    registry.response::<settings::CatalogResponse>("settings", "CatalogResponse")?;
    registry.request::<settings::SaveSettings>("settings", "SaveSettings")?;
    registry.request::<settings::CheckoutSkillsRequest>("settings", "CheckoutSkillsRequest")?;
    registry.response::<settings::CheckoutSkillsResponse>("settings", "CheckoutSkillsResponse")?;

    registry.response::<system::SystemFactsResponse>("system", "SystemFactsResponse")?;
    registry.request::<system::LoginStartRequest>("system", "LoginStartRequest")?;
    registry.response::<system::LoginStartResponse>("system", "LoginStartResponse")?;
    registry.request::<system::UninstallRequest>("system", "UninstallRequest")?;

    registry.response::<queue::QueuePageResponse>("queue", "QueuePageResponse")?;
    registry.request::<queue::sprints::LoadSprintsRequest>("queue", "LoadSprintsRequest")?;
    registry.response::<queue::sprints::LoadSprintsResponse>("queue", "LoadSprintsResponse")?;
    registry.response::<queue::runs::RunCardsResponse>("queue", "RunCardsResponse")?;
    registry.response::<queue::archive::ArchivePageResponse>("archive", "ArchivePageResponse")?;
    registry.response::<queue::ReviewOverviewResponse>("queue", "ReviewOverviewResponse")?;
    registry.response::<queue::ReviewSelectionResponse>("queue", "ReviewSelectionResponse")?;
    registry.response::<queue::RefreshResponse>("queue", "RefreshResponse")?;
    registry.response::<Success<queue::QueueSync>>("queue", "QueueSyncResponse")?;
    registry.request::<queue::tracking::TrackReviewRequest>("queue", "TrackReviewRequest")?;
    registry.response::<queue::tracking::TrackReviewResponse>("queue", "TrackReviewResponse")?;
    registry.response::<tickets::TicketDetailResponse>("tickets", "TicketDetailResponse")?;
    registry.response::<tickets::TicketCommentsResponse>("tickets", "TicketCommentsResponse")?;

    registry.response::<sessions::RunDetailResponse>("hosts", "RunDetailResponse")?;
    registry.response::<sessions::TerminalResponse>("hosts", "TerminalResponse")?;
    registry.request::<sessions::RegisterSessionRequest>("hosts", "RegisterSessionRequest")?;
    registry
        .response::<sessions::RegisteredSessionResponse>("hosts", "RegisteredSessionResponse")?;

    registry.response::<changes::SelectedPatchResponse>("changes", "SelectedPatchResponse")?;
    registry.response::<changes::PatchFileIndexResponse>("changes", "PatchFileIndexResponse")?;
    registry.response::<changes::CurrentPatchRevisionResponse>(
        "changes",
        "CurrentPatchRevisionResponse",
    )?;
    registry.response::<changes::PatchPathsResponse>("changes", "PatchPathsResponse")?;
    registry.response::<changes::PatchSearchResponse>("changes", "PatchSearchResponse")?;
    registry.response::<changes::source::PatchSourceResponse>("changes", "PatchSourceResponse")?;
    registry
        .response::<changes::PatchDiscussionsResponse>("changes", "PatchDiscussionsResponse")?;
    registry.response::<changes::notes::DiscussionSearchResponse>(
        "changes",
        "DiscussionSearchResponse",
    )?;
    registry.response::<changes::notes::DiscussionDestinationResponse>(
        "changes",
        "DiscussionDestinationResponse",
    )?;
    registry
        .response::<changes::approvals::ApprovalViewResponse>("changes", "ApprovalViewResponse")?;

    registry
        .response::<transcripts::TranscriptPageResponse>("history", "TranscriptPageResponse")?;
    registry.response::<transcripts::navigation::TranscriptNavigationResponse>(
        "history",
        "TranscriptNavigationResponse",
    )?;
    registry.response::<transcripts::navigation::TranscriptPlanResponse>(
        "history",
        "TranscriptPlanResponse",
    )?;
    registry
        .response::<transcripts::TranscriptResultResponse>("history", "TranscriptResultResponse")?;
    registry.response::<transcripts::TranscriptPartPageResponse>(
        "history",
        "TranscriptPartPageResponse",
    )?;
    registry.response::<transcripts::TranscriptContentResponse>(
        "history",
        "TranscriptContentResponse",
    )?;
    registry.response::<transcripts::TranscriptDocumentResponse>(
        "history",
        "TranscriptDocumentResponse",
    )?;
    registry.response::<transcripts::search::TranscriptSearchResponse>(
        "history",
        "TranscriptSearchResponse",
    )?;
    registry.response::<transcripts::search::TranscriptSearchDestinationResponse>(
        "history",
        "TranscriptSearchDestinationResponse",
    )?;

    registry.request::<sessions::SendMessageRequest>("delivery", "SendMessageRequest")?;
    registry
        .response::<sessions::DeliveryReceiptResponse>("delivery", "DeliveryReceiptResponse")?;
    registry.response::<Success<sessions::messages::MessageHistoryPage>>(
        "delivery",
        "MessageHistoryPageResponse",
    )?;

    registry.response::<launch::RunCatalogResponse>("launch", "RunCatalogResponse")?;
    registry.response::<launch::PreviewResponse>("launch", "RunPreviewResponse")?;
    registry.response::<launch::ReceiptResponse>("launch", "LaunchReceiptResponse")?;
    registry.response::<launch::CancelResponse>("launch", "LaunchCancelResponse")?;
    registry.request::<launch::RunCatalogRequest>("launch", "RunCatalogRequest")?;
    registry.request::<launch::PrepareRequest>("launch", "RunPrepareRequest")?;
    registry.request::<launch::StartRequest>("launch", "RunStartRequest")?;

    registry
        .response::<sessions::questions::FormsResponse>("questions", "QuestionFormsResponse")?;
    registry
        .response::<sessions::questions::AnswerResponse>("questions", "QuestionAnswerResponse")?;
    registry.request::<sessions::questions::Answer>("questions", "QuestionAnswerRequest")?;

    registry.response::<sessions::recovery::RecoveryPreferencesResponse>(
        "recovery",
        "RecoveryPreferencesResponse",
    )?;
    registry.request::<sessions::recovery::SavePreferences>(
        "recovery",
        "SaveRecoveryPreferencesRequest",
    )?;
    registry.response::<sessions::recovery::RecoveryStateResponse>(
        "recovery",
        "RecoveryStateResponse",
    )?;
    registry.request::<sessions::recovery::CancelRecovery>("recovery", "CancelRecoveryRequest")?;
    registry.response::<sessions::recovery::CancelRecoveryResponse>(
        "recovery",
        "CancelRecoveryResponse",
    )?;
    registry.request::<sessions::recovery::InterruptRequest>("recovery", "InterruptRequest")?;
    registry.response::<sessions::recovery::InterruptTargetResponse>(
        "recovery",
        "InterruptTargetResponse",
    )?;
    registry.response::<sessions::recovery::InterruptResponse>("recovery", "InterruptResponse")?;

    registry
        .response::<Success<decisions::DecisionResult>>("decisions", "ReviewDecisionResponse")?;
    registry.request::<decisions::DecisionRequest>("decisions", "ReviewDecisionRequest")?;
    registry.request::<decisions::CheckpointRequest>("decisions", "ReviewCheckpointRequest")?;

    registry.response::<Success<notifications::NotificationPage>>(
        "notifications",
        "NotificationPageResponse",
    )?;
    registry.response::<Success<notifications::NotificationDetail>>(
        "notifications",
        "ViewNotificationResponse",
    )?;
    registry.response::<Success<notifications::StateResult>>(
        "notifications",
        "NotificationStateResponse",
    )?;
    registry.request::<notifications::StateRequest>("notifications", "NotificationStateRequest")?;

    registry
        .response::<Success<followups::Enrollment>>("followups", "FollowupEnrollmentResponse")?;
    registry.response::<Success<followups::FollowupPreferences>>(
        "followups",
        "FollowupPreferencesResponse",
    )?;
    registry
        .response::<Success<followups::MonitorReceipt>>("followups", "FollowupMonitorResponse")?;
    registry.response::<followups::ResultsResponse>("followups", "FollowupResultsResponse")?;
    registry
        .response::<followups::AssessmentsResponse>("followups", "FollowupAssessmentsResponse")?;
    registry.request::<followups::PreferencesRequest>("followups", "FollowupPreferencesRequest")?;
    registry.request::<followups::ConfigureRequest>("followups", "FollowupConfigureRequest")?;
    registry.request::<followups::MonitorRequest>("followups", "FollowupMonitorRequest")?;

    registry.response::<Success<Option<actions::PublicationAction>>>(
        "actions",
        "CurrentActionResponse",
    )?;

    registry.response::<Success<reports::ReportView>>("reports", "ReportViewResponse")?;
    registry.response::<Success<reports::ReportHistory>>("reports", "ReportHistoryResponse")?;
    registry.response::<Success<reports::ReportSection>>("reports", "ReportSectionResponse")?;
    registry.response::<Success<reports::ReportWindow>>("reports", "ReportWindowResponse")?;
    registry.response::<reports::table::ReportTableResponse>("reports", "ReportTableResponse")?;
    registry.response::<Success<reports::ReportContext>>("reports", "ReportContextResponse")?;
    registry.request::<reports::FeedbackRequest>("reports", "ReportFeedbackRequest")?;
    registry.request::<reports::DispositionRequest>("reports", "ReportDispositionRequest")?;
    registry
        .response::<Success<reports::DispositionReceipt>>("reports", "ReportDispositionResponse")?;
    registry.request::<reports::ViewedRequest>("reports", "ReportViewedRequest")?;
    registry.response::<Success<reports::ViewedReceipt>>("reports", "ReportViewedResponse")?;
    registry.request::<reports::QuoteResolveRequest>("reports", "ReportQuoteResolveRequest")?;
    registry
        .response::<Success<reports::ResolvedQuote>>("reports", "ReportQuoteResolveResponse")?;

    Ok(json!({
        "$schema": DRAFT_2020_12,
        DEFINITIONS: registry.definitions,
    }))
}

/// Draft 2020-12, with each `$ref` that has sibling keywords moved into `allOf`. Both forms mean
/// the same, but json-schema-to-typescript merges a `$ref`'s siblings over the referenced schema
/// key by key, so a sibling `properties` would replace the referenced type's fields.
fn contract_settings() -> SchemaSettings {
    SchemaSettings::draft2020_12().with_transform(RemoveRefSiblings::default())
}

fn rewrite_references(schema: &mut Value, renames: &BTreeMap<String, String>) {
    match schema {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref")
                && let Some(prefix) = reference.strip_prefix(DEFINITION_PREFIX)
                && let Some(mapped) = renames.get(prefix)
            {
                *reference = format!("{DEFINITION_PREFIX}{mapped}");
            }
            for value in object.values_mut() {
                rewrite_references(value, renames);
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_references(item, renames);
            }
        }
        _ => (),
    }
}
