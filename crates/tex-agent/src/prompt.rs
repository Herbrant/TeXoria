//! What TeXoria tells the agent: the context of a session, and the requests
//! behind its buttons.

use std::path::Path;

use tex_log::{Diagnostic, Severity};

use crate::mcp::SERVER_NAME;

/// At most this many problems are listed in a request.
const MAX_PROBLEMS: usize = 40;
/// At most this many characters of an earlier conversation are sent again,
/// and of each of its messages.
const MAX_HISTORY: usize = 40_000;
const MAX_SAID: usize = 8_000;

/// Ways to rewrite a passage, offered in the editor's context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rewrite {
    Improve,
    Shorten,
    Formal,
    Grammar,
    /// The user's own instruction.
    Custom(String),
}

impl Rewrite {
    pub const PRESETS: [Rewrite; 4] = [
        Rewrite::Improve,
        Rewrite::Shorten,
        Rewrite::Formal,
        Rewrite::Grammar,
    ];

    pub fn label(&self) -> &str {
        match self {
            Rewrite::Improve => "Improve Writing",
            Rewrite::Shorten => "Make Shorter",
            Rewrite::Formal => "Make More Formal",
            Rewrite::Grammar => "Fix Grammar and Spelling",
            Rewrite::Custom(_) => "Edit with Instructions",
        }
    }

    fn instruction(&self) -> &str {
        match self {
            Rewrite::Improve => {
                "Rewrite it to read better: clearer, with a better flow, without changing \
                 what it says."
            }
            Rewrite::Shorten => "Make it more concise, keeping everything important it says.",
            Rewrite::Formal => {
                "Make its tone more formal, as in a scientific publication, without \
                 changing what it says."
            }
            Rewrite::Grammar => {
                "Fix its grammar, spelling and punctuation only; change nothing else."
            }
            Rewrite::Custom(text) => text,
        }
    }
}

/// The first message of a session: where the agent is and how to work here.
pub fn preamble(root: &Path, dir: &Path) -> String {
    let root = root.strip_prefix(dir).unwrap_or(root);
    format!(
        "You are working in TeXoria, a LaTeX editor, on the project in `{dir}`, whose root \
         file is `{root}`. The user writes the document; help them with it.\n\
         - Edit the source files in place; the user reviews your changes and can undo them.\n\
         - To build the document and get its errors and warnings, use the `build` tool \
         of the `{SERVER_NAME}` MCP server, not latexmk or another engine: TeXoria shows \
         the result in its preview. Its `pdf_page` tool shows you a page of the PDF, to \
         check the layout; `bib_search` finds the keys to cite.\n\
         - Build files are in `.texoria/`: never edit them.\n\
         - Keep the document's language, style and LaTeX conventions.",
        dir = dir.display(),
        root = root.display(),
    )
}

/// A part of an earlier conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said<'a> {
    User(&'a str),
    Agent(&'a str),
    /// A tool the agent used, by its title.
    Tool(&'a str),
}

/// The conversation a new session continues (the user went back to an earlier
/// message): its most recent part, as the first session saw it.
pub fn history(said: &[Said]) -> Option<String> {
    let mut parts: Vec<String> = said
        .iter()
        .filter_map(|s| {
            let (who, text) = match s {
                Said::User(t) => ("User", t),
                Said::Agent(t) => ("You", t),
                Said::Tool(t) => ("You used a tool", t),
            };
            let text = text.trim();
            (!text.is_empty()).then(|| format!("{who}: {}", cut(text, MAX_SAID)))
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut total = 0;
    let mut keep = parts.len();
    while keep > 0 && total + parts[keep - 1].len() <= MAX_HISTORY {
        keep -= 1;
        total += parts[keep].len();
    }
    // The last message is kept whatever its length (it is cut already).
    let keep = keep.min(parts.len() - 1);
    let mut kept = parts.split_off(keep);
    if keep > 0 {
        kept.insert(0, "(Earlier messages are left out.)".to_string());
    }
    Some(format!(
        "This chat continues an earlier conversation with you, of which the user took back \
         the later messages. The files are as they are now on disk, not as the conversation \
         may suggest: read them again before editing. The conversation so far:\n\n{}",
        kept.join("\n\n")
    ))
}

/// At most `max` bytes of `text`, cut at a character boundary.
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Ask to fix the errors of the last build.
pub fn fix_errors(dir: &Path, diagnostics: &[Diagnostic]) -> String {
    let errors: Vec<&Diagnostic> = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    let listed = if errors.is_empty() {
        diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .collect()
    } else {
        errors
    };
    let what = if listed.iter().any(|d| d.severity == Severity::Error) {
        "fails to build"
    } else {
        "builds with warnings"
    };
    format!(
        "The document {what}. Fix the problems below with the smallest changes to the \
         sources, without changing the document's content or style. Then build it again \
         with the `build` tool to check that they are gone.\n\n{}",
        format_diagnostics(dir, &listed.into_iter().cloned().collect::<Vec<_>>())
    )
}

/// Ask to rewrite lines `first..=last` (1-based) of `file`.
pub fn rewrite(file: &Path, first: u32, last: u32, text: &str, how: &Rewrite) -> String {
    let lines = if first == last {
        format!("line {first}")
    } else {
        format!("lines {first}–{last}")
    };
    format!(
        "{intro} of `{file}`:\n\n{block}\n\n{instruction}\n\nEdit the file in place, \
         replacing only this passage. Keep its LaTeX commands, labels, citations, references \
         and math intact, and keep it in the language it is written in. Do not change anything \
         else.",
        intro = format_args!("This passage is at {lines}"),
        file = file.display(),
        block = fenced(text),
        instruction = how.instruction(),
    )
}

/// The selection attached to a chat message.
pub fn selection(file: &Path, first: u32, last: u32, text: &str) -> String {
    let lines = if first == last {
        format!("line {first}")
    } else {
        format!("lines {first}–{last}")
    };
    format!(
        "Selected in `{}`, {lines}:\n\n{}",
        file.display(),
        fenced(text)
    )
}

/// Problems as `file:line: error: message` lines, paths relative to `dir`.
pub fn format_diagnostics(dir: &Path, diagnostics: &[Diagnostic]) -> String {
    if diagnostics.is_empty() {
        return "No errors or warnings.".to_string();
    }
    let mut out: Vec<String> = diagnostics
        .iter()
        .take(MAX_PROBLEMS)
        .map(|d| {
            let severity = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info => "info",
            };
            let place = match (&d.file, d.line) {
                (Some(f), Some(l)) => {
                    format!("{}:{l}: ", f.strip_prefix(dir).unwrap_or(f).display())
                }
                (Some(f), None) => format!("{}: ", f.strip_prefix(dir).unwrap_or(f).display()),
                _ => String::new(),
            };
            format!("{place}{severity}: {}", d.message)
        })
        .collect();
    if diagnostics.len() > MAX_PROBLEMS {
        out.push(format!("… and {} more.", diagnostics.len() - MAX_PROBLEMS));
    }
    out.join("\n")
}

/// `text` in a fence longer than any backtick run inside it.
fn fenced(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}latex\n{}\n{fence}", text.trim_end_matches('\n'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn diag(severity: Severity, file: PathBuf, line: u32, message: &str) -> Diagnostic {
        Diagnostic {
            severity,
            file: Some(file),
            line: Some(line),
            message: message.into(),
        }
    }

    #[test]
    fn fix_errors_lists_errors_relative_to_the_project() {
        // Joined like the app's paths, so that the separators are the
        // platform's (`strip_prefix` keeps those of the original).
        let dir = Path::new("/p");
        let ds = [
            diag(
                Severity::Warning,
                dir.join("main.tex"),
                3,
                "Reference `x' undefined",
            ),
            diag(
                Severity::Error,
                dir.join("ch").join("a.tex"),
                12,
                "Undefined control sequence",
            ),
        ];
        let p = fix_errors(dir, &ds);
        assert!(p.starts_with("The document fails to build."));
        let a = Path::new("ch").join("a.tex");
        assert!(p.contains(&format!(
            "{}:12: error: Undefined control sequence",
            a.display()
        )));
        assert!(
            !p.contains("undefined\n"),
            "warnings are left out when there are errors"
        );

        let p = fix_errors(dir, &ds[..1]);
        assert!(p.starts_with("The document builds with warnings."));
        assert!(p.contains("main.tex:3: warning:"));
    }

    #[test]
    fn rewrite_quotes_the_passage() {
        let p = rewrite(
            Path::new("main.tex"),
            4,
            6,
            "Code: ```x```\n",
            &Rewrite::Custom("Translate it into Italian.".into()),
        );
        assert!(p.contains("lines 4–6 of `main.tex`"));
        assert!(p.contains("````latex\nCode: ```x```\n````"));
        assert!(p.contains("Translate it into Italian."));
        assert!(rewrite(Path::new("a.tex"), 2, 2, "x", &Rewrite::Shorten).contains("line 2 of"));
    }

    #[test]
    fn long_lists_of_problems_are_cut() {
        let dir = Path::new("/p");
        let many: Vec<Diagnostic> = (0..MAX_PROBLEMS as u32 + 5)
            .map(|i| diag(Severity::Warning, dir.join("a.tex"), i, "Overfull"))
            .collect();
        let text = format_diagnostics(dir, &many);
        assert_eq!(text.lines().count(), MAX_PROBLEMS + 1);
        assert!(text.ends_with("\n… and 5 more."));
        assert!(!format_diagnostics(dir, &many[..MAX_PROBLEMS]).contains("more"));
        assert_eq!(format_diagnostics(dir, &[]), "No errors or warnings.");
    }

    #[test]
    fn problems_without_a_place() {
        let dir = Path::new("/p");
        let ds = [
            Diagnostic {
                severity: Severity::Info,
                file: Some(dir.join("main.tex")),
                line: None,
                message: "Writing index".into(),
            },
            Diagnostic {
                severity: Severity::Error,
                file: None,
                line: Some(3),
                message: "Emergency stop".into(),
            },
            // Outside the project: the path stays whole.
            diag(
                Severity::Warning,
                PathBuf::from("/elsewhere/x.sty"),
                1,
                "Old",
            ),
        ];
        let text = format_diagnostics(dir, &ds);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "main.tex: info: Writing index");
        assert_eq!(lines[1], "error: Emergency stop");
        assert_eq!(
            lines[2],
            format!(
                "{}:1: warning: Old",
                Path::new("/elsewhere/x.sty").display()
            )
        );
    }

    #[test]
    fn rewrites_and_selections_name_their_lines() {
        for how in Rewrite::PRESETS {
            let p = rewrite(Path::new("a.tex"), 1, 1, "x", &how);
            assert!(p.contains(how.instruction()));
            assert!(!how.label().is_empty());
        }
        assert_eq!(
            Rewrite::Custom("x".into()).label(),
            "Edit with Instructions"
        );
        let s = selection(Path::new("a.tex"), 3, 3, "one\n");
        assert_eq!(s, "Selected in `a.tex`, line 3:\n\n```latex\none\n```");
        assert!(selection(Path::new("a.tex"), 3, 5, "x").contains("lines 3–5:"));
    }

    proptest::proptest! {
        #[test]
        fn fences_are_longer_than_any_backtick_run(text in "[`a\n]{0,40}") {
            let fenced = fenced(&text);
            let fence = fenced.split("latex\n").next().unwrap();
            let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            proptest::prop_assert!(fence.len() > longest.max(2));
            proptest::prop_assert!(fence.chars().all(|c| c == '`'));
            let fence_line = format!("\n{fence}");
            proptest::prop_assert!(fenced.ends_with(&fence_line));
            // The text inside is whole, but for its last line breaks.
            let inner = &fenced[fence.len() + 6..fenced.len() - fence.len() - 1];
            proptest::prop_assert_eq!(inner, text.trim_end_matches('\n'));
        }
    }

    #[test]
    fn history_keeps_the_most_recent_messages() {
        assert_eq!(history(&[]), None);
        assert_eq!(history(&[Said::Agent("  ")]), None);
        let h = history(&[
            Said::User("Fix the intro"),
            Said::Tool("Edit main.tex"),
            Said::Agent("Done."),
        ])
        .unwrap();
        assert!(h.ends_with("User: Fix the intro\n\nYou used a tool: Edit main.tex\n\nYou: Done."));
        assert!(!h.contains("left out"));

        let long = "é".repeat(MAX_SAID);
        let many: Vec<Said> = std::iter::repeat_n(Said::User(&long), 10).collect();
        let h = history(&many).unwrap();
        assert!(h.contains("(Earlier messages are left out.)"));
        assert!(h.len() < MAX_HISTORY + 1000);
        assert!(h.ends_with("é…"));
        // One huge message is still sent, cut.
        assert!(history(&[Said::User(&long)]).unwrap().ends_with('…'));
    }

    #[test]
    fn preamble_names_the_root_file() {
        let p = preamble(Path::new("/p/thesis.tex"), Path::new("/p"));
        assert!(p.contains("root file is `thesis.tex`"));
        assert!(p.contains("`build` tool"));
    }
}
