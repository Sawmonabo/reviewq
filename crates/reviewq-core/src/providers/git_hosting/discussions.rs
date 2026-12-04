//! A merge request's discussions, draft notes and approvals as a Git hosting connection reads
//! them, and the rows its change reads hand core's observation.

use std::sync::Arc;

use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{ApprovalRuleId, NoteId, UserId};
use serde::{Deserialize, Serialize};

use crate::changes::spool::Spool;

/// One discussion thread with its notes, as the provider sent it.
#[derive(Debug)]
pub struct Discussion {
    pub id: String,
    pub fingerprint: [u8; 32],
    pub limited: bool,
    pub anchor: Option<DiscussionAnchor>,
    pub outdated: bool,
    pub notes: Vec<DiscussionNote>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscussionAnchor {
    pub base_sha: GitSha,
    pub start_sha: GitSha,
    pub head_sha: GitSha,
    pub position_type: DiscussionPosition,
    pub old_path: String,
    pub new_path: String,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub range: Option<DiscussionRange>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscussionPosition {
    Text,
    File,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscussionRange {
    pub start: DiscussionLine,
    pub end: DiscussionLine,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscussionLine {
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
}

#[derive(Debug)]
pub struct DiscussionNote {
    pub id: NoteId,
    pub author: String,
    pub author_id: Option<UserId>,
    pub body: String,
    pub created_at_ms: Option<i64>,
    pub resolvable: Option<bool>,
    pub resolved: Option<bool>,
    pub resolved_by: Option<UserId>,
}

/// One page of discussion rows: each row's fingerprint, and the discussion when the row is
/// one ReviewQ shows.
pub struct DiscussionRows {
    pub rows: Vec<DiscussionRow>,
    pub next: Option<u32>,
}

pub struct DiscussionRow {
    pub fingerprint: Option<[u8; 32]>,
    pub discussion: Option<Discussion>,
}

#[derive(Eq, PartialEq)]
pub struct DiscussionDraft {
    pub id: NoteId,
    pub fingerprint: [u8; 32],
    pub account: UserId,
    pub author: String,
    pub body: String,
    pub parent: Option<String>,
    pub anchor: Option<DiscussionAnchor>,
    pub outdated: bool,
}

pub struct DiscussionDrafts {
    pub observation: String,
    pub items: Arc<[DiscussionDraft]>,
    pub limited: bool,
}

/// The draft notes of the connected account, with the fingerprint of the whole list.
pub struct DraftRows {
    pub items: Vec<DiscussionDraft>,
    pub fingerprint: [u8; 32],
    pub limited: bool,
}

pub enum NoteAddress {
    Published(String),
    Draft(NoteId),
}

pub enum DiscussionTarget {
    Published(Discussion),
    Draft(DiscussionDraft),
}

#[derive(Debug)]
pub struct ApprovalView {
    pub head: GitSha,
    pub observed_at_ms: i64,
    pub personal_approval: Option<bool>,
    pub approvals: Option<ApprovalFacts>,
    pub rules: Option<Spool<ApprovalRule>>,
}

#[derive(Debug)]
pub struct ApprovalFacts {
    pub approved: Option<bool>,
    pub required: Option<u32>,
    pub left: Option<u32>,
    pub approvers: Spool<Approver>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Approver {
    pub id: UserId,
    pub username: Option<String>,
    pub name: Option<String>,
    pub approved_at_ms: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ApprovalRule {
    pub id: ApprovalRuleId,
    pub name: String,
    pub approved: bool,
    pub required: u32,
    pub approved_count: Option<usize>,
}

/// Pick the largest bounded page whose first row is this exact provider offset.
pub fn discussion_page_at(offset: u32, maximum: u16) -> (u32, u16) {
    let limit = [40, 20, 10, 5, 1]
        .into_iter()
        .find(|size| *size <= maximum && offset.is_multiple_of(u32::from(*size)))
        .unwrap_or(1);
    (offset / u32::from(limit) + 1, limit)
}
