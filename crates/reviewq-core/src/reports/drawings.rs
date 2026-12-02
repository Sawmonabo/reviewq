use reviewq_protocol::ids::ReportHash;

pub const MAX_DRAWING_BYTES: usize = 64 * 1024;

pub struct DrawingOutput {
    pub svg: String,
    /// Fingerprint of the fonts the fixed producer page actually used.
    pub font: ReportHash,
}
