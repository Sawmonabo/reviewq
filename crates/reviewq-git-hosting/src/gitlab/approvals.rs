//! A merge request's approvals and approval rules, read around its head.

use std::fmt;
use std::io;
use std::path::PathBuf;

use reviewq_core::Error;
use reviewq_core::changes::spool::Spool;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::discussions::{
    ApprovalFacts, ApprovalRule, ApprovalView, Approver,
};
use reviewq_core::providers::http::ResponseReader;
use reviewq_core::providers::shown_label;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{ApprovalRuleId, UserId};
use reviewq_protocol::timestamp::Timestamp;
use serde::de::{DeserializeSeed, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::client::{GitLab, User, gitlab_id, number, valid_id};

/// The most of the user reply read to learn who the token belongs to.
const ACTOR_BYTES: usize = 32 * 1024;

/// An approval document as it streams in.
type Document = serde_json::Deserializer<serde_json::de::IoRead<ResponseReader>>;

/// The approvals document as it is kept: its counts, and its approvers in a spool.
struct ApprovalState {
    project_id: Option<u64>,
    iid: Option<u64>,
    approved: Option<bool>,
    approvals_required: Option<u32>,
    approvals_left: Option<u32>,
    approvers: Spool<Approver>,
}

/// Reads the approvals document as it streams past, keeping each approver in a spool made in
/// `data_dir`. A spool's refusal goes to `failed`.
struct ApprovalDocument<'a> {
    data_dir: PathBuf,
    failed: &'a mut Option<Error>,
}

impl<'de> DeserializeSeed<'de> for ApprovalDocument<'_> {
    type Value = ApprovalState;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<ApprovalState, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ApprovalDocument<'_> {
    type Value = ApprovalState;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an approvals document")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<ApprovalState, A::Error> {
        let mut state = ApprovalState {
            project_id: None,
            iid: None,
            approved: None,
            approvals_required: None,
            approvals_left: None,
            approvers: Spool::new(self.data_dir),
        };
        while let Some(field) = fields.next_key::<String>()? {
            match field.as_str() {
                "project_id" => state.project_id = fields.next_value()?,
                "iid" => state.iid = fields.next_value()?,
                "approved" => state.approved = fields.next_value()?,
                "approvals_required" => state.approvals_required = fields.next_value()?,
                "approvals_left" => state.approvals_left = fields.next_value()?,
                "approved_by" => fields.next_value_seed(ApproverRows {
                    spool: &mut state.approvers,
                    failed: &mut *self.failed,
                })?,
                _ => {
                    fields.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(state)
    }
}

/// The approvers of the approvals document, each kept as it streams past.
struct ApproverRows<'a> {
    spool: &'a mut Spool<Approver>,
    failed: &'a mut Option<Error>,
}

impl<'de> DeserializeSeed<'de> for ApproverRows<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for ApproverRows<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of approvers")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<(), A::Error> {
        while let Some(row) = rows.next_element::<ApprovalActor>()? {
            if !valid_id(row.user.id) {
                continue;
            }
            if let Err(error) = approver(row).and_then(|kept| self.spool.push(&kept)) {
                *self.failed = Some(error);
                return Err(A::Error::custom("An approver could not be kept."));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ApprovalActor {
    user: User,
    approved_at: Option<String>,
}

/// The approval rules document as it is kept: its rules in a spool.
struct RuleDocument<'a> {
    data_dir: PathBuf,
    failed: &'a mut Option<Error>,
}

impl<'de> DeserializeSeed<'de> for RuleDocument<'_> {
    type Value = Spool<ApprovalRule>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Spool<ApprovalRule>, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for RuleDocument<'_> {
    type Value = Spool<ApprovalRule>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an approval rules document")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Spool<ApprovalRule>, A::Error> {
        let mut rules = Spool::new(self.data_dir);
        while let Some(field) = fields.next_key::<String>()? {
            if field == "rules" {
                fields.next_value_seed(RuleRows {
                    spool: &mut rules,
                    failed: &mut *self.failed,
                })?;
            } else {
                fields.next_value::<IgnoredAny>()?;
            }
        }
        Ok(rules)
    }
}

/// The rules of the approval rules document, each kept as it streams past.
struct RuleRows<'a> {
    spool: &'a mut Spool<ApprovalRule>,
    failed: &'a mut Option<Error>,
}

impl<'de> DeserializeSeed<'de> for RuleRows<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for RuleRows<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of approval rules")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<(), A::Error> {
        while let Some(rule) = rows.next_element::<Rule>()? {
            let Ok(id) = gitlab_id::<ApprovalRuleId>(rule.id) else {
                continue;
            };
            let kept = ApprovalRule {
                name: shown_label(&rule.name, 512, id.as_str()),
                id,
                approved: rule.approved,
                required: rule.approvals_required,
                approved_count: rule.approved_by.map(|count| count.0),
            };
            if let Err(error) = self.spool.push(&kept) {
                *self.failed = Some(error);
                return Err(A::Error::custom("An approval rule could not be kept."));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Rule {
    id: u64,
    name: String,
    approved: bool,
    approvals_required: u32,
    approved_by: Option<ApproverCount>,
}

/// How many people a rule lists as having approved, counted as the list streams past.
struct ApproverCount(usize);

impl<'de> Deserialize<'de> for ApproverCount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(ApproverCounter)
    }
}

/// Counts the listed users with a valid ID.
struct ApproverCounter;

impl<'de> Visitor<'de> for ApproverCounter {
    type Value = ApproverCount;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of users")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut users: A) -> Result<ApproverCount, A::Error> {
        let mut count = 0;
        while let Some(user) = users.next_element::<User>()? {
            if valid_id(user.id) {
                count += 1;
            }
        }
        Ok(ApproverCount(count))
    }
}

impl GitLab {
    pub(super) async fn approval_view(
        &self,
        source: MrIdentity,
        expected: Option<GitSha>,
        additional_reviewers: Vec<UserId>,
    ) -> Result<ApprovalView, Error> {
        if source.origin() != &self.identity {
            return Err(Error::NotFound);
        }
        let before = self
            .merge_request(source.project_id(), source.iid())
            .await?;
        let head = before.head_sha()?;
        if expected.as_ref().is_some_and(|expected| expected != &head) {
            return Err(Error::Conflict);
        }
        let (approvals, rules, account) = tokio::join!(
            self.read_approval_facts(&source),
            self.read_approval_rules(&source),
            self.approval_account(),
        );
        let approvals = tolerate_unavailable(approvals)?.flatten();
        let rules = tolerate_unavailable(rules)?.flatten();
        let account = tolerate_unavailable(account)?;
        let after = self
            .merge_request(source.project_id(), source.iid())
            .await?;
        if head != after.head_sha()? || before.updated_at != after.updated_at {
            return Err(Error::StaleRevision);
        }
        let mut reviewers = additional_reviewers;
        reviewers.extend(account.clone());
        let (approvals, approved) = match approvals {
            Some(facts) => {
                let (facts, approved) = look(facts, move |approvers| {
                    approvers.rows().try_fold(false, |approved, row| {
                        row.map(|person| approved || reviewers.contains(&person.id))
                    })
                })
                .await?;
                (Some(facts), Some(approved))
            }
            None => (None, None),
        };
        let personal_approval = approved.and_then(|approved| {
            if approved {
                Some(true)
            } else {
                account.is_some().then_some(false)
            }
        });
        Ok(ApprovalView {
            head,
            observed_at_ms: jiff::Timestamp::now().as_millisecond(),
            personal_approval,
            approvals,
            rules,
        })
    }

    pub(super) async fn approval_account(&self) -> Result<UserId, Error> {
        if let Some(account) = &self.account {
            return Ok(account.clone());
        }
        self.observe_authenticated_actor().await
    }

    pub(super) async fn observe_authenticated_actor(&self) -> Result<UserId, Error> {
        gitlab_id(self.user(ACTOR_BYTES).await?.id)
    }

    /// The approvals document, read through the streamed decoder with each approver kept in a
    /// spool; `None` when GitLab cannot show it.
    pub(super) async fn read_approval_facts(
        &self,
        source: &MrIdentity,
    ) -> Result<Option<ApprovalFacts>, Error> {
        let data_dir = self.scratch_dir.clone();
        let Some(state) = self
            .approval_response(source, "approvals", move |body| {
                decode_document(body, |document, failed| {
                    ApprovalDocument { data_dir, failed }.deserialize(document)
                })
            })
            .await?
        else {
            return Ok(None);
        };
        let project = number(source.project_id().as_str())?;
        let iid = number(source.iid().as_str())?;
        if state.project_id.is_some_and(|id| id != project) || state.iid.is_some_and(|id| id != iid)
        {
            return Err(Error::Conflict);
        }
        Ok(Some(ApprovalFacts {
            approved: state.approved,
            required: state.approvals_required,
            left: state.approvals_left,
            approvers: state.approvers,
        }))
    }

    /// The approval rules document, read through the streamed decoder with each rule kept in a
    /// spool; `None` when GitLab cannot show it.
    async fn read_approval_rules(
        &self,
        source: &MrIdentity,
    ) -> Result<Option<Spool<ApprovalRule>>, Error> {
        let data_dir = self.scratch_dir.clone();
        self.approval_response(source, "approval_state", move |body| {
            decode_document(body, |document, failed| {
                RuleDocument { data_dir, failed }.deserialize(document)
            })
        })
        .await
    }

    /// The approval document at `leaf`, fed to `decode` as it arrives; `None` when GitLab
    /// cannot show it.
    async fn approval_response<T: Send + 'static>(
        &self,
        source: &MrIdentity,
        leaf: &str,
        decode: impl FnOnce(ResponseReader) -> Result<T, Error> + Send + 'static,
    ) -> Result<Option<T>, Error> {
        let url = self.mr_url(source.project_id().as_str(), source.iid(), &[leaf])?;
        tolerate_unavailable(
            self.http
                .decoded(self.request(url), decode)
                .await
                .map(|(_, value)| value),
        )
    }
}

/// `look` at the kept approvers off the async threads, as a spool past memory is read from its
/// file.
pub(super) async fn look<R: Send + 'static>(
    facts: ApprovalFacts,
    look: impl FnOnce(&Spool<Approver>) -> io::Result<R> + Send + 'static,
) -> Result<(ApprovalFacts, R), Error> {
    tokio::task::spawn_blocking(move || {
        let seen = look(&facts.approvers).map_err(|_| Error::Internal)?;
        Ok((facts, seen))
    })
    .await
    .map_err(|_| Error::Internal)?
}

/// Decodes one whole approval document from `body` with `decode`. A spool's refusal, which
/// `decode` puts in its second argument, is the answer; any other failure is `Unavailable`.
fn decode_document<T>(
    body: ResponseReader,
    decode: impl FnOnce(&mut Document, &mut Option<Error>) -> Result<T, serde_json::Error>,
) -> Result<T, Error> {
    let mut failed = None;
    let mut document = serde_json::Deserializer::from_reader(body);
    decode(&mut document, &mut failed)
        .and_then(|value| document.end().map(|()| value))
        .map_err(|_| failed.take().unwrap_or(Error::Unavailable))
}

/// One approver as it is kept: a time the reply cannot show makes the document unreadable.
fn approver(row: ApprovalActor) -> Result<Approver, Error> {
    let approved_at_ms = row
        .approved_at
        .as_deref()
        .map(|time| {
            time.parse::<jiff::Timestamp>()
                .ok()
                .map(|time| time.as_millisecond())
                .filter(|time| Timestamp::from_unix_milliseconds(*time).is_some())
                .ok_or(Error::Unavailable)
        })
        .transpose()?;
    Ok(Approver {
        id: gitlab_id(row.user.id)?,
        username: row
            .user
            .username
            .as_deref()
            .map(|name| shown_label(name, 256, ""))
            .filter(|name| !name.is_empty()),
        name: row
            .user
            .name
            .as_deref()
            .map(|name| shown_label(name, 512, ""))
            .filter(|name| !name.is_empty()),
        approved_at_ms,
    })
}

fn tolerate_unavailable<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.source_unreadable() => Ok(None),
        Err(error) => Err(error),
    }
}
