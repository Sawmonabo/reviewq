//! One file's patch body as a diff page hands it over: read once as a stream, measured,
//! counted and indexed, and kept whole, as a window, or not at all, as the reader asked; and
//! the loop that reads a page of files.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use data_encoding::HEXLOWER;
use reviewq_protocol::api::changes::PatchAvailability;
use sha2::{Digest, Sha256};

use capture::Capture;
use stats::DiffStats;
pub(super) use stats::{HUNK_HEADER_BYTES, hunk_ranges};

use super::content::PatchRead;
use super::files::PatchFile;
use super::leases::{Body, MEMORY_LIMIT, ScratchFile, ScratchKey, Storage};
use super::revision::{file_lookup_key, ordinal};
use super::source::{IndexBuilder, SourceIndex};
use crate::Error;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::diffs::{DiffFileFacts, DiffReader};

mod capture;
mod stats;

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

/// The files of one decoded diff page, with the selected file's body and the small bodies
/// kept for inline previews.
pub(super) struct DiffPage {
    pub files: Vec<PatchFile>,
    pub selected: Option<(PatchFile, Body)>,
    pub small: Vec<(usize, Arc<Body>)>,
}

#[derive(Clone, Debug)]
pub struct PatchMetrics {
    pub byte_length: usize,
    pub line_count: usize,
    pub max_line_bytes: usize,
    pub line_changes: Option<LineChanges>,
    pub etag: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LineChanges {
    pub additions: usize,
    pub deletions: usize,
}

pub(super) struct BodyScan {
    pub(super) length: usize,
    lines: usize,
    max_line: usize,
    line_length: usize,
    was_cr: bool,
    digest: Sha256,
    stats: DiffStats,
    source_index: Option<IndexBuilder>,
}

impl BodyScan {
    pub(super) fn new() -> Self {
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

    pub(super) fn inspect(&mut self, chunk: &[u8]) {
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

    pub(super) fn finish(
        mut self,
        prefix: &[u8],
    ) -> (PatchMetrics, Option<SourceIndex>, PatchAvailability) {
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
                etag: format!("\"{}\"", HEXLOWER.encode(&self.digest.finalize())),
            },
            self.source_index.map(IndexBuilder::finish),
            coverage,
        )
    }
}

/// Reads up to `limit` files of one page, numbered from `first`, keeping the bodies
/// `selection` asks for, with scratch files in `data_dir`.
pub(super) fn read_page(
    mut reader: Box<dyn DiffReader>,
    data_dir: &Path,
    first: u32,
    limit: u16,
    selection: &Selection,
) -> Result<DiffPage, Error> {
    let preferred = selection.preferred.as_deref();
    let preferred_index = preferred.and_then(ordinal);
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
            scanned = Some(body(string, data_dir, &retain)?);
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

/// The file the reader read at `ordinal`, with what its patch text showed. The provider's word
/// that the patch is binary, too large or collapsed stands; otherwise the text decides.
pub(super) fn patch_file(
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
    data_dir: &Path,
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
        let length = reader.read(&mut buffer).map_err(|_| Error::Unavailable)?;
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
                        data_dir,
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
    use std::io::Read;

    use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};

    use super::super::content::PatchRead;
    use super::super::files::find_file;
    use super::{
        BodyPolicy, BodyScan, DiffFileFacts, DiffReader, PatchAvailability, Selection, read_page,
    };
    use crate::Error;
    use crate::providers::git_hosting::{GitHostingOrigin, MrIdentity};

    /// A page of files as a provider's reader hands them over.
    struct Files(std::vec::IntoIter<(DiffFileFacts, &'static str)>);

    impl DiffReader for Files {
        fn next_file(
            &mut self,
            body: &mut dyn FnMut(&mut dyn Read) -> Result<(), Error>,
        ) -> Result<Option<DiffFileFacts>, Error> {
            let Some((facts, mut text)) =
                self.0.next().map(|(facts, text)| (facts, text.as_bytes()))
            else {
                return Ok(None);
            };
            body(&mut text)?;
            Ok(Some(facts))
        }

        fn next_paths(&mut self) -> Result<Option<(String, String)>, Error> {
            Ok(self
                .0
                .next()
                .map(|(facts, _)| (facts.old_path, facts.new_path)))
        }

        fn skip(&mut self) -> Result<bool, Error> {
            Ok(self.0.next().is_some())
        }

        fn finish(self: Box<Self>) -> Result<(), Error> {
            if self.0.len() == 0 {
                Ok(())
            } else {
                Err(Error::Unavailable)
            }
        }
    }

    fn page(count: usize) -> Box<dyn DiffReader> {
        let text = || DiffFileFacts {
            old_path: "a.rs".into(),
            new_path: "b.rs".into(),
            renamed: true,
            created: false,
            deleted: false,
            reported: None,
        };
        let image = DiffFileFacts {
            old_path: "c.png".into(),
            new_path: "c.png".into(),
            renamed: false,
            created: true,
            deleted: false,
            reported: Some(PatchAvailability::Binary),
        };
        let files = [
            (text(), "@@ -1 +1 @@\n-old\n+new\n"),
            (image, ""),
            (text(), ""),
        ];
        Box::new(Files(
            files
                .into_iter()
                .take(count)
                .collect::<Vec<_>>()
                .into_iter(),
        ))
    }

    #[test]
    fn reads_a_page_of_file_diffs_and_refuses_a_longer_one() {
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
        let read = |count| read_page(page(count), scratch.path(), 4, 2, &selection);

        let full = read(2).unwrap();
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
        assert!(matches!(read(3), Err(Error::Unavailable)));
        assert!(read(0).unwrap().files.is_empty());

        let digest = image.id.split_once('-').unwrap().1;
        assert_eq!(
            find_file(page(2), 4, 2, digest).unwrap(),
            Some(image.id.clone())
        );
        assert!(matches!(
            find_file(page(3), 4, 2, digest),
            Err(Error::Unavailable)
        ));
    }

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
}
