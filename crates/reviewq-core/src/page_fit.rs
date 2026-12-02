//! Fitting a page of a list to the limit of the reply that carries it.

use crate::{Error, Result};

/// The page of the first `count` items, with `count` halved from `len` until `fits` says the
/// built page fits. A page of one item or none that does not fit answers `PayloadTooLarge`.
pub(crate) fn fit_page<T>(
    len: usize,
    mut build: impl FnMut(usize) -> Result<T>,
    fits: impl Fn(&T) -> Result<bool>,
) -> Result<T> {
    let mut count = len;
    loop {
        let page = build(count)?;
        if fits(&page)? {
            return Ok(page);
        }
        if count <= 1 {
            return Err(Error::PayloadTooLarge);
        }
        count /= 2;
    }
}
