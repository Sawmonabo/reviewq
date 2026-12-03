//! What the browser is told about every provider this build has: each agent, Git hosting
//! service and issue tracker, with the names, marks, logos and settings fields the screens draw.
//! The service writes the lists into the page it serves, and answers them on one route for the
//! development server.

use serde::Serialize;

use crate::ids::ProviderId;

/// The three lists, each in the order the build lists its providers.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLists {
    pub agents: Vec<AgentProviderInfo>,
    pub git_hosting: Vec<GitHostingProviderInfo>,
    pub issue_trackers: Vec<IssueTrackerProviderInfo>,
}

/// One agent, as the browser draws and chooses it.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderInfo {
    pub id: ProviderId,
    /// The display name, the agent's full name.
    pub name: String,
    /// The short name, which sentences use for the agent.
    pub short_name: String,
    pub mark: Mark,
    /// How a person types ReviewQ's command in the agent, such as `/reviewq`.
    pub command_prefix: String,
    /// The forms that select this agent at first.
    pub preselected_for: Vec<Preselect>,
    /// The agent's place in a sentence that names every agent.
    pub sentence_order: u8,
    /// What ReviewQ adds to the agent, such as `plugin`.
    pub add_on: String,
    pub capabilities: AgentCapabilityInfo,
}

/// The agent's mark: one SVG path on a 24 by 24 box.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub path: String,
    pub stroke_width: f32,
    pub round_caps: bool,
}

/// A form that can select an agent at first.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Preselect {
    Launch,
    Register,
}

/// What the browser draws differently for an agent.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilityInfo {
    pub delivered_messages: DeliveredMessages,
    /// Whether ReviewQ can resume the agent's lost sessions.
    pub recovers_lost_session: bool,
}

/// Which copy of a delivered message the browser shows first.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveredMessages {
    /// The receipt shows over the transcript's copy, and pending rows show in every state.
    ReceiptFirst,
    /// The transcript's copy shows, and pending rows show only when uncertain or rejected.
    TranscriptFirst,
}

/// One Git hosting service, as the browser draws its connection and its links.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitHostingProviderInfo {
    pub id: ProviderId,
    pub name: String,
    pub summary: String,
    /// The logo, as SVG text.
    pub logo: String,
    /// The connection's settings fields, in drawing order.
    pub fields: Vec<SettingsFieldInfo>,
    pub merge_request_link: LinkRule,
    /// The status column of a report that the service's confirmations go in.
    pub report_column: String,
    pub update_label: CountLabel,
    /// Added to a merge request's web address for its changes.
    pub changes_suffix: String,
    pub profile_link: ProfileLink,
}

/// One issue tracker, as the browser draws its connection.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerProviderInfo {
    pub id: ProviderId,
    pub name: String,
    pub short_name: String,
    pub summary: String,
    /// The logo, as SVG text.
    pub logo: String,
    /// The connection's settings fields, in drawing order.
    pub fields: Vec<SettingsFieldInfo>,
}

/// What a merge request's web address looks like, as a person types one.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LinkRule {
    pub schemes: Vec<String>,
    /// A pattern the address's path matches.
    pub path_pattern: String,
    pub placeholder: String,
}

/// A label for one item and for several.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct CountLabel {
    pub one: String,
    pub many: String,
}

/// A user's profile path, with `{username}` in it, for a username that matches the pattern.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileLink {
    pub path: String,
    pub username_pattern: String,
}

/// One field of a connection's settings. The token is the `password` field; its value never
/// comes back from the service.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsFieldInfo {
    /// The field's key in the connection's values, such as `origin`.
    pub key: String,
    pub label: String,
    pub input: FieldInput,
    pub placeholder: Option<String>,
    /// The values a `choice` field offers, in order.
    pub choices: Vec<FieldChoice>,
    pub default: Option<String>,
}

/// How a settings field is entered. The token is the `Password` field.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldInput {
    Url,
    Email,
    Password,
    Choice,
}

/// One value a `choice` field offers, and its label.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct FieldChoice {
    pub value: String,
    pub label: String,
}
