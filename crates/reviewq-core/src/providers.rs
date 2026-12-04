//! What core holds of each provider, and the checks every Git hosting and issue tracker
//! provider makes the same way.

use std::borrow::Cow;
use std::time::Duration;

use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::providers::{self as lists, ProviderLists};
use reviewq_protocol::tools::ToolNames;
use url::Url;

use crate::error::{ProblemKind, ProviderProblem};
use crate::providers::agents::capabilities::QuestionAnswers;
use crate::providers::agents::descriptor::AgentDescriptor;
use crate::providers::agents::registry::{AgentRegistry, RegisteredAgent};
use crate::providers::agents::transcript::TranscriptFormat;
use crate::providers::connections::{SettingsField, VerifiedAccount};
use crate::providers::git_hosting::descriptor::GitHostingDescriptor;
use crate::providers::git_hosting::registry::GitHostingRegistry;
use crate::providers::issue_trackers::descriptor::IssueTrackerDescriptor;
use crate::providers::issue_trackers::registry::IssueTrackerRegistry;
use crate::{Error, Result};

pub mod agents;
pub mod connections;
pub mod git_hosting;
pub mod http;
pub mod ids;
pub mod issue_trackers;
pub mod paging;
#[cfg(test)]
pub(crate) mod stand_ins;

/// The built providers of all three kinds, which core features look a provider up in, and what
/// the browser is told about them.
pub struct Registries {
    agents: AgentRegistry,
    git_hosting: GitHostingRegistry,
    issue_trackers: IssueTrackerRegistry,
    /// Built once here: no provider is added, removed or changed after start-up.
    lists: ProviderLists,
}

impl Registries {
    /// Holds the three registries and builds the provider lists. `Internal` when providers of two
    /// kinds share an ID, since one notifications column holds both agent and Git hosting
    /// sources, or when an agent's ID is not a provider ID: ReviewQ does not start.
    pub fn new(
        agents: AgentRegistry,
        git_hosting: GitHostingRegistry,
        issue_trackers: IssueTrackerRegistry,
    ) -> Result<Self> {
        let mut ids: Vec<&'static str> = Vec::new();
        for id in agents
            .iter()
            .map(|agent| agent.provider.descriptor().id)
            .chain(git_hosting.iter().map(|provider| provider.descriptor().id))
            .chain(
                issue_trackers
                    .iter()
                    .map(|provider| provider.descriptor().id),
            )
        {
            if ids.contains(&id) {
                return Err(Error::Internal);
            }
            ids.push(id);
        }
        let lists = ProviderLists {
            agents: agents.iter().map(agent_info).collect::<Result<_>>()?,
            git_hosting: git_hosting
                .iter()
                .map(|provider| git_hosting_info(provider.descriptor()))
                .collect::<Result<_>>()?,
            issue_trackers: issue_trackers
                .iter()
                .map(|provider| issue_tracker_info(provider.descriptor()))
                .collect::<Result<_>>()?,
        };
        Ok(Self {
            agents,
            git_hosting,
            issue_trackers,
            lists,
        })
    }

    pub fn agents(&self) -> &AgentRegistry {
        &self.agents
    }

    pub fn git_hosting(&self) -> &GitHostingRegistry {
        &self.git_hosting
    }

    pub fn issue_trackers(&self) -> &IssueTrackerRegistry {
        &self.issue_trackers
    }

    /// The error sentences of the Git hosting or issue tracker provider whose ID is `provider`,
    /// such as the ID a stored failure keeps; `None` when no such provider is built.
    pub fn texts(&self, provider: &ProviderId) -> Option<&'static ProviderTexts> {
        self.git_hosting
            .get(provider)
            .map(|found| found.descriptor().texts)
            .or_else(|_| {
                self.issue_trackers
                    .get(provider)
                    .map(|found| found.descriptor().texts)
            })
            .ok()
    }

    /// The format of `agent`'s own transcript files, whether or not the agent is set up here.
    pub fn transcript_format(&self, agent: &ProviderId) -> Result<&'static dyn TranscriptFormat> {
        Ok(self.agents.get(agent)?.provider.transcript())
    }

    /// What the browser is told about every provider: each descriptor's listed values and each
    /// agent's `recovers_lost_session`, without the values only core reads.
    pub fn provider_lists(&self) -> &ProviderLists {
        &self.lists
    }

    /// The provider names the texts an agent reads from a tool give, from the installed
    /// providers' descriptors (see [`tool_names`]).
    pub fn tool_names(&self) -> Result<ToolNames> {
        tool_names(
            self.agents.iter().map(|agent| agent.provider.descriptor()),
            self.git_hosting
                .iter()
                .map(|provider| provider.descriptor()),
            self.issue_trackers
                .iter()
                .map(|provider| provider.descriptor()),
        )
    }
}

/// A provider's error sentences: one function that writes the sentence for each kind of
/// problem, with the wait when the provider named one. A kind the provider never raises gives
/// core's "ReviewQ could not complete this request."
#[derive(Clone, Debug)]
pub struct ProviderTexts {
    /// The provider's stored name, its ID, made with [`ProviderId::from_static`] so every
    /// problem clones it without a copy.
    pub provider: ProviderId,
    pub sentence: fn(ProblemKind, Option<Duration>) -> Cow<'static, str>,
}

impl ProviderTexts {
    /// The problem of `kind` in this provider's words. Only a [`ProblemKind::RateLimited`]
    /// problem keeps `retry_after`.
    pub fn problem(&self, kind: ProblemKind, retry_after: Option<Duration>) -> ProviderProblem {
        ProviderProblem {
            provider: self.provider.clone(),
            kind,
            message: (self.sentence)(kind, retry_after),
            retry_after: retry_after.filter(|_| kind == ProblemKind::RateLimited),
        }
    }
}

/// The provider names the texts an agent reads from a tool give, each kind by its short names,
/// and the Git hosting provider's note ID form, from the descriptors of the providers a build
/// holds. The agents are named by how their questions are answered. `Internal` unless exactly
/// one Git hosting provider is given, since the tools read one note ID form. The running
/// service and the release build both take the names from here.
pub fn tool_names<'a>(
    agents: impl IntoIterator<Item = &'a AgentDescriptor>,
    git_hosting: impl IntoIterator<Item = &'a GitHostingDescriptor>,
    issue_trackers: impl IntoIterator<Item = &'a IssueTrackerDescriptor>,
) -> Result<ToolNames> {
    let mut hosts = git_hosting.into_iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return Err(Error::Internal);
    };
    let agents: Vec<_> = agents.into_iter().collect();
    let answering = |answers| {
        let names: Vec<_> = agents
            .iter()
            .filter(|agent| agent.capabilities.question_answers == answers)
            .map(|agent| agent.short_name)
            .collect();
        names.join(" or ")
    };
    let trackers: Vec<_> = issue_trackers
        .into_iter()
        .map(|tracker| tracker.short_name)
        .collect();
    Ok(ToolNames {
        git_hosting: host.short_name.to_owned(),
        issue_tracker: trackers.join(" or "),
        answers_by_tool: answering(QuestionAnswers::Pending),
        answers_elsewhere: answering(QuestionAnswers::Held),
        note_id: host.note_id,
        agents: agents.iter().map(|agent| agent.id.to_owned()).collect(),
    })
}

/// `Conflict` when a pinned account exists and the service now answers as someone else.
pub fn check_account(account: Option<&VerifiedAccount>, observed: &str) -> Result<(), Error> {
    if account.is_some_and(|account| account.identity.id != observed) {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// A saved service address: `https://` and a host with nothing after it, or, in validation
/// mode (`fixture`), `http` or `https` on a loopback address.
pub fn origin(value: &str, fixture: bool) -> Result<Url, Error> {
    if value.len() > 512 || value.chars().any(char::is_control) {
        return Err(Error::InvalidRequest);
    }
    let url = Url::parse(value).map_err(|_| Error::InvalidRequest)?;
    let scheme = if fixture {
        http::is_loopback(&url) && matches!(url.scheme(), "http" | "https")
    } else {
        url.scheme() == "https"
    };
    if !scheme
        || url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::InvalidRequest);
    }
    Ok(url)
}

/// A stored origin or site parsed once, for a provider to build web links under; `Internal`
/// when it is not a URL that can hold a path.
pub fn link_base(value: &str) -> Result<Url, Error> {
    Url::parse(value)
        .ok()
        .filter(|url| !url.cannot_be_a_base())
        .ok_or(Error::Internal)
}

/// A label a service sent, kept when it is not blank, at most `max` bytes and free of
/// control characters; `Unavailable` otherwise.
pub fn safe_label(value: &str, max: usize) -> Result<String, Error> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(Error::Unavailable);
    }
    Ok(value.to_owned())
}

/// A list row's label as shown: each control character a space, cut to at most `max` bytes by
/// [`kept_text`], and the row's `id` when nothing but spaces is left. One odd label never
/// fails the page that holds it.
pub fn shown_label(value: &str, max: usize, id: &str) -> String {
    let text = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let text = kept_text(text, max);
    if text.trim().is_empty() {
        id.to_owned()
    } else {
        text
    }
}

/// `text` cut to at most `limit` bytes at a character boundary. When the cut splits a word,
/// the digits it ends in go too, so `ABC-123` cut after `ABC-12` names no ticket rather than
/// the wrong one.
pub fn kept_text(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let end = text.floor_char_boundary(limit);
        let split = text[end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
        text.truncate(end);
        if split {
            let whole = text.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            text.truncate(whole);
        }
    }
    text
}

fn agent_info(agent: &RegisteredAgent) -> Result<lists::AgentProviderInfo> {
    let descriptor = agent.provider.descriptor();
    Ok(lists::AgentProviderInfo {
        id: provider_id(descriptor.id)?,
        name: descriptor.name.to_owned(),
        short_name: descriptor.short_name.to_owned(),
        mark: lists::Mark {
            path: descriptor.mark.path.to_owned(),
            stroke_width: descriptor.mark.stroke_width,
            round_caps: descriptor.mark.round_caps,
        },
        command_prefix: descriptor.command_prefix.to_owned(),
        preselected_for: descriptor.preselected_for.to_vec(),
        sentence_order: descriptor.sentence_order,
        add_on: descriptor.add_on.to_owned(),
        capabilities: lists::AgentCapabilityInfo {
            delivered_messages: descriptor.capabilities.delivered_messages,
            recovers_lost_session: agent.recovers_lost_session,
        },
    })
}

fn git_hosting_info(descriptor: &GitHostingDescriptor) -> Result<lists::GitHostingProviderInfo> {
    let (one, many) = descriptor.update_label;
    Ok(lists::GitHostingProviderInfo {
        id: provider_id(descriptor.id)?,
        name: descriptor.name.to_owned(),
        summary: descriptor.summary.to_owned(),
        logo: descriptor.logo.to_owned(),
        fields: fields_info(descriptor.fields),
        merge_request_link: lists::LinkRule {
            schemes: descriptor
                .merge_request_link
                .schemes
                .iter()
                .map(|&scheme| scheme.to_owned())
                .collect(),
            path_pattern: descriptor.merge_request_link.path_pattern.to_owned(),
            placeholder: descriptor.merge_request_link.placeholder.to_owned(),
        },
        report_column: descriptor.report_column.to_owned(),
        update_label: lists::CountLabel {
            one: one.to_owned(),
            many: many.to_owned(),
        },
        changes_suffix: descriptor.changes_suffix.to_owned(),
        profile_link: lists::ProfileLink {
            path: descriptor.profile_link.path.to_owned(),
            username_pattern: descriptor.profile_link.username_pattern.to_owned(),
        },
    })
}

fn issue_tracker_info(
    descriptor: &IssueTrackerDescriptor,
) -> Result<lists::IssueTrackerProviderInfo> {
    Ok(lists::IssueTrackerProviderInfo {
        id: provider_id(descriptor.id)?,
        name: descriptor.name.to_owned(),
        short_name: descriptor.short_name.to_owned(),
        summary: descriptor.summary.to_owned(),
        logo: descriptor.logo.to_owned(),
        fields: fields_info(descriptor.fields),
    })
}

fn fields_info(fields: &[SettingsField]) -> Vec<lists::SettingsFieldInfo> {
    fields
        .iter()
        .map(|field| lists::SettingsFieldInfo {
            key: field.key.to_owned(),
            label: field.label.to_owned(),
            input: field.input,
            placeholder: field.placeholder.map(str::to_owned),
            choices: field
                .choices
                .iter()
                .map(|choice| lists::FieldChoice {
                    value: choice.value.to_owned(),
                    label: choice.label.to_owned(),
                })
                .collect(),
            default: field.default.map(str::to_owned),
        })
        .collect()
}

fn provider_id(id: &str) -> Result<ProviderId> {
    ProviderId::new(id).map_err(|_| Error::Internal)
}
