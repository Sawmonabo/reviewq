//! Transcript text read as the browser read it: JSON as `JSON.parse` accepts it, the
//! whitespace `String.prototype.trim` removes, and lengths and cuts in UTF-16 units.

use std::borrow::Cow;

use struson::reader::{JsonReader, JsonStreamReader, ReaderError, ReaderSettings};

/// Reads `text` as one JSON value through `visit`, which reads exactly that value; `None` when
/// `JSON.parse` would refuse the text. Nesting has no limit, a number is never converted, and a
/// lone surrogate escape reads as U+FFFD, the character the browser draws for it.
pub(super) fn read<T>(
    text: &str,
    visit: impl FnOnce(&mut JsonStreamReader<&[u8]>) -> Result<T, ReaderError>,
) -> Option<T> {
    let text = mend_surrogates(text);
    let mut reader = JsonStreamReader::new_custom(
        text.as_bytes(),
        ReaderSettings {
            track_path: false,
            max_nesting_depth: None,
            restrict_number_values: false,
            ..ReaderSettings::default()
        },
    );
    let value = visit(&mut reader).ok()?;
    reader.consume_trailing_whitespace().ok()?;
    Some(value)
}

/// `text` without the whitespace `String.prototype.trim` removes from both ends.
pub(super) fn js_trim(text: &str) -> &str {
    text.trim_matches(js_space)
}

/// `text` without the whitespace `String.prototype.trimStart` removes.
pub(super) fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(js_space)
}

/// The first `limit` UTF-16 units of `text`, as `slice(0, limit)` keeps them. A pair the cut
/// splits leaves its first half, which the browser draws as U+FFFD.
pub(super) fn cut_utf16(text: &str, limit: usize) -> String {
    let mut units = 0;
    for (offset, character) in text.char_indices() {
        let width = character.len_utf16();
        if units + width > limit {
            let mut cut = text[..offset].to_owned();
            if units < limit {
                cut.push(char::REPLACEMENT_CHARACTER);
            }
            return cut;
        }
        units += width;
    }
    text.to_owned()
}

/// Whether `text` is longer than `limit` UTF-16 units, as `length > limit` tests it.
pub(super) fn longer_than_utf16(text: &str, limit: usize) -> bool {
    text.len() > limit && text.encode_utf16().count() > limit
}

/// `String.prototype.trim`'s whitespace: the JavaScript white space and line terminators.
fn js_space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{D}'
            | ' '
            | '\u{A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// `text` with each `\u` escape of a surrogate that is not half of an escaped pair written as
/// `�`. Both are one UTF-16 unit. Borrowed when there is none.
fn mend_surrogates(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut mended = Cow::Borrowed(text);
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        let Some(unit) = escaped_unit(bytes, index) else {
            index += 2;
            continue;
        };
        if (0xD800..0xDC00).contains(&unit)
            && escaped_unit(bytes, index + 6).is_some_and(|low| (0xDC00..0xE000).contains(&low))
        {
            index += 12;
            continue;
        }
        if (0xD800..0xE000).contains(&unit) {
            mended.to_mut().replace_range(index + 2..index + 6, "FFFD");
        }
        index += 6;
    }
    mended
}

/// The UTF-16 unit of the `\uXXXX` escape starting at `at`, if one starts there.
fn escaped_unit(bytes: &[u8], at: usize) -> Option<u16> {
    let escape = bytes.get(at..at + 6)?;
    if !escape.starts_with(b"\\u") {
        return None;
    }
    let digits = std::str::from_utf8(&escape[2..]).ok()?;
    if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(digits, 16).ok()
}
