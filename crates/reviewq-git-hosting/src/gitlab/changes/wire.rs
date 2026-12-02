use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use reviewq_core::Error;
use reviewq_core::changes::{PatchFile, PatchMetrics, PatchRead};
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::diffs::DiffFileFacts;
use reviewq_core::providers::http::ResponseReader;
use reviewq_protocol::api::changes::PatchAvailability;
use sha2::{Digest, Sha256};

use super::super::diffs::{self, invalid};
pub(super) use search::find_matches;
use stats::DiffStats;
pub(super) use stats::{HUNK_HEADER_PREFIX, hunk_ranges};
use window::Capture;

use super::lease::{Body, MEMORY_LIMIT, ScratchFile, ScratchKey, Storage};
use super::source::{IndexBuilder, SourceIndex};
use super::{file_lookup_key, hex};

mod search;
mod stats;
mod window;

const SMALL_PATCH_BYTES: usize = 32 * 1024;
const SMALL_PATCHES_PER_PAGE_BYTES: usize = 128 * 1024;

enum Retain<'a> {
    Selected(&'a Selection, u32),
    Small(usize),
}

#[derive(Clone)]
pub(super) struct Selection {
    pub source: MrIdentity,
    pub revision: String,
    pub preferred: Option<String>,
    pub default: bool,
    pub read: PatchRead,
    pub policy: BodyPolicy,
}

#[derive(Clone, Copy)]
pub(super) enum BodyPolicy {
    Lease,
    Uncached,
    ReadAhead,
}

pub(super) struct DiffPage {
    pub files: Vec<PatchFile>,
    pub selected: Option<(PatchFile, Body)>,
    pub small: Vec<(usize, Arc<Body>)>,
}

struct BodyScan {
    length: usize,
    lines: usize,
    max_line: usize,
    line_length: usize,
    was_cr: bool,
    digest: Sha256,
    stats: DiffStats,
    source_index: Option<IndexBuilder>,
}

impl BodyScan {
    fn new() -> Self {
        Self {
            length: 0,
            lines: 0,
            max_line: 0,
            line_length: 0,
            was_cr: false,
            digest: Sha256::new(),
            stats: DiffStats::new(),
            source_index: None,
        }
    }

    fn inspect(&mut self, chunk: &[u8]) {
        let mut end = self.length;
        self.length += chunk.len();
        self.digest.update(chunk);
        for line in chunk.split_inclusive(|byte| *byte == b'\n') {
            end += line.len();
            let bytes = line.strip_suffix(b"\n").unwrap_or(line);
            self.stats.part(bytes, self.line_length == 0);
            self.line_length += bytes.len();
            if let Some(last) = bytes.last() {
                self.was_cr = *last == b'\r';
            }
            if bytes.len() != line.len() {
                self.lines += 1;
                self.max_line = self
                    .max_line
                    .max(self.line_length - usize::from(self.was_cr));
                self.end_line(end);
                self.line_length = 0;
                self.was_cr = false;
            }
        }
    }

    fn end_line(&mut self, end: usize) {
        if let Some(index) = &mut self.source_index {
            let (first, header) = self.stats.prefix();
            index.push(end, first, header);
        }
        self.stats.end_line();
    }

    fn finish(mut self, prefix: &[u8]) -> (PatchMetrics, Option<SourceIndex>, PatchAvailability) {
        if self.line_length != 0 {
            self.end_line(self.length);
        }
        let coverage = if binary_prefix(prefix) {
            PatchAvailability::Binary
        } else if self.stats.incomplete() {
            PatchAvailability::Incomplete
        } else {
            PatchAvailability::Complete
        };
        (
            PatchMetrics {
                byte_length: self.length,
                line_count: self.lines + usize::from(self.line_length != 0),
                max_line_bytes: self.max_line.max(self.line_length),
                line_changes: self.stats.finish(self.length == 0),
                etag: format!("\"{}\"", hex(&self.digest.finalize())),
            },
            self.source_index.map(IndexBuilder::finish),
            coverage,
        )
    }
}

pub(super) fn decode(
    wire: ResponseReader,
    profile: &Path,
    first: u32,
    limit: u16,
    selection: &Selection,
) -> Result<DiffPage, Error> {
    let mut reader = diffs::reader(wire);
    let preferred = selection.preferred.as_deref();
    let preferred_index = preferred.and_then(super::ordinal);
    let mut files = Vec::new();
    let mut selected = None;
    let mut small = Vec::new();
    let mut remaining = SMALL_PATCHES_PER_PAGE_BYTES;
    while files.len() < usize::from(limit) {
        let index = first + files.len() as u32;
        let primary = preferred_index.map_or(selection.default && selected.is_none(), |value| {
            value == index
        });
        let retain = if primary {
            Retain::Selected(selection, index)
        } else {
            Retain::Small(remaining.min(SMALL_PATCH_BYTES))
        };
        let mut scanned = None;
        let Some(facts) = reader.next_file(&mut |string| {
            scanned = Some(body(string, profile, &retain)?);
            Ok(())
        })?
        else {
            break;
        };
        let (metrics, body, coverage) = scanned.ok_or(Error::Unavailable)?;
        let file = patch_file(index, facts, &metrics, coverage);
        if let Some(body) = body.filter(|_| file.availability == PatchAvailability::Complete) {
            if primary && preferred.is_none_or(|required| required == file.id) {
                selected = Some((file.clone(), body));
            } else if !primary
                && let Some(bytes) = body.memory()
                && bytes.capacity() <= remaining
            {
                remaining -= bytes.capacity();
                small.push((files.len(), Arc::new(body)));
            }
        }
        files.push(file);
    }
    // A file past `limit` is left unread, so the page does not close.
    reader.finish()?;
    Ok(DiffPage {
        files,
        selected,
        small,
    })
}

pub(super) fn find_file(
    wire: ResponseReader,
    first: u32,
    limit: u16,
    digest: &str,
) -> Result<Option<String>, Error> {
    let mut reader = diffs::reader(wire);
    let mut ordinal = first;
    let mut found = None;
    while ordinal - first < u32::from(limit) {
        let Some((old, new)) = reader.next_paths()? else {
            break;
        };
        let id = file_lookup_key(ordinal, &old, &new);
        if matches_digest(&id, digest) {
            if found.is_some() {
                return Err(Error::Unavailable);
            }
            found = Some(id);
        }
        ordinal += 1;
    }
    reader.finish()?;
    Ok(found)
}

pub(super) fn matches_digest(id: &str, digest: &str) -> bool {
    id.split_once('-').is_some_and(|(_, value)| value == digest)
}

/// The file the reader read at `ordinal`, with what its patch text showed. GitLab's word that
/// the patch is binary, too large or collapsed stands; otherwise the text decides.
fn patch_file(
    ordinal: u32,
    facts: DiffFileFacts,
    metrics: &PatchMetrics,
    coverage: PatchAvailability,
) -> PatchFile {
    let availability = match facts.reported {
        Some(PatchAvailability::Binary) => PatchAvailability::Binary,
        _ if coverage == PatchAvailability::Binary => PatchAvailability::Binary,
        reported => reported.unwrap_or(coverage),
    };
    PatchFile {
        id: file_lookup_key(ordinal, &facts.old_path, &facts.new_path),
        old_path: facts.old_path,
        new_path: facts.new_path,
        renamed: facts.renamed,
        created: facts.created,
        deleted: facts.deleted,
        availability,
        metrics: (availability == PatchAvailability::Complete).then(|| metrics.clone()),
        preview: None,
    }
}

fn body(
    mut reader: impl Read,
    profile: &Path,
    retain: &Retain<'_>,
) -> Result<(PatchMetrics, Option<Body>, PatchAvailability), Error> {
    let mut scan = BodyScan::new();
    if matches!(
        retain,
        Retain::Selected(
            Selection {
                policy: BodyPolicy::Lease | BodyPolicy::Uncached,
                ..
            },
            _,
        )
    ) {
        scan.source_index = Some(IndexBuilder::default());
    }
    // Read loop below uses fixed-sized blocks even for a multi-megabyte JSON string.
    let mut buffer = [0; 64 * 1024];
    let mut prefix = Vec::new();
    let mut keep = !matches!(
        retain,
        Retain::Small(0)
            | Retain::Selected(
                Selection {
                    policy: BodyPolicy::ReadAhead,
                    ..
                },
                _,
            )
    );
    let mut file = None::<ScratchFile>;
    let mut capture = match retain {
        Retain::Selected(selection, _) => Capture::new(selection.read, selection.policy),
        Retain::Small(_) => Capture::None,
    };
    let mut identification = Vec::new();
    loop {
        let length = reader.read(&mut buffer).map_err(invalid)?;
        if length == 0 {
            break;
        }
        let chunk = &buffer[..length];
        if identification.len() < 16 {
            let copy = (16 - identification.len()).min(chunk.len());
            identification.extend_from_slice(&chunk[..copy]);
        }
        capture.inspect(scan.length, chunk);
        scan.inspect(chunk);
        match retain {
            Retain::Small(limit) if scan.length > *limit => keep = false,
            Retain::Selected(selection, ordinal)
                if keep && file.is_none() && scan.length > MEMORY_LIMIT =>
            {
                if matches!(selection.policy, BodyPolicy::Lease) {
                    file = ScratchFile::create(
                        profile,
                        ScratchKey {
                            source: selection.source.clone(),
                            revision: selection.revision.clone(),
                            ordinal: *ordinal,
                        },
                    )
                    .and_then(|mut scratch| scratch.file.write_all(&prefix).ok().map(|_| scratch));
                }
                keep = file.is_some();
                prefix = Vec::new();
            }
            _ => {}
        }
        if keep {
            if let Some(file) = &mut file {
                keep = file.file.write_all(chunk).is_ok();
            } else {
                let limit = match retain {
                    Retain::Selected(_, _) => MEMORY_LIMIT,
                    Retain::Small(limit) => *limit,
                };
                if prefix.is_empty() {
                    prefix.reserve_exact(chunk.len());
                } else if scan.length > prefix.capacity() {
                    // Geometric growth without crossing the policy boundary.
                    let capacity = (prefix.capacity() * 2).max(scan.length).min(limit);
                    prefix.reserve_exact(capacity - prefix.len());
                }
                prefix.extend_from_slice(chunk);
            }
        }
        if !keep {
            file = None;
            prefix = Vec::new();
        }
    }
    let (metrics, index, coverage) = scan.finish(&identification);
    let data = if keep {
        Some(file.map_or(Storage::Memory(prefix), |file| Storage::File(file.into())))
    } else if matches!(retain, Retain::Selected(_, _)) {
        Some(capture.finish(metrics.byte_length))
    } else {
        None
    };
    Ok((
        metrics,
        data.map(|storage| Body::new(storage, index)),
        coverage,
    ))
}

fn binary_prefix(prefix: &[u8]) -> bool {
    prefix.starts_with(b"Binary files ") || prefix.starts_with(b"GIT binary patch")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use reviewq_core::Error;
    use reviewq_core::changes::PatchRead;
    use reviewq_core::providers::git_hosting::{GitHostingOrigin, MrIdentity};
    use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};

    use super::{BodyPolicy, BodyScan, PatchAvailability, Selection, decode, find_file};

    const TEXT: &str = r#"{"old_path":"a.rs","new_path":"b.rs","renamed_file":true,"new_file":false,"deleted_file":false,"diff":"@@ -1 +1 @@\n-old\n+new\n"}"#;
    const IMAGE: &str = r#"{"new_path":"c.png","old_path":"c.png","binary":true,"renamed_file":false,"new_file":true,"deleted_file":false,"diff":""}"#;

    #[test]
    fn counts_hunk_lines_across_chunks_and_withholds_partial_counts() {
        let mut complete = BodyScan::new();
        let patch = b"--- a/file\r\n+++ b/file\r\n@@ -1,3 +1,3 @@\r\n old\r\n--- old\r\n+++ new\r\n tail\r\n@@ -5 +5 @@\r\n-old\r\n+new\r\n\\ No newline at end of file";
        for chunk in patch.chunks(7) {
            complete.inspect(chunk);
        }
        let (metrics, _, coverage) = complete.finish(patch);
        assert_eq!(coverage, PatchAvailability::Complete);
        let counts = metrics.line_changes.unwrap();
        assert_eq!((counts.additions, counts.deletions), (2, 2));
        assert_eq!((metrics.line_count, metrics.byte_length), (11, patch.len()));

        let mut partial = BodyScan::new();
        partial.inspect(b"@@ -0,0 +1,2 @@\n+only the first line");
        let (metrics, _, coverage) = partial.finish(b"");
        assert_eq!(coverage, PatchAvailability::Incomplete);
        assert!(metrics.line_changes.is_none());
    }

    /// GitLab's diff page read one file at a time: a full page, one file too many, a file
    /// without its `diff` or with it twice, an empty page, and a lookup by path digest.
    #[test]
    fn reads_a_page_of_file_diffs_and_refuses_a_malformed_one() {
        let scratch = tempfile::tempdir().unwrap();
        let selection = Selection {
            source: MrIdentity::new(
                GitHostingOrigin::from_canonical("https://git.example.com").unwrap(),
                ProjectId::try_from(7_u64).unwrap(),
                MergeRequestIid::try_from(3_u64).unwrap(),
            ),
            revision: "r".into(),
            preferred: None,
            default: false,
            read: PatchRead::Range(None),
            policy: BodyPolicy::Lease,
        };
        let page = |items: &[&str]| Box::new(Cursor::new(format!("[{}]", items.join(",")))) as _;
        let read = |items: &[&str]| decode(page(items), scratch.path(), 4, 2, &selection);

        let full = read(&[TEXT, IMAGE]).unwrap();
        let [text, image] = full.files.as_slice() else {
            panic!("two files");
        };
        assert_eq!(
            (text.old_path.as_str(), text.new_path.as_str()),
            ("a.rs", "b.rs")
        );
        assert!(text.renamed && !text.created && !text.deleted);
        assert_eq!(text.availability, PatchAvailability::Complete);
        assert_eq!(text.metrics.as_ref().unwrap().line_count, 3);
        assert!(text.id.starts_with("4-"));
        assert!(image.created && image.id.starts_with("5-"));
        assert_eq!(image.availability, PatchAvailability::Binary);
        let [(0, body)] = full.small.as_slice() else {
            panic!("the text file's body alone");
        };
        assert_eq!(body.memory().unwrap(), b"@@ -1 +1 @@\n-old\n+new\n");

        let without_diff = TEXT.replace(r#","diff":"@@ -1 +1 @@\n-old\n+new\n""#, "");
        let twice = TEXT.replace(r#""diff":"#, r#""diff":"","diff":"#);
        for malformed in [&[TEXT, IMAGE, TEXT][..], &[&without_diff], &[&twice]] {
            assert!(matches!(read(malformed), Err(Error::Unavailable)));
        }
        assert!(read(&[]).unwrap().files.is_empty());

        let digest = image.id.split_once('-').unwrap().1;
        assert_eq!(
            find_file(page(&[TEXT, IMAGE]), 4, 2, digest).unwrap(),
            Some(image.id.clone())
        );
        assert!(matches!(
            find_file(page(&[TEXT, IMAGE, TEXT]), 4, 2, digest),
            Err(Error::Unavailable)
        ));
    }
}
