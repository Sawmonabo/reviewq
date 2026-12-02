use std::fmt::Write as _;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::access::GITLAB;
use reviewq_core::changes::{
    ApprovalView, ChangeSource, DiscussionDrafts, DiscussionPage, DiscussionPageRequest,
    DiscussionScope, DiscussionTarget, NoteAddress, PatchBytes, PatchFile, PatchFileSelection,
    PatchPagePreview, PatchPathCursor, PatchPathPage, PatchRead, PatchRevision, PatchSearchPage,
    PatchSearchRequest, PatchSourcePage, PatchSourceRequest, SourcePage,
};
use reviewq_core::git_hosting::MrIdentity;
use reviewq_protocol::ids::GitSha;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{GitLab, next_page};
use crate::http::Response;

mod approvals;
mod content;
mod discussions;
mod flights;
mod lease;
mod paths;
mod search;
mod selection;
mod source;
mod wire;

pub(super) use discussions::DiscussionCache;
pub(super) use lease::Leases;
use lease::{INLINE_LIMIT, IndexKey, IndexedPage, Key};

const MAX_PATCH_FILES: u32 = 10_000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct DiffRefs {
    base_sha: String,
    start_sha: String,
    head_sha: String,
}

impl ChangeSource for GitLab {
    fn revision(&self, source: MrIdentity) -> BoxFuture<'_, Result<PatchRevision, Error>> {
        Box::pin(async move { self.patch_revision(&source, None).await })
    }

    fn approvals(
        &self,
        source: MrIdentity,
        expected_head: Option<GitSha>,
        additional_reviewers: Vec<u64>,
    ) -> BoxFuture<'_, Result<ApprovalView, Error>> {
        Box::pin(self.approval_view(source, expected_head, additional_reviewers))
    }

    fn files(
        &self,
        source: MrIdentity,
        revision: Option<String>,
        page: u32,
        limit: u16,
        selected_file: Option<PatchFileSelection>,
        preview: Option<PatchPagePreview>,
    ) -> BoxFuture<'_, Result<SourcePage<PatchFile>, Error>> {
        Box::pin(async move {
            if !(1..=10).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            let selected = selected_file.as_ref().map(PatchFileSelection::key);
            let first_choice = selected
                .map(|id| ordinal(id).ok_or(Error::InvalidRequest))
                .transpose()?;
            let page = if page == 1 {
                first_choice.map_or(page, |ordinal| 1 + (ordinal - 1) / u32::from(limit))
            } else {
                page
            };
            let current = self.patch_revision(&source, revision.as_deref()).await?;
            let (_place, slot) = self
                .patches
                .index(IndexKey {
                    source: source.clone(),
                    revision: current.id.clone(),
                    offset: (page, limit),
                    preferred: selected_file.clone(),
                })
                .await?;
            let indexed = slot
                .get_or_try_init(|| async {
                    if selected.is_some() || page == 1 || limit == 1 {
                        self.patches
                            .prepare(&source, &current.id, first_choice)
                            .await;
                    }
                    let mut selection = wire::Selection {
                        source: source.clone(),
                        revision: current.id.clone(),
                        preferred: selected.map(str::to_owned),
                        default: page == 1 || limit == 1,
                        read: PatchRead::Range(None),
                        policy: wire::BodyPolicy::Lease,
                    };
                    let (mut scan, mut next) = self.scan_diffs(page, limit, &selection).await?;
                    let mut page = page;
                    if selected.is_some_and(|file| {
                        !scan.files.iter().any(|candidate| candidate.id == file)
                    }) {
                        let Some(PatchFileSelection::PathHint(hint)) = &selected_file else {
                            return Err(Error::NotFound);
                        };
                        // Catalog order can differ from REST order. Only a REST file ID may
                        // address patch bytes or determine the selected file's position.
                        let (located_page, file) = self
                            .find_diff_file(&source, page, limit, hint, &scan.files)
                            .await?;
                        self.patches
                            .prepare(&source, &current.id, ordinal(&file))
                            .await;
                        page = located_page;
                        selection.preferred = Some(file.clone());
                        selection.default = false;
                        (scan, next) = self.scan_diffs(page, limit, &selection).await?;
                        if !scan.files.iter().any(|candidate| candidate.id == file) {
                            return Err(Error::NotFound);
                        }
                    }
                    self.patch_revision(&source, Some(&current.id)).await?;
                    let mut selected = None;
                    if let Some((file, body)) = scan.selected
                        && let Ok(slot) = self
                            .patches
                            .slot(Key {
                                source,
                                revision: current.id.clone(),
                                file: file.id.clone(),
                            })
                            .await
                    {
                        let body = Arc::new(body);
                        if let Some(bytes) = body.memory()
                            && !bytes.is_empty()
                            && bytes.len() <= INLINE_LIMIT
                            && file.metrics.as_ref().is_some_and(|metrics| {
                                metrics.line_count <= 20_000 && metrics.max_line_bytes <= 16 * 1024
                            })
                            && let Some(index) =
                                scan.files.iter().position(|item| item.id == file.id)
                        {
                            selected = Some((index, Arc::downgrade(&body)));
                        }
                        let _ = slot
                            .get_or_try_init(|| async {
                                self.patch_bytes(current.clone(), file, body, selection)
                            })
                            .await?;
                    }
                    Ok(IndexedPage {
                        page: SourcePage {
                            revision: current,
                            items: scan.files,
                            page,
                            next_page: next,
                        },
                        small: scan.small,
                        selected,
                    })
                })
                .await?;
            indexed.for_reader(preview)
        })
    }

    fn selected(
        &self,
        source: MrIdentity,
        revision: String,
        ordinal: u32,
        hint: Option<String>,
    ) -> BoxFuture<'_, Result<reviewq_core::changes::SelectedPatch, Error>> {
        Box::pin(self.selected_patch(source, revision, ordinal, hint))
    }

    fn paths(
        &self,
        source: MrIdentity,
        project_path: String,
        revision: String,
        cursor: Option<PatchPathCursor>,
    ) -> BoxFuture<'_, Result<PatchPathPage, Error>> {
        Box::pin(self.path_page(source, project_path, revision, cursor))
    }

    fn patch(
        &self,
        source: MrIdentity,
        revision: String,
        file: String,
        read: PatchRead,
    ) -> BoxFuture<'_, Result<PatchBytes, Error>> {
        Box::pin(self.read_patch(source, revision, file, read))
    }

    fn patch_source(
        &self,
        source: MrIdentity,
        request: PatchSourceRequest,
    ) -> BoxFuture<'_, Result<PatchSourcePage, Error>> {
        Box::pin(self.read_source_window(source, request))
    }

    fn discussions(
        &self,
        source: MrIdentity,
        request: DiscussionPageRequest,
    ) -> BoxFuture<'_, Result<DiscussionPage, Error>> {
        Box::pin(self.discussion_page(source, request))
    }

    fn discussion_drafts(
        &self,
        source: MrIdentity,
        scope: DiscussionScope,
    ) -> BoxFuture<'_, Result<DiscussionDrafts, Error>> {
        Box::pin(self.read_discussion_drafts(source, scope))
    }

    fn discussion_target(
        &self,
        source: MrIdentity,
        scope: DiscussionScope,
        address: NoteAddress,
    ) -> BoxFuture<'_, Result<DiscussionTarget, Error>> {
        Box::pin(self.read_discussion_target(source, scope, address))
    }

    fn search(
        &self,
        source: MrIdentity,
        request: PatchSearchRequest,
    ) -> BoxFuture<'_, Result<PatchSearchPage, Error>> {
        Box::pin(self.search_patches(source, request))
    }
}

impl GitLab {
    async fn patch_revision(
        &self,
        source: &MrIdentity,
        expected: Option<&str>,
    ) -> Result<PatchRevision, Error> {
        self.diff_state(source, expected)
            .await
            .map(|(revision, _)| revision)
    }

    async fn diff_state(
        &self,
        source: &MrIdentity,
        expected: Option<&str>,
    ) -> Result<(PatchRevision, Option<u32>), Error> {
        if source.origin() != &self.identity {
            return Err(Error::NotFound);
        }
        let row = self
            .merge_request(source.project_id(), source.iid())
            .await?;
        let source_head = row.head_sha()?;
        let refs = row.diff_refs.ok_or(Error::Unavailable)?;
        let count = row.changes_count.and_then(|value| {
            if let Some(raw) = value.as_str() {
                let count: u32 = raw.strip_suffix('+').unwrap_or(raw).parse().ok()?;
                Some(count.saturating_add(u32::from(raw.ends_with('+'))))
            } else {
                value.as_u64()?.try_into().ok()
            }
        });
        Ok((
            revision_from_refs(source, refs, source_head, expected)?,
            count,
        ))
    }

    async fn read_diff_rows<T: DeserializeOwned>(
        &self,
        source: &MrIdentity,
        leaf: &str,
        page: u32,
        limit: u16,
        byte_limit: usize,
    ) -> Result<(Vec<T>, Option<u32>), Error> {
        let url = self.page_url(source, leaf, page, limit)?;
        let (headers, bytes) = self.get(url, byte_limit).await?;
        let rows: Vec<T> = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if rows.len() > usize::from(limit) {
            return Err(Error::Unavailable);
        }
        Ok((rows, next_page(&headers, page)?))
    }

    async fn scan_diffs(
        &self,
        page: u32,
        limit: u16,
        selection: &wire::Selection,
    ) -> Result<(wire::DiffPage, Option<u32>), Error> {
        let first = first_ordinal(page, limit)?;
        let profile = self.patches.profile.clone();
        let source = &selection.source;
        let revision = &selection.revision;
        let selection = selection.clone();
        let (scanned, next) = self
            .decode_diff_page(source, revision, page, limit, move |body| {
                wire::decode(body, &profile, first, limit, &selection)
            })
            .await?;
        let scanned = scanned?;
        if next.is_some() && scanned.files.len() != usize::from(limit) {
            return Err(Error::Unavailable);
        }
        Ok((scanned, next))
    }

    async fn receive_diff_page(
        &self,
        source: &MrIdentity,
        page: u32,
        limit: u16,
    ) -> Result<(Response, Option<u32>), Error> {
        let url = self.page_url(source, "diffs", page, limit)?;
        let response = self
            .http
            .get(&GITLAB, url, self.headers.clone(), self.lease.as_ref())
            .await?;
        let next = next_page(response.headers(), page)?;
        Ok((response, next))
    }

    fn page_url(
        &self,
        source: &MrIdentity,
        leaf: &str,
        page: u32,
        limit: u16,
    ) -> Result<url::Url, Error> {
        let mut url = self.url(&format!(
            "api/v4/projects/{}/merge_requests/{}/{leaf}",
            source.project_id(),
            source.iid()
        ))?;
        url.query_pairs_mut()
            .append_pair("page", &page.to_string())
            .append_pair("per_page", &limit.to_string());
        if leaf == "diffs" {
            url.query_pairs_mut().append_pair("unidiff", "true");
        }
        Ok(url)
    }
}

fn first_ordinal(page: u32, limit: u16) -> Result<u32, Error> {
    page.checked_sub(1)
        .and_then(|page| page.checked_mul(u32::from(limit)))
        .and_then(|offset| offset.checked_add(1))
        .filter(|first| *first <= MAX_PATCH_FILES)
        .ok_or(Error::PayloadTooLarge)
}

fn revision_from_refs(
    source: &MrIdentity,
    refs: DiffRefs,
    source_head: GitSha,
    expected: Option<&str>,
) -> Result<PatchRevision, Error> {
    let base = git_sha(&refs.base_sha)?;
    let start = git_sha(&refs.start_sha)?;
    let head = git_sha(&refs.head_sha)?;
    if head != source_head {
        return Err(Error::Unavailable);
    }
    let id = fingerprint(&[
        source.origin().as_str(),
        &source.project_id().to_string(),
        &source.iid().to_string(),
        base.as_str(),
        start.as_str(),
        head.as_str(),
    ]);
    if expected.is_some_and(|value| value != id) {
        return Err(Error::StaleRevision);
    }
    Ok(PatchRevision {
        id,
        base,
        start,
        head,
    })
}

fn ordinal(file: &str) -> Option<u32> {
    let (raw, hash) = file.split_once('-')?;
    let index = raw.parse().ok()?;
    let canonical = hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
    (canonical && (1..=MAX_PATCH_FILES).contains(&index)).then_some(index)
}

fn file_lookup_key(ordinal: u32, old_path: &str, new_path: &str) -> String {
    format!("{ordinal}-{}", fingerprint(&[old_path, new_path]))
}

fn safe_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)
}

fn git_sha(raw: &str) -> Result<GitSha, Error> {
    raw.parse().map_err(|_| Error::Unavailable)
}

fn fingerprint(values: &[&str]) -> String {
    let mut sha = Sha256::new();
    for value in values {
        sha.update((value.len() as u64).to_be_bytes());
        sha.update(value.as_bytes());
    }
    hex(&sha.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut value, "{byte:02x}").expect("writing to a String");
    }
    value
}
