//! Every cut the rule allows in a whole text, listed straight from the rule rather than from the
//! cutter's choices, for the build gate that checks each against the page's parser.

use reviewq_protocol::api::markdown::MarkdownContainer;

use super::WINDOW_BYTES;
use super::context::replay;
use super::cutter::{inside_spans, spaced};
use super::events::{Listing, Site, SiteKind, parse};
use super::rule;
use super::state::Held;

/// A cut the rule allows: its byte, its kind, and the blocks open at it from the outermost.
pub struct AllowedCut {
    pub byte: usize,
    pub kind: AllowedKind,
    pub open: Vec<MarkdownContainer>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllowedKind {
    /// Between two top-level blocks.
    TopLevel,
    /// Between two children of an open container.
    Children,
    /// Between two lines of a leaf.
    Lines,
    /// Inside a line longer than a window, at whitespace.
    InLine,
}

/// Every cut the rule allows in `text`, parsed whole: each top-level start the rule allows, each
/// site between children or lines of a block, and each whitespace the cut inside a line longer
/// than a window may take. A site whose context lines are past their bound is a forced cut, not
/// a rule cut, and is left out.
pub fn allowed_cuts(text: &str) -> Vec<AllowedCut> {
    let held = Held::default();
    let mut listing = Listing::default();
    let end = text.len();
    let parsed = parse(text, 0, (end, end), &held, 0, (None, Some(&mut listing)));
    let mut cuts = (1..parsed.blocks.len())
        .filter(|index| rule::allows(text, 0, &parsed, *index))
        .map(|index| AllowedCut {
            byte: parsed.blocks[index].start,
            kind: AllowedKind::TopLevel,
            open: Vec::new(),
        })
        .collect::<Vec<_>>();
    for site in &listing.sites {
        let Some((_, open)) = replay(text, &parsed.opened, site) else {
            continue;
        };
        cuts.push(AllowedCut {
            byte: site.at,
            kind: match site.kind {
                SiteKind::Children => AllowedKind::Children,
                SiteKind::Lines => AllowedKind::Lines,
                SiteKind::InLine => AllowedKind::InLine,
            },
            open,
        });
    }
    // The blocks open at each byte, found by one sweep over the opened blocks, which nest.
    let inside = inside_spans(&parsed.spans);
    let mut stack: Vec<u32> = Vec::new();
    let mut next = 0;
    let mut line = 0;
    while line < end {
        let line_end = text[line..]
            .find(['\n', '\r'])
            .map_or(end, |index| line + index);
        if line_end - line > WINDOW_BYTES {
            for at in line + 1..line_end {
                if !spaced(text, line, at, &inside) {
                    continue;
                }
                while stack
                    .last()
                    .is_some_and(|top| listing.ends[*top as usize] <= at)
                {
                    stack.pop();
                }
                while let Some(opened) = parsed.opened.get(next)
                    && opened.marker.start <= at
                {
                    while stack
                        .last()
                        .is_some_and(|top| listing.ends[*top as usize] <= opened.marker.start)
                    {
                        stack.pop();
                    }
                    stack.push(next as u32);
                    next += 1;
                }
                while stack
                    .last()
                    .is_some_and(|top| listing.ends[*top as usize] <= at)
                {
                    stack.pop();
                }
                let site = Site {
                    at,
                    kind: SiteKind::InLine,
                    top: stack.last().copied(),
                    before: 0,
                };
                let Some((_, open)) = replay(text, &parsed.opened, &site) else {
                    continue;
                };
                cuts.push(AllowedCut {
                    byte: at,
                    kind: AllowedKind::InLine,
                    open,
                });
            }
        }
        line = rule::next_line(text, line_end).unwrap_or(end);
    }
    cuts.sort_by_key(|cut| cut.byte);
    cuts
}
