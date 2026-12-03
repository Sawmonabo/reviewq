//! Reading stored values into the types they hold. A value that does not convert is
//! `Error::Internal`, because only ReviewQ writes these rows.

use std::ffi::OsString;
use std::fmt::Display;
use std::os::unix::ffi::OsStringExt;
use std::str::FromStr;

use reviewq_utils::fs::AbsolutePath;
use rusqlite::Row;

use crate::Error;

/// A stored number converted into the type it holds, such as a revision.
pub(crate) fn stored<T: TryFrom<V>, V>(value: V) -> Result<T, Error> {
    T::try_from(value).map_err(|_| Error::Internal)
}

/// Stored text parsed into the type it holds.
pub(crate) fn parse<T: FromStr>(text: &str) -> Result<T, Error> {
    text.parse().map_err(|_| Error::Internal)
}

/// The text in `column`, parsed into the type it holds.
pub(crate) fn parsed<T: FromStr>(row: &Row<'_>, column: usize) -> Result<T, Error> {
    parse(text(row, column)?)
}

/// The text or null in `column`, parsed into the type it holds when present.
pub(crate) fn parsed_optional<T: FromStr>(
    row: &Row<'_>,
    column: usize,
) -> Result<Option<T>, Error> {
    row.get_ref(column)?
        .as_str_or_null()
        .map_err(rusqlite::Error::from)?
        .map(parse)
        .transpose()
}

/// The text in `column`.
pub(crate) fn text<'row>(row: &'row Row<'_>, column: usize) -> Result<&'row str, Error> {
    row.get_ref(column)?.as_str().map_err(|_| Error::Internal)
}

/// A stored path, which is absolute and canonical when written.
pub(crate) fn path(bytes: Vec<u8>) -> Result<AbsolutePath, Error> {
    AbsolutePath::from_canonical(OsString::from_vec(bytes).into()).map_err(|_| Error::Internal)
}

/// The stored texts of `values` as an SQL list, in their order: `'queued','dispatching'`. A
/// statement holds the list as literal text, so SQLite can match a partial index on it.
pub(crate) fn listed<T: Display>(values: &[T]) -> String {
    values
        .iter()
        .map(|value| format!("'{value}'"))
        .collect::<Vec<_>>()
        .join(",")
}
