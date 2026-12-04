use std::fs::File;
use std::path::Path;
use std::sync::Mutex;

use reviewq_utils::fs::scratch_file_in;

use crate::providers::git_hosting::MrIdentity;

// A decoded selected patch is smaller than its bounded 32 MiB JSON response, and a spool stops
// at that size. Reserve the entire possible file before creating it. The counter survives
// Git hosting connection replacement and includes detached responses and decoders.
pub(in crate::changes) const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 128 * 1024 * 1024;
static RESERVED: Mutex<Vec<Option<ScratchKey>>> = Mutex::new(Vec::new());

#[derive(PartialEq, Eq)]
pub(in crate::changes) struct ScratchKey {
    pub source: MrIdentity,
    pub revision: String,
    pub ordinal: u32,
}

pub(in crate::changes) struct ScratchFile {
    pub file: File,
    _reservation: Reservation,
}

impl ScratchFile {
    /// A reserved private file in `data_dir`. A patch body's `key` keeps two readers from making
    /// the same file; a spool has none.
    pub(in crate::changes) fn create(data_dir: &Path, key: Option<ScratchKey>) -> Option<Self> {
        let reservation = Reservation::acquire(key)?;
        let file = scratch_file_in(data_dir).ok()??;
        Some(Self {
            file,
            _reservation: reservation,
        })
    }
}

struct Reservation(Option<ScratchKey>);

impl Reservation {
    fn acquire(key: Option<ScratchKey>) -> Option<Self> {
        let mut entries = RESERVED.lock().ok()?;
        if entries.len() >= MAX_TOTAL_BYTES / MAX_FILE_BYTES
            || (key.is_some() && entries.contains(&key))
        {
            return None;
        }
        entries.push(key.as_ref().map(|key| ScratchKey {
            source: key.source.clone(),
            revision: key.revision.clone(),
            ordinal: key.ordinal,
        }));
        Some(Self(key))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut entries) = RESERVED.lock()
            && let Some(index) = entries.iter().position(|key| key == &self.0)
        {
            entries.swap_remove(index);
        }
    }
}
