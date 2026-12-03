//! The context lines that replay, ahead of a window cut inside a block, what is open at the
//! cut, so the window's text reads as it does in the whole text.

use satteri_pulldown_cmark::Alignment;

use super::events::{Leaf, Opened, SiteKind};
use reviewq_protocol::api::markdown::MarkdownContainer;

/// The most bytes of context lines a window carries. Past it the window has none, and the
/// later part of what is open reads as plain text.
const MAX_CONTEXT_BYTES: usize = 16 * 1024;

/// The context lines for a cut of `kind` inside `top`, and the blocks open at it from the
/// outermost.
pub(super) fn replay(
    text: &str,
    opened: &[Opened],
    top: Option<u32>,
    kind: SiteKind,
) -> (String, Vec<MarkdownContainer>) {
    let mut chain = Vec::new();
    let mut next = top;
    while let Some(index) = next {
        let Some(container) = opened.get(index as usize) else {
            break;
        };
        chain.push(container);
        next = container.parent;
    }
    chain.reverse();
    let open = chain.iter().map(|container| container.kind).collect();
    let mut lines = String::new();
    for (depth, container) in chain.iter().enumerate() {
        let last = depth + 1 == chain.len();
        let marker = &text[container.marker.clone()];
        match (&container.leaf, container.kind) {
            (_, MarkdownContainer::Quote | MarkdownContainer::Item) => {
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
                    // A placeholder item with the list's own first marker, so the next item
                    // continues the same list.
                    lines.push_str(marker.trim_end());
                    lines.push_str(" x\n");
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
            return (String::new(), Vec::new());
        }
    }
    (lines, open)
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
