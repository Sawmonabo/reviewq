//! A merge request's patch revision: the one check of the facts its connection reads, the IDs
//! and ordinals of the files a revision's pages list, and the revision route.

use data_encoding::HEXLOWER;
use reviewq_protocol::api::changes as dto;
use reviewq_protocol::ids::{GitSha, ReviewId};
use reviewq_protocol::reply::Success;
use reviewq_utils::text::bounded_line;
use sha2::{Digest, Sha256};

use super::files::MAX_PATCH_FILES;
use super::{Changes, State, check_source, parse_review, patch_revision, read_source};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::diffs::DiffRefs;
use crate::settings::RuntimeSources;

/// The longest file path ReviewQ keeps.
pub const MAX_PATH_BYTES: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchRevision {
    pub id: String,
    pub base: GitSha,
    pub start: GitSha,
    pub head: GitSha,
}

#[derive(Clone, Debug)]
pub(super) struct SourcePage<T> {
    pub revision: PatchRevision,
    pub items: Vec<T>,
    pub page: u32,
    pub next_page: Option<u32>,
}

impl Changes<'_> {
    /// The merge request's current patch revision.
    pub async fn revision(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
    ) -> Result<dto::CurrentPatchRevisionResponse, Error> {
        let review_id = parse_review(review)?;
        let source = read_source(self.core, sources, &actor, &review_id).await?;
        let current = source
            .state()?
            .patch_revision(&source.value.identity, None)
            .await?;
        check_source(self.core, sources, &actor, &review_id, &source).await?;
        Ok(Success {
            cursor: source.cursor,
            data: dto::CurrentPatchRevision {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                revision: patch_revision(&current.id)?,
                settings_revision: Some(source.context.revision),
            },
        })
    }
}

impl State {
    /// The revision the merge request names now, checked against `expected` when given.
    pub(super) async fn patch_revision(
        &self,
        source: &MrIdentity,
        expected: Option<&str>,
    ) -> Result<PatchRevision, Error> {
        self.diff_state(source, expected)
            .await
            .map(|(revision, _)| revision)
    }

    /// The checked revision, with how many files the merge request changes.
    pub(super) async fn diff_state(
        &self,
        source: &MrIdentity,
        expected: Option<&str>,
    ) -> Result<(PatchRevision, Option<u32>), Error> {
        let revision = self.reads.revision(source.clone()).await?;
        Ok((
            revision_from_refs(source, &revision.refs, expected)?,
            revision.changes_count,
        ))
    }
}

/// The revision `refs` name, checked against the merge request's own head and, when given,
/// the revision the reader expects.
pub fn revision_from_refs(
    source: &MrIdentity,
    refs: &DiffRefs,
    expected: Option<&str>,
) -> Result<PatchRevision, Error> {
    if refs.head != refs.source_head {
        return Err(Error::Unavailable);
    }
    let id = fingerprint(&[
        source.origin().as_str(),
        &source.project_id().to_string(),
        &source.iid().to_string(),
        refs.base.as_str(),
        refs.start.as_str(),
        refs.head.as_str(),
    ]);
    if expected.is_some_and(|value| value != id) {
        return Err(Error::StaleRevision);
    }
    Ok(PatchRevision {
        id,
        base: refs.base.clone(),
        start: refs.start.clone(),
        head: refs.head.clone(),
    })
}

/// The ID of the file at `ordinal` with these paths.
pub fn file_lookup_key(ordinal: u32, old_path: &str, new_path: &str) -> String {
    format!("{ordinal}-{}", fingerprint(&[old_path, new_path]))
}

/// Whether `path` is a file path ReviewQ keeps.
pub fn safe_path(path: &str) -> bool {
    bounded_line(path, MAX_PATH_BYTES)
}

pub(super) fn first_ordinal(page: u32, limit: u16) -> Result<u32, Error> {
    page.checked_sub(1)
        .and_then(|page| page.checked_mul(u32::from(limit)))
        .and_then(|offset| offset.checked_add(1))
        .filter(|first| *first <= MAX_PATCH_FILES)
        .ok_or(Error::PayloadTooLarge)
}

pub(super) fn ordinal(file: &str) -> Option<u32> {
    let (raw, hash) = file.split_once('-')?;
    let index = raw.parse().ok()?;
    let canonical = hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
    (canonical && (1..=MAX_PATCH_FILES).contains(&index)).then_some(index)
}

fn fingerprint(values: &[&str]) -> String {
    let mut sha = Sha256::new();
    for value in values {
        sha.update((value.len() as u64).to_be_bytes());
        sha.update(value.as_bytes());
    }
    HEXLOWER.encode(&sha.finalize())
}
