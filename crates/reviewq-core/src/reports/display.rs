//! Native source spans for a published report version. Browser admission still uses its own validator.

use reviewq_protocol::api::reports::DisplayFallback;

use super::ReportSummary;
use crate::markdown::{
    DisplayIndex, DisplayLayout, DisplayWindowBlock, HtmlRendering, display_index,
};

mod cards;

/// Format 3 adds each finding card's leading Markdown to the layout.
pub const DISPLAY_INDEX_FORMAT: u32 = 3;

/// Jump by byte offset, move on either side of a returned block, or read an exact span range.
#[derive(Clone, Copy)]
pub enum DisplayWindowPosition {
    AtByte { offset: u64, with_layout: bool },
    Exact { from: u64, to: u64 },
    Before(u32),
    After(u32),
}

pub struct DisplayWindow {
    pub report: ReportSummary,
    pub state: DisplayWindowState,
}

pub enum DisplayWindowState {
    Building,
    Fallback(DisplayFallback),
    Ready {
        total_blocks: u32,
        blocks: Vec<DisplayWindowBlock>,
        previous: Option<u32>,
        next: Option<u32>,
        layout: Option<DisplayLayout>,
    },
}

/// Index a published report version's text, whose reader shows raw HTML as text, so HTML
/// keeps the windowed reader. Each finding card's card line and Location field also carry
/// their leading Markdown for the findings list. Otherwise as `build_display_index`.
pub fn build_report_display_index(source: &str) -> DisplayIndex {
    let mut index = display_index(source, HtmlRendering::Text);
    if let DisplayIndex::Indexed(layout) = &mut index {
        cards::mark(source, &mut layout.blocks);
    }
    index
}
