//! Jira's wiki markup to Markdown, for ticket descriptions and comments written in either.
//!
//! The rules are those of Jira's v2 text: headings, `*` and `#` lists, `||` table headers,
//! `[text|https://…]` links, `{{monospace}}`, and `{code}` and `{noformat}` blocks. Markdown
//! code in the text is left as written. A line starts at the start of the text being rewritten
//! and after each `\n`, `\r`, U+2028 and U+2029.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use reviewq_core::markdown::code_ranges;

/// Wiki markup found anywhere in a line: a code or noformat macro, monospace, or a link
/// with an address.
static INLINE_MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{(?:code|noformat)(?:[^0-9A-Za-z_]|\z)|\{\{|\[[^\]\n]+\|https?:")
        .expect("the inline markup pattern is valid")
});
/// The markup that shows a text is wiki, so its `#` lines are numbered lists: monospace or a
/// link with an address.
static INLINE_WIKI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{[^}\r\n]+\}\}|\[[^\]\n]+\|https?:").expect("the wiki marker pattern is valid")
});
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[([^|\]\r\n]+)\|(https?:[^\]\r\n]+)\]").expect("the link pattern is valid")
});
static MONOSPACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^}\r\n]+)\}\}").expect("the monospace pattern is valid"));

/// One cut of the text: Markdown code kept as written, or a wiki macro and its fence.
struct Cut {
    range: Range<usize>,
    fence: Option<String>,
}

/// `source` with its wiki markup written as Markdown, or `source` itself when it holds none.
pub(super) fn to_markdown(source: &str) -> Cow<'_, str> {
    if !line_starts(source).any(|start| starts_markup(&source[start..]))
        && !INLINE_MARKUP.is_match(source)
    {
        return Cow::Borrowed(source);
    }
    let mut cuts = code_ranges(source)
        .into_iter()
        .map(|range| Cut { range, fence: None })
        .collect::<Vec<_>>();
    cuts.extend(code_macros(source));
    cuts.sort_by_key(|cut| cut.range.start);
    // Pieces alternate: prose, then a cut, ending with prose.
    let mut pieces = Vec::with_capacity(cuts.len() * 2 + 1);
    let mut fenced = false;
    let mut position = 0;
    for cut in &cuts {
        if cut.range.start < position {
            continue;
        }
        pieces.push(&source[position..cut.range.start]);
        pieces.push(match &cut.fence {
            Some(fence) => fence.as_str(),
            None => &source[cut.range.clone()],
        });
        fenced |= cut.fence.is_some();
        position = cut.range.end;
    }
    pieces.push(&source[position..]);
    let numbered = fenced || pieces.iter().step_by(2).any(|prose| marks_wiki(prose));
    let mut converted = String::with_capacity(source.len());
    for (index, piece) in pieces.into_iter().enumerate() {
        if index % 2 == 0 {
            converted.push_str(&rewrite_prose(piece, numbered));
        } else {
            converted.push_str(piece);
        }
    }
    Cow::Owned(converted)
}

/// Each offset where a line of `text` starts.
fn line_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(
        text.char_indices()
            .filter(|&(_, ch)| ends_line(ch))
            .map(|(index, ch)| index + ch.len_utf8()),
    )
}

fn ends_line(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Whether a line starting `rest` opens with a heading, a list item or a table header.
fn starts_markup(rest: &str) -> bool {
    heading(rest).is_some() || list_item(rest).is_some() || rest.starts_with("||")
}

/// Whether a piece of prose shows the text is wiki: a heading or table header line, or
/// monospace or a link with an address.
fn marks_wiki(prose: &str) -> bool {
    line_starts(prose)
        .any(|start| heading(&prose[start..]).is_some() || prose[start..].starts_with("||"))
        || INLINE_WIKI.is_match(prose)
}

/// `h1.` to `h6.` and spaces or tabs at the start of `rest`: the level and the length.
fn heading(rest: &str) -> Option<(usize, usize)> {
    let bytes = rest.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'h' || !(b'1'..=b'6').contains(&bytes[1]) || bytes[2] != b'.'
    {
        return None;
    }
    let blanks = blank_run(&rest[3..]);
    (blanks > 0).then(|| (usize::from(bytes[1] - b'0'), 3 + blanks))
}

/// A run of `*` and `#` and then spaces or tabs at the start of `rest`: the run and the
/// length.
fn list_item(rest: &str) -> Option<(&str, usize)> {
    let marks = rest.len() - rest.trim_start_matches(['*', '#']).len();
    if marks == 0 {
        return None;
    }
    let blanks = blank_run(&rest[marks..]);
    (blanks > 0).then(|| (&rest[..marks], marks + blanks))
}

fn blank_run(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

/// Every `{code}` and `{noformat}` block with its closer, found left to right; a block whose
/// opener has no closer after it is passed over from the next character on.
fn code_macros(source: &str) -> Vec<Cut> {
    let last_closer = |name: &str| source.rfind(&format!("{{{name}}}"));
    let closers = [
        ("code", last_closer("code")),
        ("noformat", last_closer("noformat")),
    ];
    let mut cuts = Vec::new();
    let mut stop = None;
    let mut position = 0;
    while let Some(found) = source[position..].find('{') {
        let open = position + found;
        position = open + 1;
        let Some((name, options, body_start)) = macro_opener(source, open, &mut stop) else {
            continue;
        };
        let closer = format!("{{{name}}}");
        let has_closer = closers
            .iter()
            .any(|(known, last)| *known == name && last.is_some_and(|last| last >= body_start));
        let Some(found) = has_closer
            .then(|| source[body_start..].find(&closer))
            .flatten()
        else {
            continue;
        };
        let end = body_start + found + closer.len();
        cuts.push(Cut {
            range: open..end,
            fence: Some(fence(&source[body_start..body_start + found], options)),
        });
        position = end;
    }
    cuts
}

/// The macro opening at `open`: its name, its options and where its body starts. `stop` keeps
/// the last options end found, so openers read left to right scan the text once.
fn macro_opener<'a>(
    source: &'a str,
    open: usize,
    stop: &mut Option<Option<usize>>,
) -> Option<(&'static str, Option<&'a str>, usize)> {
    let rest = &source[open + 1..];
    let name = ["code", "noformat"]
        .into_iter()
        .find(|name| rest.starts_with(name))?;
    let after = open + 1 + name.len();
    match source[after..].chars().next()? {
        '}' => Some((name, None, after + 1)),
        ':' => {
            let start = after + 1;
            let end = options_end(source, start, stop)?;
            (source.as_bytes()[end] == b'}').then(|| (name, Some(&source[start..end]), end + 1))
        }
        _ => None,
    }
}

/// The first `}`, `\r` or `\n` at or after `from`. A cached end before `from` is found again;
/// a cached miss holds for every later `from`.
fn options_end(source: &str, from: usize, cached: &mut Option<Option<usize>>) -> Option<usize> {
    if cached.is_none_or(|found| found.is_some_and(|end| end < from)) {
        *cached = Some(source[from..].find(['}', '\r', '\n']).map(|end| from + end));
    }
    cached.flatten()
}

/// A Markdown fence around `body`, one backtick longer than its longest run and at least three,
/// naming the language the options start with.
fn fence(body: &str, options: Option<&str>) -> String {
    let longest = body.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let marks = "`".repeat((longest + 1).max(3));
    let language = options
        .and_then(|options| options.split('|').next())
        .filter(|language| {
            !language.is_empty()
                && language
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-'))
        })
        .unwrap_or("");
    let body = body
        .strip_prefix("\r\n")
        .or_else(|| body.strip_prefix('\n'))
        .unwrap_or(body);
    let body = body
        .strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(body);
    format!("\n\n{marks}{language}\n{body}\n{marks}\n\n")
}

/// One piece of prose with each wiki rule applied over the result of the one before. `#`
/// lists become numbered lists only when `numbered`.
fn rewrite_prose(prose: &str, numbered: bool) -> String {
    let lists = rewrite_line_starts(prose, |rest| {
        let (marks, length) = list_item(rest)?;
        if !numbered && !marks.contains('*') {
            return None;
        }
        let mut item = marks[..marks.len() - 1]
            .chars()
            .map(|mark| if mark == '#' { "   " } else { "  " })
            .collect::<String>();
        item.push_str(if marks.ends_with('#') { "1. " } else { "- " });
        Some((length, item))
    });
    let headings = rewrite_line_starts(&lists, |rest| {
        let (level, length) = heading(rest)?;
        Some((length, format!("{} ", "#".repeat(level))))
    });
    let links = LINK.replace_all(&headings, |link: &Captures<'_>| {
        format!("[{}]({})", &link[1], &link[2])
    });
    let monospace = MONOSPACE.replace_all(&links, |text: &Captures<'_>| format!("`{}`", &text[1]));
    tables(&monospace)
}

/// `text` with `rule` applied at each line start: the length of the markup it found there and
/// what replaces it. Markup never holds a line end.
fn rewrite_line_starts(text: &str, rule: impl Fn(&str) -> Option<(usize, String)>) -> String {
    let mut rewritten = String::with_capacity(text.len());
    let mut copied = 0;
    for start in line_starts(text) {
        if let Some((length, replacement)) = rule(&text[start..]) {
            rewritten.push_str(&text[copied..start]);
            rewritten.push_str(&replacement);
            copied = start + length;
        }
    }
    rewritten.push_str(&text[copied..]);
    rewritten
}

/// Each `||a||b||` line as a Markdown table header and its rule. The row may run over U+2028
/// and U+2029 to the last `||` before the next `\r`, `\n` or the end that ends a line.
fn tables(text: &str) -> String {
    let mut rewritten = String::with_capacity(text.len());
    let mut copied = 0;
    // The `\r`- and `\n`-free run the last row start fell in: where it ends and its row end.
    let mut segment: Option<(usize, Option<usize>)> = None;
    for start in line_starts(text) {
        if start < copied || !text[start..].starts_with("||") {
            continue;
        }
        let last = match segment {
            Some((line_end, last)) if line_end >= start => last,
            _ => {
                let line_end = text[start..]
                    .find(['\r', '\n'])
                    .map_or(text.len(), |end| start + end);
                let last = last_row_end(text, line_end);
                segment = Some((line_end, last));
                last
            }
        };
        let Some(end) = last.filter(|end| *end >= start + 4) else {
            continue;
        };
        let cells = text[start + 2..end - 2].split("||").collect::<Vec<_>>();
        rewritten.push_str(&text[copied..start]);
        rewritten.push_str(&format!(
            "| {} |\n| {} |",
            cells.join(" | "),
            vec!["---"; cells.len()].join(" | ")
        ));
        copied = end;
    }
    rewritten.push_str(&text[copied..]);
    rewritten
}

/// The last offset up to `line_end`, within its `\r`- and `\n`-free run, that follows `||` and
/// is the end or comes before a line end.
fn last_row_end(text: &str, line_end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let closes = |end: usize| end >= 2 && bytes[end - 2] == b'|' && bytes[end - 1] == b'|';
    if closes(line_end) {
        return Some(line_end);
    }
    text[..line_end]
        .char_indices()
        .rev()
        .take_while(|&(_, ch)| ch != '\r' && ch != '\n')
        .find(|&(index, ch)| ends_line(ch) && closes(index))
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::to_markdown;

    #[test]
    fn converts_wiki_prose_and_keeps_markdown_code() {
        let source = concat!(
            "h2. Scope ✓ `a*b`\n",
            "\n",
            "    * indented code\n",
            "\n",
            "* item\n",
            "  ```\n",
            "  # fenced in item\n",
            "  ```\n",
            "## numbered {{mono}} and `` a`b `` see [docs|https://example.com/x]\n",
            "{noformat}{code}inner{noformat} then {code:java|title=X}\nint x;\n{code}\n",
            "||a||b||\r\n",
            "```\n",
            "* open fence\n",
        );
        let expected = concat!(
            "## Scope ✓ `a*b`\n",
            "\n",
            "    * indented code\n",
            "\n",
            "- item\n",
            "  ```\n",
            "  # fenced in item\n",
            "  ```\n",
            "   1. numbered `mono` and `` a`b `` see [docs](https://example.com/x)\n",
            "\n",
            "\n",
            "```\n",
            "{code}inner\n",
            "```\n",
            "\n",
            " then \n",
            "\n",
            "```java\n",
            "int x;\n",
            "```\n",
            "\n",
            "\n",
            "| a | b |\n",
            "| --- | --- |\r\n",
            "```\n",
            "* open fence\n",
        );
        assert_eq!(to_markdown(source), expected);
    }
}
