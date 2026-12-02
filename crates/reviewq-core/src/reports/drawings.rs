use futures_util::future::BoxFuture;
use reviewq_protocol::ids::ReportHash;

use crate::Error;

pub const MAX_DRAWING_BYTES: usize = 64 * 1024;

pub struct DrawingOutput {
    pub svg: String,
    /// Fingerprint of the fonts the fixed producer page actually used.
    pub font: ReportHash,
}

pub trait DrawingRenderer: Send + Sync {
    fn can_draw(&self, font: Option<&ReportHash>) -> bool;
    fn draw(&self, source: String) -> BoxFuture<'_, Result<DrawingOutput, Error>>;
    fn ready_font(&self, source: &ReportHash) -> Result<Option<ReportHash>, Error>;
    fn publish(
        &self,
        source: ReportHash,
        drawing: DrawingOutput,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn read(&self, source: ReportHash, font: ReportHash) -> BoxFuture<'_, Result<String, Error>>;
    fn expire(&self) -> BoxFuture<'_, Result<(), Error>>;
}
