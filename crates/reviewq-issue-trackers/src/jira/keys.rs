//! The grammar of Jira's project and issue keys.

/// Whether `key` is a Jira project key: an upper-case letter, then upper-case letters, digits
/// and underscores, at most 100 bytes in all.
pub(super) fn valid_project(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 100
        && key.as_bytes()[0].is_ascii_uppercase()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Whether `key` is a ticket key Jira could issue: a project key, a dash, and a number with no
/// leading zero.
pub(super) fn valid_issue_key(key: &str) -> bool {
    let Some((prefix, number)) = split_key(key) else {
        return false;
    };
    valid_project(prefix)
        && !number.is_empty()
        && number.len() <= 19
        && !number.starts_with('0')
        && number.bytes().all(|byte| byte.is_ascii_digit())
}

/// An issue key cut at its last dash into the project key and the number.
pub(super) fn split_key(key: &str) -> Option<(&str, &str)> {
    key.rsplit_once('-')
}
