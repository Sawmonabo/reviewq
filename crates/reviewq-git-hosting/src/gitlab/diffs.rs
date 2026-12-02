//! A merge request's diffs on GitLab: the revision its row names, and its pages of file diffs,
//! read one file at a time.

use std::io::Read;

use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::diffs::{
    DiffFileFacts, DiffPageResponse, DiffReader, DiffRefs as RevisionRefs, DiffRevision,
};
use reviewq_core::providers::http::ResponseReader;
use reviewq_protocol::api::changes::PatchAvailability;
use reviewq_protocol::ids::GitSha;
use reviewq_utils::text::bounded_line;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use struson::reader::{JsonReader, JsonStreamReader};
use url::Url;

use super::client::{GitLab, next_page};

/// The longest file path ReviewQ keeps.
const MAX_PATH_BYTES: usize = 4096;

/// The three SHAs of a merge request's diff, as GitLab's replies write them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct DiffRefs {
    pub(super) base_sha: String,
    pub(super) start_sha: String,
    pub(super) head_sha: String,
}

impl DiffRefs {
    /// The three SHAs read, with the merge request's own head.
    pub(super) fn parsed(&self, source_head: GitSha) -> Result<RevisionRefs, Error> {
        Ok(RevisionRefs {
            base: git_sha(&self.base_sha)?,
            start: git_sha(&self.start_sha)?,
            head: git_sha(&self.head_sha)?,
            source_head,
        })
    }
}

/// One file of GitLab's diff reply, without its text.
#[derive(Default)]
struct Diff {
    old_path: Option<String>,
    new_path: Option<String>,
    renamed: Option<bool>,
    created: Option<bool>,
    deleted: Option<bool>,
    collapsed: bool,
    too_large: bool,
    binary: bool,
}

/// One page of GitLab's diff reply, a JSON array of files.
struct DiffPageReader {
    reader: JsonStreamReader<ResponseReader>,
    opened: bool,
}

impl DiffPageReader {
    fn has_next(&mut self) -> Result<bool, Error> {
        if !self.opened {
            self.reader.begin_array().map_err(invalid)?;
            self.opened = true;
        }
        self.reader.has_next().map_err(invalid)
    }
}

impl DiffReader for DiffPageReader {
    fn next_file(
        &mut self,
        body: &mut dyn FnMut(&mut dyn Read) -> Result<(), Error>,
    ) -> Result<Option<DiffFileFacts>, Error> {
        if !self.has_next()? {
            return Ok(None);
        }
        read_item(&mut self.reader, body).map(Some)
    }

    fn next_paths(&mut self) -> Result<Option<(String, String)>, Error> {
        if !self.has_next()? {
            return Ok(None);
        }
        let reader = &mut self.reader;
        let mut old = None;
        let mut new = None;
        reader.begin_object().map_err(invalid)?;
        while reader.has_next().map_err(invalid)? {
            match reader.next_name().map_err(invalid)? {
                "old_path" if old.is_none() => old = Some(path(reader)?),
                "new_path" if new.is_none() => new = Some(path(reader)?),
                "old_path" | "new_path" => return Err(Error::Unavailable),
                _ => reader.skip_value().map_err(invalid)?,
            }
        }
        reader.end_object().map_err(invalid)?;
        Ok(Some((
            old.ok_or(Error::Unavailable)?,
            new.ok_or(Error::Unavailable)?,
        )))
    }

    fn skip(&mut self) -> Result<bool, Error> {
        if !self.has_next()? {
            return Ok(false);
        }
        self.reader.skip_value().map_err(invalid)?;
        Ok(true)
    }

    fn finish(mut self: Box<Self>) -> Result<(), Error> {
        if !self.opened {
            self.reader.begin_array().map_err(invalid)?;
        }
        self.reader.end_array().map_err(invalid)?;
        self.reader.consume_trailing_whitespace().map_err(invalid)
    }
}

impl GitLab {
    /// What the merge request row says about its revision.
    pub(super) async fn diff_revision(&self, identity: &MrIdentity) -> Result<DiffRevision, Error> {
        if identity.origin() != &self.identity {
            return Err(Error::NotFound);
        }
        let row = self
            .merge_request(identity.project_id(), identity.iid())
            .await?;
        let source_head = row.head_sha()?;
        let refs = row
            .diff_refs
            .as_ref()
            .ok_or(Error::Unavailable)?
            .parsed(source_head)?;
        // GitLab writes a count past its limit as text, such as `1000+`.
        let changes_count = row.changes_count.and_then(|value| {
            if let Some(raw) = value.as_str() {
                let count: u32 = raw.strip_suffix('+').unwrap_or(raw).parse().ok()?;
                Some(count.saturating_add(u32::from(raw.ends_with('+'))))
            } else {
                value.as_u64()?.try_into().ok()
            }
        });
        Ok(DiffRevision {
            refs,
            changes_count,
            upstream_id: row.id,
        })
    }

    /// One page of the merge request's `leaf` list, read whole up to `byte_limit`.
    pub(super) async fn read_diff_rows<T: DeserializeOwned>(
        &self,
        identity: &MrIdentity,
        leaf: &str,
        page: u32,
        limit: u16,
        byte_limit: usize,
    ) -> Result<(Vec<T>, Option<u32>), Error> {
        let url = self.page_url(identity, leaf, page, limit)?;
        let (headers, bytes) = self.get(url, byte_limit).await?;
        let rows: Vec<T> = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if rows.len() > usize::from(limit) {
            return Err(Error::Unavailable);
        }
        Ok((rows, next_page(&headers, page)?))
    }

    /// Opens one page of the merge request's file diffs, for its reader to read as a stream.
    pub(super) async fn open_diff_page(
        &self,
        identity: &MrIdentity,
        page: u32,
        limit: u16,
    ) -> Result<DiffPageResponse, Error> {
        let url = self.page_url(identity, "diffs", page, limit)?;
        let response = self.http.get(self.request(url)).await?;
        let next = next_page(response.headers(), page)?;
        Ok(DiffPageResponse { response, next })
    }

    fn page_url(
        &self,
        identity: &MrIdentity,
        leaf: &str,
        page: u32,
        limit: u16,
    ) -> Result<Url, Error> {
        let mut url = self.mr_url(&identity.project_id().to_string(), identity.iid(), &[leaf])?;
        url.query_pairs_mut()
            .append_pair("page", &page.to_string())
            .append_pair("per_page", &limit.to_string());
        if leaf == "diffs" {
            url.query_pairs_mut().append_pair("unidiff", "true");
        }
        Ok(url)
    }
}

/// GitLab's reader of one opened diff page.
pub(super) fn reader(body: ResponseReader) -> Box<dyn DiffReader> {
    Box::new(DiffPageReader {
        reader: JsonStreamReader::new(body),
        opened: false,
    })
}

/// Whether `path` is a file path ReviewQ keeps.
pub(super) fn safe_path(path: &str) -> bool {
    bounded_line(path, MAX_PATH_BYTES)
}

pub(super) fn git_sha(raw: &str) -> Result<GitSha, Error> {
    raw.parse().map_err(|_| Error::Unavailable)
}

/// Any failure to read GitLab's reply: the reply is not one ReviewQ can use.
pub(super) fn invalid<T>(_: T) -> Error {
    Error::Unavailable
}

/// One file of the page, handing its `diff` to `body` exactly once. A file without its paths,
/// its three flags or its `diff`, or with one of them twice, is `Unavailable`.
fn read_item(
    reader: &mut JsonStreamReader<ResponseReader>,
    body: &mut dyn FnMut(&mut dyn Read) -> Result<(), Error>,
) -> Result<DiffFileFacts, Error> {
    let mut info = Diff::default();
    let mut read_body = false;
    reader.begin_object().map_err(invalid)?;
    while reader.has_next().map_err(invalid)? {
        match reader.next_name().map_err(invalid)? {
            "old_path" if info.old_path.is_none() => info.old_path = Some(path(reader)?),
            "new_path" if info.new_path.is_none() => info.new_path = Some(path(reader)?),
            "renamed_file" if info.renamed.is_none() => {
                info.renamed = Some(reader.next_bool().map_err(invalid)?)
            }
            "new_file" if info.created.is_none() => {
                info.created = Some(reader.next_bool().map_err(invalid)?)
            }
            "deleted_file" if info.deleted.is_none() => {
                info.deleted = Some(reader.next_bool().map_err(invalid)?)
            }
            "collapsed" => info.collapsed = reader.next_bool().map_err(invalid)?,
            "too_large" => info.too_large = reader.next_bool().map_err(invalid)?,
            "binary" => info.binary = reader.next_bool().map_err(invalid)?,
            "diff" if !read_body => {
                let mut string = reader.next_string_reader().map_err(invalid)?;
                body(&mut string)?;
                read_body = true;
            }
            "old_path" | "new_path" | "renamed_file" | "new_file" | "deleted_file" | "diff" => {
                return Err(Error::Unavailable);
            }
            _ => reader.skip_value().map_err(invalid)?,
        }
    }
    reader.end_object().map_err(invalid)?;
    let old_path = info.old_path.ok_or(Error::Unavailable)?;
    let new_path = info.new_path.ok_or(Error::Unavailable)?;
    if !read_body {
        return Err(Error::Unavailable);
    }
    let reported = if info.binary {
        Some(PatchAvailability::Binary)
    } else if info.too_large {
        Some(PatchAvailability::ProviderLimited)
    } else if info.collapsed {
        Some(PatchAvailability::Incomplete)
    } else {
        None
    };
    Ok(DiffFileFacts {
        old_path,
        new_path,
        renamed: info.renamed.ok_or(Error::Unavailable)?,
        created: info.created.ok_or(Error::Unavailable)?,
        deleted: info.deleted.ok_or(Error::Unavailable)?,
        reported,
    })
}

fn path(reader: &mut JsonStreamReader<ResponseReader>) -> Result<String, Error> {
    let mut raw = Vec::new();
    reader
        .next_string_reader()
        .map_err(invalid)?
        .take(MAX_PATH_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(invalid)?;
    let text = String::from_utf8(raw).map_err(invalid)?;
    if !safe_path(&text) {
        return Err(Error::Unavailable);
    }
    Ok(text)
}
