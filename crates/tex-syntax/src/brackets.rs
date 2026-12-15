//! The bracket matching the one next to the cursor, for the editor's highlight.
//!
//! Like Vim's `%`, only brackets of the same kind count (a half-open interval `[0,1)` leaves
//! the braces around it alone). Escaped brackets (`\{`) are not brackets, a bracket of the code
//! skips comments, and one in a comment is matched in that comment only (commented-out code).
//! Verbatim text (`\verb`, `verbatim`) is read as code. Offsets are bytes.

use std::ops::Range;

/// How far from a bracket its match is looked for, in bytes, each way: past it, nothing is
/// highlighted, so that a huge file does not slow every cursor move down.
pub const MAX_SCAN: usize = 256 * 1024;

/// The bracket next to `cursor` (the one after it first, then the one before) and the bracket
/// matching it, as one-byte ranges, in this order. `None` if neither has a match.
pub fn matching_pair(text: &str, cursor: usize) -> Option<(Range<usize>, Range<usize>)> {
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let after = (cursor < text.len()).then_some(cursor);
    [after, cursor.checked_sub(1)]
        .into_iter()
        .flatten()
        .find_map(|at| matching(text.as_bytes(), at).map(|m| (at..at + 1, m..m + 1)))
}

/// The bracket matching the one at `at`, if `at` is an unescaped bracket that has one.
fn matching(b: &[u8], at: usize) -> Option<usize> {
    let (open, close, forward) = match b[at] {
        b'{' => (b'{', b'}', true),
        b'[' => (b'[', b']', true),
        b'(' => (b'(', b')', true),
        b'}' => (b'{', b'}', false),
        b']' => (b'[', b']', false),
        b')' => (b'(', b')', false),
        _ => return None,
    };
    if escaped(b, at) {
        return None;
    }
    let start = line_start(b, at);
    let code = code_end(b, start, line_end(b, at));
    let upper = (at + 1 + MAX_SCAN).min(b.len());
    let lower = at.saturating_sub(MAX_SCAN);
    if at > code {
        // In a comment: within it.
        return if forward {
            forward_scan(b, at + 1, upper.min(line_end(b, at)), open, close, false)
        } else {
            backward_in(b, (code + 1).max(lower)..at, open, close, &mut 1)
        };
    }
    if forward {
        forward_scan(b, at + 1, upper, open, close, true)
    } else {
        backward_code(b, at, lower, open, close)
    }
}

/// The `close` balancing an `open` before `from`, up to `end`, skipping `%` comments if
/// `comments`.
fn forward_scan(
    b: &[u8],
    from: usize,
    end: usize,
    open: u8,
    close: u8,
    comments: bool,
) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = from;
    while i < end {
        match b[i] {
            b'\\' => i += 1,
            b'%' if comments => {
                while i < end && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The `open` balancing the `close` at `at` (which is code), from `lower` on, line by line,
/// leaving out the comments.
fn backward_code(b: &[u8], at: usize, lower: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1usize;
    let mut start = line_start(b, at);
    // Up to `at`, its line is code.
    let mut end = at;
    loop {
        if let Some(p) = backward_in(b, start.max(lower)..end, open, close, &mut depth) {
            return Some(p);
        }
        if start == 0 || start <= lower {
            return None;
        }
        let newline = start - 1;
        start = line_start(b, newline);
        end = code_end(b, start, newline);
    }
}

/// The `open` that brings `depth` to zero in `range`, read backwards; `depth` keeps the count
/// for the next range.
fn backward_in(
    b: &[u8],
    range: Range<usize>,
    open: u8,
    close: u8,
    depth: &mut usize,
) -> Option<usize> {
    for p in range.rev() {
        let c = b[p];
        if (c != open && c != close) || escaped(b, p) {
            continue;
        }
        if c == close {
            *depth += 1;
        } else {
            *depth -= 1;
            if *depth == 0 {
                return Some(p);
            }
        }
    }
    None
}

/// Whether the byte at `i` follows an odd number of backslashes (`\{`, but not `\\{`).
fn escaped(b: &[u8], i: usize) -> bool {
    b[..i].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 1
}

fn line_start(b: &[u8], i: usize) -> usize {
    b[..i]
        .iter()
        .rposition(|&c| c == b'\n')
        .map_or(0, |p| p + 1)
}

/// The end of the line of `i`: its newline, or the end of the text.
fn line_end(b: &[u8], i: usize) -> usize {
    b[i..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |p| i + p)
}

/// Where the code of the line `start..end` ends: its comment's `%`, or `end`.
fn code_end(b: &[u8], start: usize, end: usize) -> usize {
    let mut i = start;
    while i < end {
        match b[i] {
            b'\\' => i += 1,
            b'%' => return i,
            _ => {}
        }
        i += 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use test_support::at;

    use super::*;

    /// The brackets highlighted for the `|` cursor of `marked`, as the text they cover.
    fn pair(marked: &str) -> Option<(usize, usize)> {
        let (text, cursor) = at(marked);
        matching_pair(&text, cursor).map(|(near, far)| (near.start, far.start))
    }

    #[test]
    fn matches_the_bracket_after_the_cursor_then_the_one_before() {
        assert_eq!(pair(r"\textbf|{bold}"), Some((7, 12)));
        assert_eq!(pair(r"\textbf{bold}|"), Some((12, 7)));
        assert_eq!(pair(r"\frac{a}|{b}"), Some((8, 10)), "after wins");
        assert_eq!(pair(r"\frac{a|}{b}"), Some((7, 5)));
        assert_eq!(pair(r"te|xt"), None);
        assert_eq!(pair(r"|"), None);
    }

    #[test]
    fn nests_and_spans_lines() {
        let text = "\\section{A {nested} title\n}";
        assert_eq!(pair(&text.replacen('{', "|{", 1)), Some((8, 26)));
        assert_eq!(pair(&format!("{text}|")), Some((26, 8)));
        assert_eq!(pair("\\item[|[x]]"), Some((6, 8)));
        assert_eq!(pair("f|(g(x))"), Some((1, 6)));
    }

    #[test]
    fn counts_one_kind_only() {
        // A half-open interval inside braces.
        assert_eq!(pair(r"\text|{in $[0,1)$}"), Some((5, 16)));
        assert_eq!(pair(r"$|[0,1)$"), None);
        assert_eq!(pair(r"$[0,1|)$"), None);
    }

    #[test]
    fn escaped_brackets_are_not_brackets() {
        assert_eq!(pair(r"\|{x\}"), None);
        assert_eq!(pair(r"|{\{x\}}"), Some((0, 6)));
        assert_eq!(pair(r"{\}|}"), Some((3, 0)));
        // A line break, then a group.
        assert_eq!(pair(r"\\|{x}"), Some((2, 4)));
    }

    #[test]
    fn code_skips_comments() {
        assert_eq!(pair("|{a % }\n}"), Some((0, 7)));
        assert_eq!(pair("{ % {\n|}"), Some((6, 0)));
        assert_eq!(pair("{ % {\n}|"), Some((6, 0)));
        // `\%` is a percent sign, not a comment.
        assert_eq!(pair(r"|{50\%}"), Some((0, 5)));
        assert_eq!(pair("{50\\%\n|}"), Some((6, 0)));
    }

    #[test]
    fn comments_match_within_themselves() {
        assert_eq!(pair("{ % \\emph|{old}\n}"), Some((9, 13)));
        assert_eq!(pair("{ % \\emph{old}|\n}"), Some((13, 9)));
        assert_eq!(pair("% |{\n}"), None);
        assert_eq!(pair("{\n% |}"), None);
    }

    #[test]
    fn handles_text_beyond_ascii() {
        assert_eq!(pair("|{é}"), Some((0, 3)));
        assert_eq!(pair("{é}|"), Some((3, 0)));
        // Inside a character: nothing.
        assert_eq!(matching_pair("é{}", 1), None);
        assert_eq!(matching_pair("{}", 3), None);
    }

    #[test]
    fn looks_no_further_than_the_limit() {
        let near = format!("{{{}}}", "x\n".repeat(1000));
        assert_eq!(
            matching_pair(&near, 0),
            Some((0..1, near.len() - 1..near.len()))
        );
        let far = format!("{{{}}}", "x".repeat(MAX_SCAN));
        assert_eq!(matching_pair(&far, 0), None);
        assert_eq!(matching_pair(&far, far.len()), None);
        let edge = format!("{{{}}}", "x".repeat(MAX_SCAN - 1));
        assert!(matching_pair(&edge, 0).is_some());
        assert!(matching_pair(&edge, edge.len()).is_some());
    }

    proptest! {
        #[test]
        fn pairs_are_symmetric(text in "[{}\\[\\]()\\\\% \nxé]{0,40}", cursor in 0usize..48) {
            if let Some((near, far)) = matching_pair(&text, cursor) {
                prop_assert!(text.is_char_boundary(far.start) && text.is_char_boundary(far.end));
                prop_assert_eq!(matching(text.as_bytes(), far.start), Some(near.start));
                prop_assert_ne!(near.start, far.start);
            }
        }
    }
}
