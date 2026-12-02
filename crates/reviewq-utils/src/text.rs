//! Text cut to fit, bounded one-line values, and sentences.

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
