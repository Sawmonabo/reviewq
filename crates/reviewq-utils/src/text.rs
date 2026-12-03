//! Text cut to fit, where text may be cut inside a line, bounded one-line values, and sentences.

use unicode_segmentation::GraphemeCursor;

/// Where text held whole may be cut at or before byte `at`: the last extended grapheme cluster
/// boundary at or before it (UAX #29), so a cut never splits what a person sees as one
/// character. A position inside a code point first moves back to that code point's start. The
/// start of `held` counts as a boundary, so nothing before `held` is read; when it is the only
/// boundary at or before `at`, one character is longer than the span up to `at`, and the cut
/// falls at the last code point boundary instead, never inside a code point.
pub fn boundary_at_or_before(held: &str, at: usize) -> usize {
    let at = held.floor_char_boundary(at);
    let mut cursor = GraphemeCursor::new(at, held.len(), true);
    let boundary = match cursor.is_boundary(held, 0) {
        Ok(true) => Some(at),
        Ok(false) => cursor.prev_boundary(held, 0).ok().flatten(),
        Err(_) => None,
    };
    match boundary {
        Some(boundary) if boundary > 0 || at == 0 => boundary,
        _ => at,
    }
}

/// `text` cut to at most `limit` bytes at a character boundary, ending in "…" when cut and
/// `limit` leaves room for it.
pub fn clip(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let mark = '…'.len_utf8();
        let room = limit >= mark;
        text.truncate(text.floor_char_boundary(if room { limit - mark } else { limit }));
        if room {
            text.push('…');
        }
    }
    text
}

/// Whether `value` is not empty, holds at most `max_bytes` bytes and no control character.
pub fn bounded_line(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

/// `text` with any full stops at its end removed and one added. The first letter is kept as
/// it is, because a text may begin with a program's file name.
pub fn with_full_stop(text: &str) -> String {
    format!("{}.", text.trim_end_matches('.'))
}
