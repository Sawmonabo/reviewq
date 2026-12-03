//! What a scan keeps between asks, with nothing stored: the definitions and labels it passed,
//! and checkpoints at its cuts, each bounded whatever the text's size.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use super::Units;
use reviewq_protocol::api::markdown::MarkdownContainer;

/// The most bytes of definitions a scan holds; past them a reference shows as written.
const MAX_DEFINITION_BYTES: usize = 64 * 1024;
/// The most bytes of footnote and reference labels a scan holds.
const MAX_LABEL_BYTES: usize = 64 * 1024;
/// The most checkpoints a scan holds; past them every other one is dropped.
const MAX_CHECKPOINTS: usize = 4096;
/// The most bytes of context lines its checkpoints hold together.
const MAX_CHECKPOINT_CONTEXT_BYTES: usize = 256 * 1024;
/// The longest context lines a checkpoint keeps; one with longer ones cannot be resumed from.
const MAX_KEPT_CONTEXT_BYTES: usize = 1024;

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
    /// The window's context lines, or `None` when they were too long to keep, so the scan
    /// cannot start here.
    pub(crate) context: Option<String>,
    pub(crate) open: Vec<MarkdownContainer>,
    pub(crate) forced: bool,
    pub(crate) definitions: usize,
    pub(crate) footnotes: usize,
}

/// The checkpoints of one text in order, thinned to stay inside their bounds.
#[derive(Default)]
pub(crate) struct Checkpoints {
    list: Vec<Checkpoint>,
    context_bytes: usize,
}

impl Checkpoints {
    /// Keeps `checkpoint`, a later one than every kept one.
    pub(crate) fn push(&mut self, mut checkpoint: Checkpoint) {
        if checkpoint
            .context
            .as_ref()
            .is_some_and(|context| context.len() > MAX_KEPT_CONTEXT_BYTES)
        {
            checkpoint.context = None;
        }
        self.context_bytes += checkpoint.context.as_ref().map_or(0, String::len);
        self.list.push(checkpoint);
        while self.list.len() > MAX_CHECKPOINTS || self.context_bytes > MAX_CHECKPOINT_CONTEXT_BYTES
        {
            let mut index = 0;
            self.list.retain(|_| {
                index += 1;
                index % 2 == 1
            });
            self.context_bytes = self
                .list
                .iter()
                .map(|checkpoint| checkpoint.context.as_ref().map_or(0, String::len))
                .sum();
        }
    }

    /// The latest checkpoint the scan can start from at or before `byte`.
    pub(crate) fn at_or_before(&self, byte: u64) -> Option<&Checkpoint> {
        let end = self
            .list
            .partition_point(|checkpoint| checkpoint.start.byte <= byte);
        self.list[..end]
            .iter()
            .rev()
            .find(|checkpoint| checkpoint.context.is_some())
    }

    /// The latest checkpoint the scan can start from before the window that holds `byte`, so
    /// a read from it gives that window and the one above.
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
