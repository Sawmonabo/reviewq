//! The context lines that replay, ahead of a window cut inside a block, what is open at the
//! cut, so the window's text reads as it does in the whole text.

use satteri_pulldown_cmark::Alignment;

use super::events::{Site, SiteKind};
use super::opened::{Leaf, Opened};
use reviewq_protocol::api::markdown::MarkdownContainer;

/// The most bytes of context lines a window carries. Past it the window has none, and the
/// later part of what is open reads as plain text.
const MAX_CONTEXT_BYTES: usize = 16 * 1024;

/// The context lines for a cut at `site`, and the blocks open at it from the outermost; `None`
/// when the lines are past their bound. An ordered list's items keep the numbers the whole
/// text gives them: a placeholder item numbered one less goes ahead of the item the cut is in,
/// or of the item that follows a cut between items.
pub(super) fn replay(
    text: &str,
    opened: &[Opened],
    site: &Site,
) -> Option<(String, Vec<MarkdownContainer>)> {
    let kind = site.kind;
    let chain = chain(opened, site.top)
        .into_iter()
        .filter_map(|index| opened.get(index as usize))
        .collect::<Vec<_>>();
    let open = chain.iter().map(|container| container.kind).collect();
    let mut lines = String::new();
    for (depth, container) in chain.iter().enumerate() {
        let last = depth + 1 == chain.len();
        let marker = &text[container.marker.clone()];
        match (&container.leaf, container.kind) {
            (_, MarkdownContainer::Quote | MarkdownContainer::Item) => {
                // An item after the first of an ordered list: a placeholder item ahead of it
                // carries the number before its own, and its own marker keeps its width.
                if container.kind == MarkdownContainer::Item
                    && let Some(number) = container.number
                    && let Some(list) = container.parent.and_then(|list| opened.get(list as usize))
                    && list.number.is_some_and(|first| number > first)
                {
                    placeholder(&mut lines, number - 1, marker);
                    lines.push_str(&continuation(text, &chain[..depth]));
                }
                lines.push_str(marker);
                if last {
                    // A placeholder child, then an empty line inside the container, so the
                    // next child starts a block of its own.
                    lines.push_str("x\n");
                    lines.push_str(continuation(text, &chain).trim_end());
                    lines.push('\n');
                }
            }
            (_, MarkdownContainer::List) => {
                if last {
                    // A placeholder item with the list's own marker, numbered one less than
                    // the item after the cut, so that item continues the same list.
                    match container.number {
                        Some(first) => placeholder(
                            &mut lines,
                            (first + site.before as u64).saturating_sub(1),
                            marker,
                        ),
                        None => {
                            lines.push_str(marker.trim_end());
                            lines.push_str(" x\n");
                        }
                    }
                }
            }
            (_, MarkdownContainer::Footnote) => {
                lines.push_str(marker);
                if last {
                    lines.push_str("x\n\n");
                }
            }
            (Leaf::Fence { indent, fence }, _) => {
                lines.extend(std::iter::repeat_n(' ', *indent));
                lines.push_str(&text[fence.clone()]);
                lines.push('\n');
            }
            (Leaf::Indented, _) => lines.push_str("    x\n"),
            (Leaf::Html(opener), _) => {
                lines.push_str(opener);
                lines.push('\n');
            }
            (Leaf::Table(alignments), _) => {
                lines.push('|');
                for _ in alignments {
                    lines.push_str(" x |");
                }
                lines.push('\n');
                lines.push_str(&continuation(text, &chain[..depth]));
                lines.push('|');
                for alignment in alignments {
                    lines.push_str(match alignment {
                        Alignment::None => " --- |",
                        Alignment::Left => " :-- |",
                        Alignment::Center => " :-: |",
                        Alignment::Right => " --: |",
                    });
                }
                lines.push('\n');
            }
            (Leaf::None, _) => {
                lines.push('x');
                if kind != SiteKind::InLine {
                    lines.push('\n');
                }
            }
        }
        if lines.len() > MAX_CONTEXT_BYTES {
            return None;
        }
    }
    Some((lines, open))
}

/// The indexes of the blocks open at `top`, from the outermost.
pub(super) fn chain(opened: &[Opened], top: Option<u32>) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut next = top;
    while let Some(index) = next {
        let Some(container) = opened.get(index as usize) else {
            break;
        };
        chain.push(index);
        next = container.parent;
    }
    chain.reverse();
    chain
}

/// A placeholder item numbered `number`, with the delimiter of the ordered list marker `marker`.
fn placeholder(lines: &mut String, number: u64, marker: &str) {
    let delimiter = if marker
        .trim_start_matches(|ch: char| ch.is_ascii_digit())
        .starts_with(')')
    {
        ')'
    } else {
        '.'
    };
    lines.push_str(&format!("{number}{delimiter} x\n"));
}

/// What a later line of `chain` starts with to stay inside it: a quote's marker, or a list
/// item's or footnote's width in spaces.
fn continuation(text: &str, chain: &[&Opened]) -> String {
    let mut line = String::new();
    for container in chain {
        match container.kind {
            MarkdownContainer::Quote => line.push_str(&text[container.marker.clone()]),
            MarkdownContainer::Item => {
                let width = text[container.marker.clone()].chars().count();
                line.extend(std::iter::repeat_n(' ', width));
            }
            MarkdownContainer::Footnote => line.push_str("    "),
            _ => {}
        }
    }
    line
}
