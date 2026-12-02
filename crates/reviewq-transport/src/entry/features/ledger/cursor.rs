//! The `read_draft` cursor: the app's `DraftCursor` signed with the service's cursor key,
//! so an agent passes back only a cursor ReviewQ issued. The store checks that it belongs to
//! the run and selection it continues.

use reviewq_core::Error;
use reviewq_core::reports::{DraftCursor, DraftSelection};
use reviewq_protocol::ids::PageCursor;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use serde::{Deserialize, Serialize};

use crate::entry::pages::parse;
use reviewq_core::Core;

/// Separates ledger cursors from every other cursor the service signs.
const SCOPE: &[u8] = b"reviewq-ledger-cursor-v1";

/// A `DraftCursor` as signed text: finding IDs and note sections by their labels.
#[derive(Deserialize, Serialize)]
struct Position {
    run: String,
    selection: Selection,
    sequence: u64,
    position: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    Short,
    Findings(Vec<String>),
    Notes(Vec<String>),
}

/// The cursor a page returns for the rest of its read.
pub(super) fn encode(core: &Core, cursor: DraftCursor) -> Result<PageCursor, Error> {
    let position = Position {
        run: cursor.run.as_str().to_owned(),
        selection: match cursor.selection {
            DraftSelection::Short => Selection::Short,
            DraftSelection::Findings(ids) => {
                Selection::Findings(ids.iter().map(ToString::to_string).collect())
            }
            DraftSelection::Notes(sections) => {
                Selection::Notes(sections.iter().map(ToString::to_string).collect())
            }
        },
        sequence: cursor.sequence.get(),
        position: cursor.position,
    };
    PageCursor::new(&core.encode_cursor(SCOPE, &position)?).map_err(|_| Error::Internal)
}

/// The cursor an agent passed back. A cursor ReviewQ did not issue is a field error at
/// `/cursor`, so the agent reads again from the first page.
pub(super) fn decode(core: &Core, value: &PageCursor) -> Result<DraftCursor, Error> {
    let refused = || {
        Error::InvalidFields(vec![FieldError::new(
            "/cursor",
            format!(
                "This is not a cursor {} returned. Read again without cursor to start from the first page.",
                Tool::ReadDraft.name()
            ),
        )])
    };
    let position: Position = core
        .decode_cursor(SCOPE, value.as_str())
        .map_err(|_| refused())?;
    let selection = match position.selection {
        Selection::Short => DraftSelection::Short,
        Selection::Findings(ids) => DraftSelection::Findings(
            ids.iter()
                .map(|id| parse(id))
                .collect::<Result<_, _>>()
                .map_err(|_| refused())?,
        ),
        Selection::Notes(sections) => DraftSelection::Notes(
            sections
                .iter()
                .map(|section| section.parse())
                .collect::<Result<_, _>>()
                .map_err(|_| refused())?,
        ),
    };
    Ok(DraftCursor {
        run: parse(&position.run).map_err(|_| refused())?,
        selection,
        sequence: Revision::try_from(position.sequence).map_err(|_| refused())?,
        position: position.position,
    })
}
