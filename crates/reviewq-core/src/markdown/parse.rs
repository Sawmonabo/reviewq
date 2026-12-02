//! The parser options the reader uses, the heading and fence reads built on them, and the code
//! ranges of plain CommonMark.

use std::borrow::Cow;
use std::ops::Range;

use satteri_pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// The parser options for report text, shared by the display index, the drawing finder and
/// the ledger's field checks, so a field is judged as the reader parses the report.
pub(crate) const REPORT_MARKDOWN: Options = Options::ENABLE_GFM
    .union(Options::ENABLE_TABLES)
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_FOOTNOTES);

/// `text` parsed with the reader's options (`REPORT_MARKDOWN`), so a field is judged as the
/// reader will parse the report. The parser drops a leading byte-order mark and reports
/// offsets without it, so leading marks are skipped here and their length added back to every
/// offset.
pub(crate) struct Parse<'a> {
    parser: Parser<'a>,
    skip: usize,
}

impl<'a> Parse<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        let skip = text.len() - text.trim_start_matches('\u{feff}').len();
        Self {
            parser: Parser::new_ext(&text[skip..], REPORT_MARKDOWN),
            skip,
        }
    }

    /// Where the first link reference definition starts. Definitions emit no event, so the
    /// parser's table of them is read before the events.
    pub(crate) fn first_definition(&self) -> Option<usize> {
        self.parser
            .reference_definitions()
            .iter()
            .map(|(_, definition)| definition.span.start + self.skip)
            .min()
    }

    /// The parser's events, each with its source range.
    pub(crate) fn events(self) -> impl Iterator<Item = (Event<'a>, Range<usize>)> {
        let skip = self.skip;
        self.parser
            .into_offset_iter()
            .map(move |(event, range)| (event, range.start + skip..range.end + skip))
    }
}

struct Heading {
    level: u8,
    /// The heading's source without its final line ending.
    replace: Range<usize>,
    /// Its inline text, one source slice per line, so escapes and code spans stay as written.
    /// A line starts at its first inline, after any quote marker or indentation the
    /// containers put before it.
    lines: Vec<Range<usize>>,
}

/// Writes every heading of an authored field, ATX or setext, as an ATX heading shifted so the
/// shallowest is level four and deeper levels stop at six. Every other line is returned
/// unchanged, and text without a heading is returned borrowed.
///
/// A heading inside a quote or list item is rewritten in place and keeps its container
/// markers. Setext text over several lines is joined into one line with single spaces. Text
/// that ends in `#` gets a closing ` #`, so the ATX form keeps that character.
pub(crate) fn shift_headings(text: &str) -> Cow<'_, str> {
    let headings = headings(text);
    let Some(shallowest) = headings.iter().map(|heading| heading.level).min() else {
        return Cow::Borrowed(text);
    };
    let mut shifted = String::with_capacity(text.len() + 4 * headings.len());
    let mut copied = 0;
    for heading in &headings {
        shifted.push_str(&text[copied..heading.replace.start]);
        let level = (heading.level + 4 - shallowest).min(6);
        shifted.extend(std::iter::repeat_n('#', usize::from(level)));
        let mut wrote = false;
        for line in heading
            .lines
            .iter()
            .flat_map(|line| text[line.clone()].split('\n'))
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            shifted.push(' ');
            shifted.push_str(line);
            wrote = true;
        }
        if wrote && shifted.ends_with('#') {
            shifted.push_str(" #");
        }
        copied = heading.replace.end;
    }
    shifted.push_str(&text[copied..]);
    Cow::Owned(shifted)
}

/// The byte range of each top-level fenced code block of `text`, from its opening fence to
/// the end of its closing one. A line that starts inside a range after its first byte is the
/// block's content.
pub(crate) fn fenced_code(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut depth = 0_usize;
    for (event, range) in Parse::new(text).events() {
        match event {
            Event::Start(tag) => {
                if depth == 0 && matches!(tag, Tag::CodeBlock(CodeBlockKind::Fenced(_))) {
                    found.push(range);
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    found
}

/// The byte range of every code block and code span of `source` read as plain CommonMark, in
/// source order, for a converter that leaves Markdown code as written. A code block holds no
/// other element, so nothing inside one is listed.
pub fn code_ranges(source: &str) -> Vec<Range<usize>> {
    let skip = source.len() - source.trim_start_matches('\u{feff}').len();
    let mut ranges = Vec::new();
    for (event, range) in Parser::new_ext(&source[skip..], Options::empty()).into_offset_iter() {
        match event {
            Event::Code(_) | Event::Start(Tag::CodeBlock(_)) => {
                ranges.push(range.start + skip..range.end + skip);
            }
            _ => {}
        }
    }
    ranges
}

/// Every heading of `text`, in source order.
fn headings(text: &str) -> Vec<Heading> {
    let mut found = Vec::new();
    let mut current: Option<Heading> = None;
    let mut line: Option<Range<usize>> = None;
    // Where the current line's text may start: past the last line break.
    let mut floor = 0;
    for (event, range) in Parse::new(text).events() {
        let Some(heading) = current.as_mut() else {
            if let Event::Start(Tag::Heading { level, .. }) = event {
                let mut end = range.end;
                while end > range.start && matches!(text.as_bytes()[end - 1], b'\n' | b'\r') {
                    end -= 1;
                }
                floor = range.start;
                current = Some(Heading {
                    level: level as u8,
                    replace: range.start..end,
                    lines: Vec::new(),
                });
            }
            continue;
        };
        match event {
            Event::End(TagEnd::Heading(_)) => {
                heading.lines.extend(line.take());
                found.extend(current.take());
            }
            // A break at any depth ends the line, even inside emphasis or a link that goes
            // on, so the next line's container markers are never part of its text.
            Event::SoftBreak | Event::HardBreak => {
                heading.lines.extend(
                    line.take()
                        .map(|open| open.start..open.end.min(range.start)),
                );
                floor = range.end;
            }
            // An inline that opened on an earlier line reports its whole range, so a line
            // starts no earlier than the break before it.
            _ => {
                line = Some(match line.take() {
                    Some(open) => open.start..open.end.max(range.end),
                    None => range.start.max(floor)..range.end,
                });
            }
        }
    }
    found
}
