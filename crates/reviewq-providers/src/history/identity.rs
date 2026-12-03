//! The identity fields of a Claude Code transcript row.

use std::io::Read;
use std::path::PathBuf;

use reviewq_core::Error;
use reviewq_core::transcripts::file::json::NameBudget;
use reviewq_core::transcripts::file::json::{ID_BYTES, invalid, object, string};
use reviewq_core::transcripts::file::locate::IdentityRecord;
use struson::reader::{JsonReader, JsonStreamReader};

pub(super) fn read(source: impl Read) -> Result<IdentityRecord, Error> {
    let mut reader = JsonStreamReader::new(NameBudget::new(source));
    let mut proof = IdentityRecord::default();
    object(&mut reader, |name, reader| match name {
        "sessionId" => string(reader, ID_BYTES).map(|value| proof.session = value),
        "cwd" => string(reader, 4096).map(|value| proof.cwd = value.map(PathBuf::from)),
        "agentId" => string(reader, ID_BYTES).map(|value| proof.agent = value),
        "isSidechain" => reader
            .next_bool()
            .map(|value| proof.sidechain = value)
            .map_err(invalid),
        _ => reader.skip_value().map_err(invalid),
    })?;
    reader.consume_trailing_whitespace().map_err(invalid)?;
    Ok(proof)
}
