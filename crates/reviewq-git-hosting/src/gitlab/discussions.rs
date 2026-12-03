//! A merge request's discussions on GitLab: the reply's threads, notes and positions, and one
//! page of them read as core's rows.

use reviewq_core::Error;
use reviewq_core::changes::safe_path;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::diffs::DiffRevision;
use reviewq_core::providers::git_hosting::discussions::{
    Discussion, DiscussionAnchor, DiscussionLine, DiscussionNote, DiscussionPosition,
    DiscussionRange, DiscussionRow, DiscussionRows,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::client::{GitLab, gitlab_id, number};
use super::diffs::{DiffRefs, git_sha};
use super::workflow::ConnectedUser;

pub(super) mod drafts;

pub(super) const MAX_DISCUSSION_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
pub(super) struct UpstreamDiscussion {
    pub(super) id: String,
    pub(super) notes: Vec<UpstreamNote>,
}

impl UpstreamDiscussion {
    /// The fingerprint of the thread's visible notes, or `None` when it has none.
    pub(super) fn fingerprint(&self) -> Result<Option<[u8; 32]>, Error> {
        let visible = self
            .notes
            .iter()
            .filter(|note| visible(note))
            .collect::<Vec<_>>();
        if visible.is_empty() {
            return Ok(None);
        }
        Ok(Some(content_fingerprint(&(&self.id, visible))?))
    }
}

/// The numbers of the merge request a note must be on, read once from its identity. A text
/// that is not a number GitLab writes is `None`, which no note matches.
#[derive(Clone, Copy)]
pub(super) struct MergeRequestNumbers {
    project: Option<u64>,
    iid: Option<u64>,
}

impl MergeRequestNumbers {
    pub(super) fn of(identity: &MrIdentity) -> Self {
        Self {
            project: number(identity.project_id().as_str()).ok(),
            iid: number(identity.iid().as_str()).ok(),
        }
    }
}

/// One note as GitLab sends it. Its fields and their order are part of the stored
/// fingerprints.
#[derive(Deserialize, Serialize)]
pub(super) struct UpstreamNote {
    pub(super) id: u64,
    pub(super) body: String,
    pub(super) author: Author,
    pub(super) created_at: String,
    pub(super) project_id: u64,
    pub(super) noteable_iid: Option<u64>,
    #[serde(default)]
    pub(super) confidential: bool,
    #[serde(default)]
    pub(super) system: bool,
    pub(super) resolvable: Option<bool>,
    pub(super) resolved: Option<bool>,
    pub(super) resolved_by: Option<ConnectedUser>,
    pub(super) position: Option<Position>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Author {
    #[serde(default)]
    pub(super) id: Option<u64>,
    pub(super) username: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Position {
    #[serde(flatten)]
    pub(super) refs: DiffRefs,
    position_type: String,
    old_path: String,
    new_path: String,
    old_line: Option<u32>,
    new_line: Option<u32>,
    line_range: Option<LineRange>,
}

impl Position {
    pub(super) fn anchor(&self) -> Option<DiscussionAnchor> {
        if !safe_path(&self.old_path) || !safe_path(&self.new_path) {
            return None;
        }
        let (position_type, old_line, new_line, range) = match self.position_type.as_str() {
            "text" => {
                let range = self.line_range.as_ref().and_then(|range| {
                    Some(DiscussionRange {
                        start: range.start.project()?,
                        end: range.end.project()?,
                    })
                });
                let old_line = self
                    .old_line
                    .filter(|line| *line > 0)
                    .or_else(|| range.as_ref().and_then(|range| range.end.old_line));
                let new_line = self
                    .new_line
                    .filter(|line| *line > 0)
                    .or_else(|| range.as_ref().and_then(|range| range.end.new_line));
                (DiscussionPosition::Text, old_line, new_line, range)
            }
            "file" => (DiscussionPosition::File, None, None, None),
            _ => (DiscussionPosition::Other, None, None, None),
        };
        Some(DiscussionAnchor {
            base_sha: git_sha(&self.refs.base_sha).ok()?,
            start_sha: git_sha(&self.refs.start_sha).ok()?,
            head_sha: git_sha(&self.refs.head_sha).ok()?,
            position_type,
            old_path: self.old_path.clone(),
            new_path: self.new_path.clone(),
            old_line,
            new_line,
            range,
        })
    }
}

#[derive(Deserialize, Serialize)]
struct LineRange {
    start: Line,
    end: Line,
}

#[derive(Deserialize, Serialize)]
struct Line {
    old_line: Option<u32>,
    new_line: Option<u32>,
}

impl Line {
    fn project(&self) -> Option<DiscussionLine> {
        let old_line = self.old_line.filter(|line| *line > 0);
        let new_line = self.new_line.filter(|line| *line > 0);
        (old_line.is_some() || new_line.is_some()).then_some(DiscussionLine { old_line, new_line })
    }
}

impl GitLab {
    /// One page of the merge request's discussions, each read against `revision`.
    pub(super) async fn discussion_rows(
        &self,
        identity: &MrIdentity,
        revision: &DiffRevision,
        page: u32,
        limit: u16,
    ) -> Result<DiscussionRows, Error> {
        let (rows, next) = self
            .read_diff_rows::<UpstreamDiscussion>(
                identity,
                "discussions",
                page,
                limit,
                MAX_DISCUSSION_BYTES,
            )
            .await?;
        let numbers = MergeRequestNumbers::of(identity);
        let rows = rows
            .into_iter()
            .map(|row| {
                let discussion = project(row, numbers, revision)?;
                Ok(DiscussionRow {
                    fingerprint: discussion.as_ref().map(|item| item.fingerprint),
                    discussion,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(DiscussionRows { rows, next })
    }
}

/// The thread as ReviewQ shows it, or `None` when it has no visible note. Each note must be
/// on the merge request `numbers` names.
pub(super) fn project(
    row: UpstreamDiscussion,
    numbers: MergeRequestNumbers,
    revision: &DiffRevision,
) -> Result<Option<Discussion>, Error> {
    if !valid_discussion_id(&row.id) {
        return Err(Error::Unavailable);
    }
    let Some(fingerprint) = row.fingerprint()? else {
        return Ok(None);
    };
    let mut notes = row.notes.into_iter().filter(visible);
    let Some(first) = notes.next() else {
        return Ok(None);
    };
    let position = first.position.as_ref();
    let outdated = position.is_some_and(|pos| {
        outdated(
            &pos.refs.base_sha,
            &pos.refs.start_sha,
            &pos.refs.head_sha,
            revision,
        )
    });
    let anchor = position.and_then(Position::anchor);
    let mut limited = false;
    let notes = std::iter::once(first)
        .chain(notes)
        .filter_map(|note| {
            if !belongs_to(&note, numbers) || note.author.username.len() > 256 {
                return Some(Err(Error::Unavailable));
            }
            let id = match gitlab_id(note.id) {
                Ok(id) => id,
                Err(error) => return Some(Err(error)),
            };
            if note.body.len() > 64 * 1024 {
                limited = true;
                return None;
            }
            let created_at_ms = note
                .created_at
                .parse::<jiff::Timestamp>()
                .ok()
                .map(|stamp| stamp.as_millisecond());
            // An author GitLab names with an ID it does not keep is shown without one.
            Some(Ok(DiscussionNote {
                id,
                author: note.author.username,
                author_id: note.author.id.and_then(|id| gitlab_id(id).ok()),
                body: note.body,
                created_at_ms,
                resolvable: note.resolvable,
                resolved: note.resolved,
                resolved_by: note.resolved_by.and_then(|user| gitlab_id(user.id).ok()),
            }))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Some(Discussion {
        id: row.id,
        fingerprint,
        limited,
        anchor,
        outdated,
        notes,
    }))
}

/// The SHA-256 of `value` written as JSON.
pub(super) fn content_fingerprint(value: &impl Serialize) -> Result<[u8; 32], Error> {
    struct Sink(Sha256);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    serde_json::to_writer(&mut sink, value).map_err(|_| Error::Internal)?;
    Ok(sink.0.finalize().into())
}

/// Whether ReviewQ shows the note: GitLab's own system notes and confidential notes are left
/// out.
pub(super) fn visible(note: &UpstreamNote) -> bool {
    !note.system && !note.confidential
}

/// Whether the note is on the merge request `numbers` names.
pub(super) fn belongs_to(note: &UpstreamNote, numbers: MergeRequestNumbers) -> bool {
    numbers.project == Some(note.project_id)
        && note.noteable_iid.is_none_or(|iid| numbers.iid == Some(iid))
}

/// Whether a note placed on `base`, `start` and `head` is on a revision other than `revision`.
pub(super) fn outdated(base: &str, start: &str, head: &str, revision: &DiffRevision) -> bool {
    head != revision.refs.head.as_str()
        || base != revision.refs.base.as_str()
        || start != revision.refs.start.as_str()
}

/// Whether `id` is a discussion ID ReviewQ keeps.
pub(super) fn valid_discussion_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}
