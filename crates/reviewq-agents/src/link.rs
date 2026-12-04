//! The link exchange every agent shares: the protocol check of a link or registration request,
//! the reply the link routes write and the link commands read, and the text a link command
//! prints.

use std::borrow::Cow;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_protocol::api::queue::UnfinishedLookup;
use reviewq_protocol::ids::{PageCursor, ReviewId, RunId, SessionKey};
use reviewq_protocol::reply::{self, Success};
use serde::{Deserialize, Serialize};

use crate::commands::Failure;

/// What the person needs to know about the agent's hooks after a link.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HooksNotice {
    /// The agent does not trust them, and could not be made to.
    Pending,
    /// The agent trusts them, but ReviewQ has a reason to believe the linked conversation does
    /// not run them.
    Restart,
}

/// The reply to a successful link: the linked review with its lead, the rule the model reads
/// once linked, and what to tell the person about the agent's hooks, when anything.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Linked {
    pub(crate) review_id: ReviewId,
    pub(crate) run_id: RunId,
    pub(crate) lead_session_key: SessionKey,
    /// Always written by the link routes; absent from a registration reply that carries none.
    #[serde(default)]
    pub(crate) rule: Option<Cow<'static, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) hooks_notice: Option<HooksNotice>,
}

impl Linked {
    /// The reply to linking `lead`, with the standing `rule` and, when anything,
    /// `hooks_notice`.
    pub(crate) fn new(lead: &LeadTarget, rule: &str, hooks_notice: Option<HooksNotice>) -> Self {
        Self {
            review_id: lead.review_id().clone(),
            run_id: lead.run_id().clone(),
            lead_session_key: lead.session_key().clone(),
            rule: Some(Cow::Owned(rule.to_owned())),
            hooks_notice,
        }
    }
}

/// What a link route answered: the link, or a lookup of its target that has not finished, with
/// the cursor the same request goes on from.
pub(crate) enum LinkReply {
    Linked(Linked),
    Unfinished(PageCursor),
}

/// A successful link reply's data, as the link route writes either kind.
#[derive(Deserialize)]
#[serde(untagged)]
enum LinkData {
    Unfinished(UnfinishedLookup),
    Linked(Linked),
}

/// Refuses a link or registration request of a protocol version other than 1.
pub(crate) fn protocol(version: u16) -> Result<(), Error> {
    if version != 1 {
        return Err(Error::PreconditionFailed);
    }
    Ok(())
}

/// The link a link route answered with `status` and `body`, or the sentence for its refusal.
pub(crate) fn link_result(status: u16, body: &[u8]) -> Result<LinkReply, Failure> {
    if !(200..300).contains(&status) {
        let message = match status {
            401 => "ReviewQ did not accept the credential for this link.",
            404 => "The conversation or requested review could not be verified.",
            409 => {
                if let Ok(reply::Failure {
                    candidates: Some(candidates),
                    ..
                }) = serde_json::from_slice(body)
                {
                    return Err(format!(
                        "Choose one of these reviews and link its URL.\n{}",
                        candidates.join("\n")
                    )
                    .into());
                }
                "This conversation is already linked to a different review."
            }
            412 => "Reload the ReviewQ integration in this client and try again.",
            _ => "The service could not link the current conversation.",
        };
        return Err(message.into());
    }
    Ok(
        match serde_json::from_slice::<Success<LinkData>>(body)?.data {
            LinkData::Linked(linked) => LinkReply::Linked(linked),
            LinkData::Unfinished(unfinished) => LinkReply::Unfinished(unfinished.cursor),
        },
    )
}

/// What a link command prints for `linked` in the agent named `name`: the review's address on
/// the dashboard at `browser`, and where to continue.
pub(crate) fn link_text(browser: &str, linked: &Linked, name: &str) -> Result<String, Failure> {
    let mut url = url::Url::parse(&format!("http://{browser}/"))?;
    url.query_pairs_mut()
        .append_pair("reviewId", linked.review_id.as_str())
        .append_pair("runId", linked.run_id.as_str())
        .append_pair("tab", "agent");
    Ok(format!(
        "Linked this {name} conversation.\n{url}\nContinue the review in this terminal or open it with ReviewQ."
    ))
}
