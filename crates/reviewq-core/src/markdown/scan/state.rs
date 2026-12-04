//! What a scan keeps between asks, with nothing stored: the definitions and labels it passed,
//! and checkpoints at its cuts, each bounded whatever the text's size.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Units;
use reviewq_protocol::api::markdown::MarkdownContainer;

/// The most bytes of definitions a scan holds; past them a reference shows as written.
const MAX_DEFINITION_BYTES: usize = 64 * 1024;
/// The most bytes of late facts a scan holds; past them a block draws as its window reads it.
const MAX_FACT_BYTES: usize = 64 * 1024;
/// The most bytes of footnote and reference labels a scan holds.
const MAX_LABEL_BYTES: usize = 64 * 1024;
/// The most checkpoints a scan holds at its cuts; past them every other one is dropped.
const MAX_CHECKPOINTS: usize = 4096;
/// The most bytes the checkpoints at a scan's cuts hold together, each counted with its fixed
/// part, its context lines (one copy for a run of equal ones), its open list and those
/// blocks' starts; past them
/// every other one is dropped. A checkpoint's context lines are at most 16 KiB, so at least 32
/// checkpoints stay, spread over the text.
const MAX_CHECKPOINT_BYTES: usize = 1024 * 1024;
/// The checkpoints a read that ran out of its budget keeps, so the next ask goes on from where
/// it stopped: the last two cuts of each of the last four reads.
const MAX_RECENT: usize = 8;

/// The definitions and labels a scan passed, in the order passed, each kept once. A scan
/// resumed from a checkpoint sees only those passed before it, so it cuts as the first pass
/// did.
#[derive(Clone, Default)]
pub(crate) struct Held {
    definitions: Vec<Definition>,
    definition_index: HashMap<String, usize>,
    definition_bytes: usize,
    footnotes: Vec<String>,
    footnote_index: HashMap<String, usize>,
    referenced: HashSet<String>,
    label_bytes: usize,
    facts: HashMap<u64, Fact>,
    fact_bytes: usize,
}

/// What the scan learned past a window about the block that starts at a byte.
#[derive(Clone, Default)]
pub(crate) struct Fact {
    pub(crate) loose: bool,
    pub(crate) heading_level: Option<u8>,
    pub(crate) widths: Vec<u8>,
}

impl Held {
    /// The destination and title of the first definition of `label` among the first `seen`.
    pub(crate) fn definition(&self, label: &str, seen: usize) -> Option<(String, String)> {
        let index = *self.definition_index.get(normalize(label).as_ref())?;
        let definition = self.definitions.get(index).filter(|_| index < seen)?;
        Some((definition.dest.clone(), definition.title.clone()))
    }

    /// The definitions passed from `from` on: each label and its definition line.
    pub(crate) fn definitions_from(&self, from: usize) -> impl Iterator<Item = (&str, &str)> {
        self.definitions
            .iter()
            .skip(from)
            .map(|definition| (definition.label.as_str(), definition.markdown.as_str()))
    }

    pub(crate) fn definition_count(&self) -> usize {
        self.definitions.len()
    }

    /// Whether a reference to `label` has been passed anywhere.
    pub(crate) fn referenced(&self, label: &str) -> bool {
        self.referenced.contains(normalize(label).as_ref())
    }

    /// Passes a definition; `seen` counts the definitions passed so far by this scan.
    pub(super) fn pass_definition(
        &mut self,
        label: &str,
        (dest, title, markdown): (String, String, String),
        seen: &mut usize,
    ) {
        let key = normalize(label);
        if let Some(index) = self.definition_index.get(key.as_ref()) {
            *seen = (*seen).max(index + 1);
            return;
        }
        let bytes = key.len() + markdown.len();
        if self.definition_bytes + bytes > MAX_DEFINITION_BYTES || *seen < self.definitions.len() {
            return;
        }
        self.definition_bytes += bytes;
        self.definition_index
            .insert(key.into_owned(), self.definitions.len());
        self.definitions.push(Definition {
            label: label.to_owned(),
            dest,
            title,
            markdown,
        });
        *seen = self.definitions.len();
    }

    /// Passes a footnote call or definition of `label` and gives its number, numbered by first
    /// pass; `None` past the label bound.
    pub(super) fn pass_footnote(&mut self, label: &str, seen: &mut usize) -> Option<usize> {
        let key = normalize(label);
        if let Some(index) = self.footnote_index.get(key.as_ref()) {
            *seen = (*seen).max(index + 1);
            return Some(index + 1);
        }
        if self.label_bytes + key.len() > MAX_LABEL_BYTES || *seen < self.footnotes.len() {
            return None;
        }
        self.label_bytes += key.len();
        self.footnote_index
            .insert(key.into_owned(), self.footnotes.len());
        self.footnotes.push(label.to_owned());
        *seen = self.footnotes.len();
        Some(*seen)
    }

    /// The late fact about the block that starts at `start`.
    pub(crate) fn fact(&self, start: u64) -> Option<&Fact> {
        self.facts.get(&start)
    }

    /// Learns a late fact about the block that starts at `start`, inside the facts' bound.
    pub(super) fn learn(&mut self, start: u64, learn: impl FnOnce(&mut Fact)) {
        if !self.facts.contains_key(&start) {
            let bytes = size_of::<(u64, Fact)>();
            if self.fact_bytes + bytes > MAX_FACT_BYTES {
                return;
            }
            self.fact_bytes += bytes;
        }
        let fact = self.facts.entry(start).or_default();
        let before = fact.widths.len();
        learn(fact);
        let grown = fact.widths.len().saturating_sub(before);
        if self.fact_bytes + grown > MAX_FACT_BYTES {
            fact.widths.truncate(before);
        } else {
            self.fact_bytes += grown;
        }
    }

    /// Passes a reference to the link label `label`.
    pub(super) fn pass_reference(&mut self, label: &str) {
        let key = normalize(label);
        if self.referenced.contains(key.as_ref()) || self.label_bytes + key.len() > MAX_LABEL_BYTES
        {
            return;
        }
        self.label_bytes += key.len();
        self.referenced.insert(key.into_owned());
    }
}

#[derive(Clone)]
struct Definition {
    label: String,
    dest: String,
    title: String,
    markdown: String,
}

/// Where a scan may start again: a window's start with what is open there and how much it
/// had passed.
#[derive(Clone, Debug)]
pub(crate) struct Checkpoint {
    pub(crate) start: Units,
    /// The window's context lines, at most 16 KiB.
    pub(crate) context: Arc<str>,
    pub(crate) open: Vec<MarkdownContainer>,
    /// The byte where each block of `open` starts.
    pub(crate) starts: Vec<u64>,
    pub(crate) forced: bool,
    pub(crate) definitions: usize,
    pub(crate) footnotes: usize,
}

impl Checkpoint {
    /// The bytes it holds, with its context lines when they are its own.
    fn bytes(&self, shared: bool) -> usize {
        size_of::<Self>()
            + self.open.len() * size_of::<MarkdownContainer>()
            + self.starts.len() * size_of::<u64>()
            + if shared { 0 } else { self.context.len() }
    }
}

/// The checkpoints of one text in order, thinned to stay inside their bounds, and the last
/// cuts of reads that ran out of their budget.
#[derive(Default)]
pub(crate) struct Checkpoints {
    list: Vec<Checkpoint>,
    bytes: usize,
    recent: Vec<Checkpoint>,
}

impl Checkpoints {
    /// Keeps `checkpoint`, a later one than every kept one. Context lines equal to the last
    /// kept one's are held once.
    pub(crate) fn push(&mut self, mut checkpoint: Checkpoint) {
        let shared = self
            .list
            .last()
            .is_some_and(|last| last.context == checkpoint.context);
        if shared && let Some(last) = self.list.last() {
            checkpoint.context = Arc::clone(&last.context);
        }
        self.bytes += checkpoint.bytes(shared);
        self.list.push(checkpoint);
        while self.list.len() > MAX_CHECKPOINTS || self.bytes > MAX_CHECKPOINT_BYTES {
            let mut index = 0;
            self.list.retain(|_| {
                index += 1;
                index % 2 == 1
            });
            self.bytes = self
                .list
                .iter()
                .enumerate()
                .map(|(index, checkpoint)| {
                    let shared = index.checked_sub(1).is_some_and(|before| {
                        Arc::ptr_eq(&self.list[before].context, &checkpoint.context)
                    });
                    checkpoint.bytes(shared)
                })
                .sum();
        }
    }

    /// Keeps `checkpoint`, a cut a read passed before its budget ran out.
    pub(crate) fn remember(&mut self, checkpoint: Checkpoint) {
        self.recent
            .retain(|known| known.start.byte != checkpoint.start.byte);
        self.recent.push(checkpoint);
        if self.recent.len() > MAX_RECENT {
            self.recent.remove(0);
        }
    }

    /// The latest checkpoint at or before `byte`.
    pub(crate) fn at_or_before(&self, byte: u64) -> Option<&Checkpoint> {
        let end = self
            .list
            .partition_point(|checkpoint| checkpoint.start.byte <= byte);
        self.list[..end]
            .last()
            .into_iter()
            .chain(
                self.recent
                    .iter()
                    .filter(|checkpoint| checkpoint.start.byte <= byte),
            )
            .max_by_key(|checkpoint| checkpoint.start.byte)
    }

    /// The latest checkpoint before the window that holds `byte`, so a read from it gives that
    /// window and the one above.
    pub(crate) fn before(&self, byte: u64) -> Option<&Checkpoint> {
        let held = self.at_or_before(byte)?;
        if held.start.byte == 0 {
            return Some(held);
        }
        self.at_or_before(held.start.byte - 1)
    }
}

/// A label as CommonMark matches it: case folded, with its runs of whitespace as one space.
/// Most labels are already so, and are given back as they are.
fn normalize(label: &str) -> Cow<'_, str> {
    let plain = label.bytes().all(|byte| {
        byte.is_ascii()
            && !byte.is_ascii_uppercase()
            && (byte == b' ' || !byte.is_ascii_whitespace())
    }) && !label.starts_with(' ')
        && !label.ends_with(' ')
        && !label.contains("  ");
    if plain {
        return Cow::Borrowed(label);
    }
    Cow::Owned(
        label
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase(),
    )
}
