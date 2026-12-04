//! Where a cut between two top-level blocks may fall, so the page's parser reads both sides as
//! the service does, and where a cut may fall when none can.

use super::events::{Block, BlockKind, Parsed};

/// A list marker that can change how its own container or its neighbours read: an empty one,
/// or an ordered one other than 1.
pub(crate) enum Marker {
    Empty,
    NoninitialOrdered,
}

/// The marker of `line`'s first list item after any quote markers, when it is one that reads
/// differently away from its neighbours.
pub(crate) fn context_sensitive_marker(mut line: &str) -> Option<Marker> {
    line = line.trim_ascii();
    while let Some(quoted) = line.strip_prefix('>') {
        line = quoted.trim_ascii_start();
    }
    let marker_end = line.find([' ', '\t']).unwrap_or(line.len());
    let (marker, content) = line.split_at(marker_end);
    match marker.as_bytes() {
        [b'*' | b'+' | b'-'] if content.is_empty() => Some(Marker::Empty),
        [number @ .., b'.' | b')']
            if (1..=9).contains(&number.len()) && number.iter().all(u8::is_ascii_digit) =>
        {
            if content.is_empty() {
                Some(Marker::Empty)
            } else if number != b"1" {
                Some(Marker::NoninitialOrdered)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether a cut may fall at the start of top-level block `index` of `parsed`, whose window
/// starts at byte `window` of `text`.
pub(super) fn allows(text: &str, window: usize, parsed: &Parsed, index: usize) -> bool {
    let Some(block) = parsed.blocks.get(index) else {
        return false;
    };
    let Some(previous) = index
        .checked_sub(1)
        .and_then(|before| parsed.blocks.get(before))
    else {
        return false;
    };
    let at = block.start;
    if at <= window || previous.end > at || !after_empty_line(text, at) {
        return false;
    }
    let line = line_at(text, at);
    if !plain_start(line)
        || matches!(context_sensitive_marker(line), Some(Marker::Empty))
        || line.starts_with("[^")
        || line.starts_with('<')
        || line.starts_with('\u{feff}')
        || (line.starts_with('[') && line.contains("]:"))
    {
        return false;
    }
    if matches!(
        previous.kind,
        BlockKind::Footnote
            | BlockKind::Html
            | BlockKind::Table {
                leading_pipe: false
            }
    ) || matches!(
        block.kind,
        BlockKind::Table {
            leading_pipe: false
        }
    ) || (block.kind == BlockKind::Paragraph
        && parsed.blocks.get(index + 1).is_some_and(|next| {
            next.kind
                == BlockKind::Table {
                    leading_pipe: false,
                }
        }))
    {
        return false;
    }
    // The first block after a run of link definitions: the parser gives a definition no
    // block, so a run is found from the definitions' own spans.
    let first = parsed
        .definitions
        .partition_point(|definition| definition.at < previous.start);
    if parsed
        .definitions
        .get(first)
        .is_some_and(|definition| definition.at < at)
    {
        return false;
    }
    // A stream cannot see the whole text's line endings, so after any CR in the window only a
    // paragraph line or a fence, which read the same either way, may start the next.
    let first = parsed
        .carriages
        .partition_point(|carriage| *carriage < window);
    let carriage = parsed
        .carriages
        .get(first)
        .is_some_and(|carriage| *carriage < at);
    !carriage || paragraph_line(line) || fence_line(line)
}

/// The latest cut no rule allows, at or before `limit`, taken when no allowed cut falls within
/// two windows: after an empty line at a settled top-level start, else at any settled
/// top-level start, else at a blank line or a line that begins a link definition, else at
/// any top-level start.
pub(super) fn forced(
    text: &str,
    window: usize,
    limit: usize,
    parsed: &Parsed,
    settled: usize,
) -> Option<usize> {
    let starts = |blocks: &[Block]| {
        blocks
            .iter()
            .skip(1)
            .map(|block| block.start)
            .filter(|at| (window + 1..=limit).contains(at))
            .collect::<Vec<_>>()
    };
    let settled_starts = starts(&parsed.blocks[..settled.min(parsed.blocks.len())]);
    if let Some(at) = settled_starts
        .iter()
        .rev()
        .find(|at| after_empty_line(text, **at))
    {
        return Some(*at);
    }
    if let Some(at) = settled_starts.last() {
        return Some(*at);
    }
    let blank = (window + 1..=limit)
        .rev()
        .find(|at| is_line_start(text, *at) && after_empty_line(text, *at));
    let definition = parsed
        .definitions
        .iter()
        .map(|definition| line_start(text, definition.at))
        .filter(|at| (window + 1..=limit).contains(at))
        .max();
    blank
        .max(definition)
        .or_else(|| starts(&parsed.blocks).last().copied())
}

/// The start of the line that holds byte `at`. A line ends at LF, CR or CR LF.
pub(super) fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind(['\n', '\r']).map_or(0, |index| index + 1)
}

/// The start of the line after the one that holds byte `from`, if the text has one.
pub(super) fn next_line(text: &str, from: usize) -> Option<usize> {
    let index = from + text[from..].find(['\n', '\r'])?;
    Some(if text[index..].starts_with("\r\n") {
        index + 2
    } else {
        index + 1
    })
}

/// Whether byte `at` starts a line: it follows a line ending, and does not split CR LF.
pub(super) fn is_line_start(text: &str, at: usize) -> bool {
    let bytes = text.as_bytes();
    at > 0
        && matches!(bytes[at - 1], b'\n' | b'\r')
        && !(bytes[at - 1] == b'\r' && bytes.get(at) == Some(&b'\n'))
}

/// The line that starts at byte `at`, without its line ending.
fn line_at(text: &str, at: usize) -> &str {
    let rest = &text[at..];
    rest.find(['\n', '\r']).map_or(rest, |end| &rest[..end])
}

/// Whether the line before byte `at`, a line start, holds nothing before its line ending.
pub(super) fn after_empty_line(text: &str, at: usize) -> bool {
    let bytes = text.as_bytes();
    if at == 0 || !matches!(bytes[at - 1], b'\n' | b'\r') {
        return false;
    }
    let ending = if bytes[at - 1] == b'\n' && at >= 2 && bytes[at - 2] == b'\r' {
        2
    } else {
        1
    };
    let end = at - ending;
    end > 0 && matches!(bytes[end - 1], b'\n' | b'\r')
}

/// Whether `line` starts with neither a space nor a tab and holds no tab before its first
/// letter or digit.
fn plain_start(line: &str) -> bool {
    if line.starts_with([' ', '\t']) {
        return false;
    }
    let first = line.find(char::is_alphanumeric).unwrap_or(line.len());
    !line[..first].contains('\t')
}

/// Whether `line` can only continue or start a paragraph: it starts with a letter, or with
/// digits not followed by `.` or `)`.
fn paragraph_line(line: &str) -> bool {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        return !matches!(line.as_bytes().get(digits), Some(b'.' | b')'));
    }
    line.chars().next().is_some_and(char::is_alphabetic)
}

fn fence_line(line: &str) -> bool {
    line.starts_with("```") || line.starts_with("~~~")
}
