//! A merge request's approvals and approval rules, read around its head.

use std::collections::BTreeSet;

use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::discussions::{
    ApprovalFacts, ApprovalRule, ApprovalView, Approver,
};
use reviewq_core::providers::safe_label;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{ApprovalRuleId, UserId};
use serde::Deserialize;

use super::client::{GitLab, User, gitlab_id, number, valid_id};

const MAX_APPROVAL_BYTES: usize = 512 * 1024;
const MAX_ITEMS: usize = 1_000;
/// The most of the user reply read to learn who the token belongs to.
const ACTOR_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
struct ApprovalState {
    project_id: Option<u64>,
    iid: Option<u64>,
    approved: Option<bool>,
    approvals_required: Option<u32>,
    approvals_left: Option<u32>,
    approved_by: Vec<ApprovalActor>,
}

#[derive(Deserialize)]
struct ApprovalActor {
    user: User,
    approved_at: Option<String>,
}

#[derive(Deserialize)]
struct RuleState {
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Rule {
    id: u64,
    name: String,
    approved: bool,
    approvals_required: u32,
    approved_by: Option<Vec<User>>,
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
        let personal_approval = approvals.as_ref().and_then(|facts| {
            if facts.approvers.iter().any(|person| {
                account.as_ref() == Some(&person.id) || additional_reviewers.contains(&person.id)
            }) {
                Some(true)
            } else if account.is_some() {
                Some(false)
            } else {
                None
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

    pub(super) async fn read_approval_facts(
        &self,
        source: &MrIdentity,
    ) -> Result<Option<ApprovalFacts>, Error> {
        let Some(body) = self.approval_response(source, "approvals").await? else {
            return Ok(None);
        };
        let state: ApprovalState = serde_json::from_slice(&body).map_err(|_| Error::Unavailable)?;
        let project = number(source.project_id().as_str())?;
        let iid = number(source.iid().as_str())?;
        if state.project_id.is_some_and(|id| id != project) || state.iid.is_some_and(|id| id != iid)
        {
            return Err(Error::Conflict);
        }
        if state.approved_by.len() > MAX_ITEMS {
            return Err(Error::PayloadTooLarge);
        }
        let mut ids = BTreeSet::new();
        let mut approvers = Vec::with_capacity(state.approved_by.len());
        for row in state.approved_by {
            if !ids.insert(row.user.id) {
                return Err(Error::Unavailable);
            }
            approvers.push(Approver {
                id: gitlab_id(row.user.id)?,
                username: row
                    .user
                    .username
                    .as_deref()
                    .map(|name| safe_label(name, 256))
                    .transpose()?,
                name: row
                    .user
                    .name
                    .as_deref()
                    .map(|name| safe_label(name, 512))
                    .transpose()?,
                approved_at_ms: row
                    .approved_at
                    .as_deref()
                    .map(|time| {
                        time.parse::<jiff::Timestamp>()
                            .map(|time| time.as_millisecond())
                            .map_err(|_| Error::Unavailable)
                    })
                    .transpose()?,
            });
        }
        Ok(Some(ApprovalFacts {
            approved: state.approved,
            required: state.approvals_required,
            left: state.approvals_left,
            approvers,
        }))
    }

    async fn read_approval_rules(
        &self,
        source: &MrIdentity,
    ) -> Result<Option<Vec<ApprovalRule>>, Error> {
        let Some(body) = self.approval_response(source, "approval_state").await? else {
            return Ok(None);
        };
        let state: RuleState = serde_json::from_slice(&body).map_err(|_| Error::Unavailable)?;
        if state.rules.len() > MAX_ITEMS {
            return Err(Error::PayloadTooLarge);
        }
        let mut ids = BTreeSet::new();
        let mut rules = Vec::with_capacity(state.rules.len());
        for rule in state.rules {
            let id: ApprovalRuleId = gitlab_id(rule.id)?;
            if !ids.insert(rule.id) {
                return Err(Error::Unavailable);
            }
            rules.push(ApprovalRule {
                id,
                name: safe_label(&rule.name, 512)?,
                approved: rule.approved,
                required: rule.approvals_required,
                approved_count: rule.approved_by.map(approved_count).transpose()?,
            });
        }
        Ok(Some(rules))
    }

    async fn approval_response(
        &self,
        source: &MrIdentity,
        leaf: &str,
    ) -> Result<Option<Vec<u8>>, Error> {
        let url = self.mr_url(source.project_id().as_str(), source.iid(), &[leaf])?;
        tolerate_unavailable(
            self.get(url, MAX_APPROVAL_BYTES)
                .await
                .map(|(_, body)| body),
        )
    }
}

fn approved_count(users: Vec<User>) -> Result<usize, Error> {
    if users.len() > MAX_ITEMS {
        return Err(Error::PayloadTooLarge);
    }
    let distinct = users
        .into_iter()
        .map(|user| {
            valid_id(user.id)
                .then_some(user.id)
                .ok_or(Error::Unavailable)
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    Ok(distinct.len())
}

fn tolerate_unavailable<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.source_unreadable() => Ok(None),
        Err(error) => Err(error),
    }
}
