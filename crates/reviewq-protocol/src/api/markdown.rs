//! Markdown past the reader's limits: the service cuts it into windows as a stream, and the
//! browser draws the windows near its view with its own parser.

use serde::Serialize;

use crate::ids::ReportHash;
use crate::ids::numbers::SafeCount;
use crate::labelled;
use crate::reply::Success;

labelled!(
    /// A block open at a window's start that the window before also holds, from the outermost.
    MarkdownContainer {
        Quote => "quote",
        List => "list",
        Item => "item",
        Code => "code",
        Html => "html",
        Table => "table",
        Paragraph => "paragraph",
        Footnote => "footnote",
    }
);

/// One window of a text the service cut. Its starts are counted from the text's start in
/// bytes, code points and UTF-16 units; its ends in bytes and UTF-16 units.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownWindow {
    pub byte_start: SafeCount,
    pub scalar_start: SafeCount,
    pub utf16_start: SafeCount,
    pub byte_end: SafeCount,
    pub utf16_end: SafeCount,
    /// Lines the reader parses ahead of the window's text so the blocks open at its start
    /// read as they do in the whole text. What they draw is dropped.
    pub context: String,
    /// The blocks open at the window's start, which continue the window before's.
    pub open: Vec<MarkdownContainer>,
    /// The byte where each block of `open` starts, which names it in `facts`.
    pub open_starts: Vec<SafeCount>,
    /// What the scan has learned so far, past the window, about the blocks open at its start
    /// or its end: a list that turns loose, a paragraph that turns into a heading, a table's
    /// column widths.
    pub facts: Vec<MarkdownFact>,
    /// Whether the window's start is a cut taken because no other cut fell within two
    /// windows. The reader checks every cut; this one never ends a run drawn as source.
    pub forced: bool,
    /// Footnotes numbered before the window.
    pub footnotes_before: SafeCount,
    /// Each footnote the window calls, with its number.
    pub footnotes: Vec<MarkdownFootnote>,
    /// Each link definition the window holds, and whether a reference to its label is known.
    pub definitions: Vec<MarkdownDefinitionUse>,
    /// The next window's first line, for the reader's check of the cut at this window's end;
    /// absent on the text's last window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_line: Option<MarkdownNextLine>,
    /// The window's text; absent where the browser holds the text and slices it itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A late fact about the block that starts at `start`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownFact {
    pub start: SafeCount,
    /// A list with a blank line between its items somewhere.
    pub loose: bool,
    /// A paragraph whose last line is followed by a setext underline: the heading's level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_level: Option<u8>,
    /// A table's column widths in characters, by the rule of a table page, over the table's
    /// first window.
    pub widths: Vec<u8>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownFootnote {
    pub label: String,
    pub number: SafeCount,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownDefinitionUse {
    pub label: String,
    pub referenced: bool,
}

/// The next window's first line, cut at that window's end, with that window's context lines.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownNextLine {
    pub byte_end: SafeCount,
    pub utf16_end: SafeCount,
    pub context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// The first definition of a label the scan passed, written as one definition line.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownDefinition {
    pub label: String,
    pub markdown: String,
}

/// Windows of a transcript's text around one byte, read through the scan the service keeps
/// for that text.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownScan {
    pub sha256: ReportHash,
    pub byte_length: SafeCount,
    /// How far the scan has cut the text. With no windows, the asked byte is past it and the
    /// browser asks again.
    pub scanned_to: SafeCount,
    pub complete: bool,
    pub windows: Vec<MarkdownWindow>,
    /// The definitions passed after the count the browser holds.
    pub definitions: Vec<MarkdownDefinition>,
    /// How many definitions the browser holds once it has these.
    pub definition_count: SafeCount,
}

pub type MarkdownScanResponse = Success<MarkdownScan>;

/// Every window of a text the browser holds and posted, without the text.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct MarkdownCuts {
    pub windows: Vec<MarkdownWindow>,
    pub definitions: Vec<MarkdownDefinition>,
}

pub type MarkdownCutsResponse = Success<MarkdownCuts>;
