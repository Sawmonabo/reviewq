//! Writes one schema of every registered API, event and fixed number type to the path it is
//! given. The Makefile writes it to `target/schema/api.schema.json`, and the browser types are
//! generated from it: json-schema-to-typescript writes them as one text, and the
//! `--browser-modules` mode splits that text into one module per area.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use reviewq_protocol::api::launch::LAUNCH_WAIT;
use reviewq_protocol::api::notifications::desktop::{BrowserFrame, DesktopFrame};
use reviewq_protocol::api::{
    actions, changes, decisions, followups, launch, markdown, notifications, queue, reports,
    sessions, settings, system, tickets, transcripts,
};
use reviewq_protocol::events::{Invalidation, ResetEvent};
use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::providers::ProviderLists;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_protocol::{Failure, Success};
use schemars::{JsonSchema, generate::SchemaSettings, transform::RemoveRefSiblings};
use serde_json::{Value, json};

#[path = "export-schema/modules.rs"]
mod modules;
#[cfg(test)]
#[path = "export-schema/tests.rs"]
mod tests;

const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";
/// Where draft 2020-12 keeps shared definitions, as a key and as a reference prefix.
const DEFINITIONS: &str = "$defs";
const DEFINITION_PREFIX: &str = "#/$defs/";
/// The title of the schema itself, which json-schema-to-typescript also declares as a type.
const SCHEMA_TITLE: &str = "ApiSchema";

/// The definitions written so far, and the area each root was registered for: the protocol
/// module its type comes from, which names the browser module that declares it.
#[derive(Default)]
struct Registry {
    definitions: BTreeMap<String, Value>,
    roots: BTreeMap<&'static str, &'static str>,
}

impl Registry {
    fn response<T: JsonSchema>(
        &mut self,
        area: &'static str,
        name: &'static str,
    ) -> Result<(), Box<dyn Error>> {
        self.register::<T>("responses", area, name, contract_settings().for_serialize())
    }

    fn request<T: JsonSchema>(
        &mut self,
        area: &'static str,
        name: &'static str,
    ) -> Result<(), Box<dyn Error>> {
        self.register::<T>(
            "requests",
            area,
            name,
            contract_settings().for_deserialize(),
        )
    }

    fn event<T: JsonSchema>(
        &mut self,
        area: &'static str,
        name: &'static str,
    ) -> Result<(), Box<dyn Error>> {
        self.register::<T>("events", area, name, contract_settings().for_serialize())
    }

    fn register<T: JsonSchema>(
        &mut self,
        group: &'static str,
        area: &'static str,
        name: &'static str,
        settings: SchemaSettings,
    ) -> Result<(), Box<dyn Error>> {
        if self.roots.insert(name, area).is_some() {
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
    fn fixed_number(
        &mut self,
        area: &'static str,
        name: &'static str,
        value: u128,
    ) -> Result<(), Box<dyn Error>> {
        if self.roots.insert(name, area).is_some() {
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
    let registry = registry()?;
    if path == "--browser-modules" {
        let mut paths = std::env::args().skip(2);
        let (Some(types), Some(folder)) = (paths.next(), paths.next()) else {
            return Err("give the types json-schema-to-typescript wrote and the folder".into());
        };
        let text = fs::read_to_string(types)?;
        return modules::write(&text, &registry.roots, SCHEMA_TITLE, Path::new(&folder));
    }
    let schema = json!({
        "$schema": DRAFT_2020_12,
        "title": SCHEMA_TITLE,
        DEFINITIONS: registry.definitions,
    });
    let mut text = serde_json::to_string_pretty(&schema)?;
    text.push('\n');
    fs::write(path, text)?;
    Ok(())
}

/// Every registered API, event and fixed number type, each under its registered name; the
/// schema holds them as draft 2020-12 definitions.
fn registry() -> Result<Registry, Box<dyn Error>> {
    let mut registry = Registry::default();
    registry.request::<EventCursor>("ids", "EventReplayCursor")?;
    registry.response::<Failure>("reply", "Failure")?;
    registry.event::<Invalidation>("events", "InvalidateEvent")?;
    registry.event::<ResetEvent>("events", "ResetEvent")?;
    registry.request::<BrowserFrame>("notifications", "BrowserFrame")?;
    registry.response::<DesktopFrame<'static>>("notifications", "DesktopFrame")?;
    registry.fixed_number("tools", "LongDeadlineMs", LONG.as_millis())?;
    registry.fixed_number("launch", "LaunchWaitMs", LAUNCH_WAIT.as_millis())?;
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

    registry.response::<Success<ProviderLists>>("providers", "ProviderListsResponse")?;

    registry.response::<system::SystemFactsResponse>("system", "SystemFactsResponse")?;
    registry.request::<system::LoginStartRequest>("system", "LoginStartRequest")?;
    registry.response::<system::LoginStartResponse>("system", "LoginStartResponse")?;
    registry.request::<system::UninstallRequest>("system", "UninstallRequest")?;

    registry.response::<queue::QueuePageResponse>("queue", "QueuePageResponse")?;
    registry.request::<queue::sprints::LoadSprintsRequest>("queue", "LoadSprintsRequest")?;
    registry.response::<queue::sprints::LoadSprintsResponse>("queue", "LoadSprintsResponse")?;
    registry.response::<queue::runs::RunCardsResponse>("queue", "RunCardsResponse")?;
    registry.response::<queue::archive::ArchivePageResponse>("queue", "ArchivePageResponse")?;
    registry.response::<queue::ReviewOverviewResponse>("queue", "ReviewOverviewResponse")?;
    registry.response::<queue::ReviewSelectionResponse>("queue", "ReviewSelectionResponse")?;
    registry.response::<queue::RefreshResponse>("queue", "RefreshResponse")?;
    registry.response::<Success<queue::QueueSync>>("queue", "QueueSyncResponse")?;
    registry.request::<queue::tracking::TrackReviewRequest>("queue", "TrackReviewRequest")?;
    registry.response::<queue::tracking::TrackReviewResponse>("queue", "TrackReviewResponse")?;
    registry.response::<tickets::TicketDetailResponse>("tickets", "TicketDetailResponse")?;
    registry.response::<tickets::TicketCommentsResponse>("tickets", "TicketCommentsResponse")?;

    registry.response::<sessions::RunDetailResponse>("sessions", "RunDetailResponse")?;
    registry.response::<sessions::TerminalResponse>("sessions", "TerminalResponse")?;
    registry.request::<sessions::RegisterSessionRequest>("sessions", "RegisterSessionRequest")?;
    registry
        .response::<sessions::RegisteredSessionResponse>("sessions", "RegisteredSessionResponse")?;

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
        .response::<transcripts::TranscriptPageResponse>("transcripts", "TranscriptPageResponse")?;
    registry.response::<transcripts::navigation::TranscriptNavigationResponse>(
        "transcripts",
        "TranscriptNavigationResponse",
    )?;
    registry.response::<transcripts::navigation::TranscriptPlanResponse>(
        "transcripts",
        "TranscriptPlanResponse",
    )?;
    registry.response::<transcripts::TranscriptResultResponse>(
        "transcripts",
        "TranscriptResultResponse",
    )?;
    registry.response::<transcripts::TranscriptPartPageResponse>(
        "transcripts",
        "TranscriptPartPageResponse",
    )?;
    registry.response::<transcripts::TranscriptContentResponse>(
        "transcripts",
        "TranscriptContentResponse",
    )?;
    registry.response::<transcripts::TranscriptDocumentResponse>(
        "transcripts",
        "TranscriptDocumentResponse",
    )?;
    registry.response::<transcripts::search::TranscriptSearchResponse>(
        "transcripts",
        "TranscriptSearchResponse",
    )?;
    registry.response::<transcripts::search::TranscriptSearchDestinationResponse>(
        "transcripts",
        "TranscriptSearchDestinationResponse",
    )?;

    registry.response::<markdown::MarkdownScanResponse>("markdown", "MarkdownScanResponse")?;
    registry.response::<markdown::MarkdownCutsResponse>("markdown", "MarkdownCutsResponse")?;

    registry.request::<sessions::SendMessageRequest>("sessions", "SendMessageRequest")?;
    registry
        .response::<sessions::DeliveryReceiptResponse>("sessions", "DeliveryReceiptResponse")?;
    registry.response::<Success<sessions::messages::MessageHistoryPage>>(
        "sessions",
        "MessageHistoryPageResponse",
    )?;

    registry.response::<launch::RunCatalogResponse>("launch", "RunCatalogResponse")?;
    registry.response::<launch::PreviewResponse>("launch", "RunPreviewResponse")?;
    registry.response::<launch::ReceiptResponse>("launch", "LaunchReceiptResponse")?;
    registry.response::<launch::CancelResponse>("launch", "LaunchCancelResponse")?;
    registry.request::<launch::RunCatalogRequest>("launch", "RunCatalogRequest")?;
    registry.request::<launch::PrepareRequest>("launch", "RunPrepareRequest")?;
    registry.request::<launch::StartRequest>("launch", "RunStartRequest")?;

    registry.response::<sessions::questions::FormsResponse>("sessions", "QuestionFormsResponse")?;
    registry
        .response::<sessions::questions::AnswerResponse>("sessions", "QuestionAnswerResponse")?;
    registry.request::<sessions::questions::Answer>("sessions", "QuestionAnswerRequest")?;

    registry.response::<sessions::recovery::RecoveryPreferencesResponse>(
        "sessions",
        "RecoveryPreferencesResponse",
    )?;
    registry.request::<sessions::recovery::SavePreferences>(
        "sessions",
        "SaveRecoveryPreferencesRequest",
    )?;
    registry.response::<sessions::recovery::RecoveryStateResponse>(
        "sessions",
        "RecoveryStateResponse",
    )?;
    registry.request::<sessions::recovery::CancelRecovery>("sessions", "CancelRecoveryRequest")?;
    registry.response::<sessions::recovery::CancelRecoveryResponse>(
        "sessions",
        "CancelRecoveryResponse",
    )?;
    registry.request::<sessions::recovery::InterruptRequest>("sessions", "InterruptRequest")?;
    registry.response::<sessions::recovery::InterruptTargetResponse>(
        "sessions",
        "InterruptTargetResponse",
    )?;
    registry.response::<sessions::recovery::InterruptResponse>("sessions", "InterruptResponse")?;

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
    registry
        .response::<reports::table::ReportTableResponse>("reports::table", "ReportTableResponse")?;
    registry.response::<reports::outline::ReportOutlineResponse>(
        "reports::outline",
        "ReportOutlineResponse",
    )?;
    registry.response::<reports::outline::ReportScanTextResponse>(
        "reports::outline",
        "ReportScanTextResponse",
    )?;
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

    Ok(registry)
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
