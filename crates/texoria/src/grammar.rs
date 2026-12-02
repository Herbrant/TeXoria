//! Grammar checking of the editor buffers with LanguageTool
//! (`tex_spell::grammar`): the server (found running, or started by
//! TeXoria), the checks in the background, the underlines, the corrections
//! and the hover. `Workspace` decides when a buffer is checked.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::Result;
use gpui_kit::component::input::{CodeActionProvider, EditorState};
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::*;
use lsp_types::CodeAction;
use serde_json::json;
use tex_spell::grammar::{self, Problem, Server};

mod launch;

pub use launch::Launch;

use crate::latex::HoverNote;
use crate::spell::ReplaceMisspelling;
use crate::underlines::{self, Notes};

/// Pause after the last keystroke before a buffer is checked again: a check
/// costs the server more than a spelling check.
pub const DELAY: Duration = Duration::from_millis(1500);
/// How long a server TeXoria starts may take to answer (the JVM is slow).
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// Rules that the annotated LaTeX would trip anyway.
const ALWAYS_OFF: &[&str] = &["WHITESPACE_RULE"];

/// Stop reporting a LanguageTool rule.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = texoria, no_json)]
pub struct IgnoreGrammarRule {
    pub rule: String,
}

#[derive(Clone, PartialEq)]
pub enum ServerState {
    Off,
    /// Looking for it, or waiting for the one TeXoria started.
    Connecting,
    /// With the languages it knows.
    Ready(Arc<Vec<String>>),
    Unreachable(SharedString),
}

/// The server, shared by every buffer.
pub struct Grammar {
    pub server: Option<Arc<Server>>,
    pub state: ServerState,
    /// Findings by chunk (hash of its text, language and rules), with
    /// ranges relative to the chunk.
    pub cache: Arc<Mutex<HashMap<u64, Vec<Problem>>>>,
    /// A server TeXoria started (in this window or another), stopped with the last window
    /// that uses it.
    child: Option<Arc<Started>>,
}

/// A LanguageTool server TeXoria started on `port`: stopped once no window holds it.
pub struct Started {
    port: u16,
    /// How it was started, for the messages.
    command: String,
    child: Mutex<Child>,
    /// How the process exited, once it did (it is then reaped).
    exited: Mutex<Option<std::process::ExitStatus>>,
}

impl Started {
    /// How the process failed, if it exited with an error: the server will not answer. One that
    /// exited without an error may have left the server running (a launcher that `start`s
    /// it on Windows).
    fn failed(&self) -> Option<std::process::ExitStatus> {
        let mut exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
        if exited.is_none() {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            *exited = child.try_wait().ok().flatten();
        }
        exited.filter(|status| !status.success())
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // A failed launcher left nothing to stop, and its reaped process ID may already
        // belong to another process.
        if self.failed().is_none() {
            // The program may be a script that starts Java: stop both.
            let child = self.child.get_mut().unwrap_or_else(|e| e.into_inner());
            tex_sys::process::kill_tree(child);
        }
    }
}

/// The servers TeXoria started, for the other windows to share.
static STARTED: Mutex<Vec<Weak<Started>>> = Mutex::new(Vec::new());

impl Default for Grammar {
    fn default() -> Self {
        Self {
            server: None,
            state: ServerState::Off,
            cache: Arc::default(),
            child: None,
        }
    }
}

impl Grammar {
    /// Let go of the server TeXoria started, if any: it stops unless another window uses it.
    pub fn stop(&mut self) {
        self.child = None;
        self.server = None;
        self.state = ServerState::Off;
    }

    /// Hold the server another window started on `port`, if there is one that did not fail, so
    /// that it keeps running while this window uses it.
    pub fn share(&mut self, port: u16) -> bool {
        let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
        started.retain(|s| s.strong_count() > 0);
        self.child = started
            .iter()
            .filter_map(Weak::upgrade)
            .find(|s| s.port == port && s.failed().is_none());
        self.child.is_some()
    }

    /// Start LanguageTool's server on `port`, if it is installed (or take the one another
    /// window started there, still on its way).
    pub fn spawn(&mut self, port: u16) -> Result<(), String> {
        if self.share(port) {
            return Ok(());
        }
        self.spawn_program(&installed()?, port)
    }

    fn spawn_program(&mut self, launch: &Launch, port: u16) -> Result<(), String> {
        let command = launch.command();
        let mut cmd = Command::new(&launch.program);
        if let Some(dir) = &launch.dir {
            cmd.current_dir(dir);
        }
        cmd.args(&launch.args)
            .args(["--port", &port.to_string()])
            .env("PATH", tex_agent::search_path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // A group of its own, so that `stop` ends Java with the script. It is then out of a
        // terminal's foreground group: if TeXoria dies without `stop` (Ctrl-C, a crash), the
        // server stays, and the next start finds it listening and uses it.
        tex_sys::process::own_group(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| format!("Cannot start {command}: {e}"))?;
        log::info!("started `{command}` on port {port}");
        let started = Arc::new(Started {
            port,
            command,
            child: Mutex::new(child),
            exited: Mutex::new(None),
        });
        STARTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&started));
        self.child = Some(started);
        Ok(())
    }

    pub fn started_server(&self) -> bool {
        self.child.is_some()
    }

    /// The server this window started or shares, to wait for.
    pub fn started(&self) -> Option<Arc<Started>> {
        self.child.clone()
    }
}

/// How to start the LanguageTool installed on this machine: a program on the path, or, on
/// Windows, Chocolatey's jar.
pub fn installed() -> Result<Launch, String> {
    let var = |k: &str| std::env::var_os(k);
    let jar_dirs = if cfg!(windows) {
        launch::chocolatey_dirs(&var)
    } else {
        Vec::new()
    };
    Launch::find(tex_agent::find_program, &var, &jar_dirs)
}

impl Drop for Grammar {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Wait until the server at `server` answers, up to [`START_TIMEOUT`], or until `started`,
/// the process meant to serve it, fails.
pub fn wait_for(server: &Server, started: Option<&Started>) -> Result<Vec<String>, String> {
    let deadline = std::time::Instant::now() + START_TIMEOUT;
    loop {
        match server.languages() {
            Ok(l) => return Ok(l),
            Err(e) => {
                if let Some((started, status)) = started.and_then(|s| Some((s, s.failed()?))) {
                    // It may have failed because a server just came up there: ask once more.
                    return server.languages().map_err(|_| {
                        format!("`{}` stopped before answering ({status})", started.command)
                    });
                }
                if std::time::Instant::now() >= deadline {
                    return Err(format!("{e:#}"));
                }
                std::thread::sleep(Duration::from_millis(500))
            }
        }
    }
}

/// Check `text` in `language` without the rules in `disabled`, chunk by
/// chunk, asking the server only for chunks not in `cache`.
pub fn check(
    server: &Server,
    cache: &Mutex<HashMap<u64, Vec<Problem>>>,
    text: &str,
    language: &str,
    disabled: &[String],
) -> Result<Vec<Problem>> {
    let Some(tree) = tex_syntax::parse(text, None) else {
        return Ok(Vec::new());
    };
    let mut rules: Vec<String> = ALWAYS_OFF.iter().map(|r| r.to_string()).collect();
    rules.extend(disabled.iter().cloned());
    let mut out = Vec::new();
    for chunk in grammar::chunks(text, grammar::annotate(&tree, text)) {
        let start = chunk.first().map_or(0, |p| p.range.start);
        let end = chunk.last().map_or(start, |p| p.range.end);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&text[start..end], language, &rules).hash(&mut h);
        let key = h.finish();
        let cached = cache.lock().unwrap().get(&key).cloned();
        let found = match cached {
            Some(found) => found,
            None => {
                let found = relative(server.check(text, &chunk, language, &rules)?, start..end);
                let mut cache = cache.lock().unwrap();
                if cache.len() >= CACHE_CHUNKS {
                    // Old chunks are mostly text that has been edited since.
                    cache.clear();
                }
                cache.insert(key, found.clone());
                found
            }
        };
        out.extend(found.into_iter().map(|p| Problem {
            range: p.range.start + start..p.range.end + start,
            ..p
        }));
    }
    Ok(out)
}

/// Chunks whose findings are kept, beyond which the cache starts over.
const CACHE_CHUNKS: usize = 4096;

/// `problems` found in the chunk `chunk` of the text, with ranges relative to it. Those
/// outside it (a server answering about another text) are dropped.
fn relative(problems: Vec<Problem>, chunk: std::ops::Range<usize>) -> Vec<Problem> {
    problems
        .into_iter()
        .filter(|p| chunk.start <= p.range.start && p.range.start <= p.range.end)
        .filter(|p| p.range.end <= chunk.end)
        .map(|p| Problem {
            range: p.range.start - chunk.start..p.range.end - chunk.start,
            ..p
        })
        .collect()
}

/// A buffer's grammar checking.
pub struct BufferGrammar {
    notes: Notes<Problem>,
    pub task: Task<()>,
}

impl BufferGrammar {
    /// Set up grammar checking in `editor`: its underlines and corrections.
    pub fn new(editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let notes = Notes::new(editor, cx);
        let actions = Rc::new(GrammarActions {
            notes: notes.clone(),
        });
        editor.update(cx, |state, _| {
            state.lsp_mut().code_action_providers.push(actions);
        });
        Self {
            notes,
            task: Task::ready(()),
        }
    }

    pub fn set(
        &self,
        editor: &Entity<EditorState>,
        problems: Vec<Problem>,
        color: Hsla,
        cx: &mut App,
    ) {
        let items = problems.into_iter().map(|p| (p.range.clone(), color, p));
        self.notes.set(editor, items, cx);
    }

    pub fn clear(&mut self, cx: &mut App) {
        self.task = Task::ready(());
        self.notes.clear(cx);
    }

    pub fn hover_note(&self, editor: &Entity<EditorState>) -> HoverNote {
        let (notes, editor) = (self.notes.clone(), editor.downgrade());
        Rc::new(move |offset, cx| {
            let (_, problem) = notes.at(&editor.upgrade()?, offset, cx)?;
            Some(format!("✎ {}", problem.message))
        })
    }

    /// The editor's right-click menu: the corrections of the finding under
    /// the cursor, if any.
    pub fn context_menu(
        &self,
        editor: Entity<EditorState>,
    ) -> impl Fn(NativeMenu, &mut App) -> NativeMenu + 'static {
        let notes = self.notes.clone();
        move |mut menu, cx| {
            let cursor = editor.read(cx).cursor();
            let Some((range, problem)) = notes.at(&editor, cursor, cx) else {
                return menu;
            };
            for text in &problem.replacements {
                let action = ReplaceMisspelling {
                    range: range.clone(),
                    text: text.clone(),
                };
                menu = menu.menu(underlines::display(text), Box::new(action));
            }
            menu.menu(
                format!("Ignore “{}”", problem.rule),
                Box::new(IgnoreGrammarRule {
                    rule: problem.rule.clone(),
                }),
            )
            .separator()
        }
    }
}

/// Corrections as code actions (⌘. / Ctrl+.).
struct GrammarActions {
    notes: Notes<Problem>,
}

impl CodeActionProvider for GrammarActions {
    fn id(&self) -> SharedString {
        "grammar".into()
    }

    fn code_actions(
        &self,
        state: Entity<EditorState>,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let Some((range, problem)) = self.notes.at(&state, range.start, cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        let mut actions: Vec<CodeAction> = problem
            .replacements
            .iter()
            .map(|text| underlines::replacement(&range, text))
            .collect();
        actions.push(CodeAction {
            title: format!("Ignore “{}” ({})", problem.rule, problem.message),
            data: Some(json!({ "ignore": problem.rule })),
            ..Default::default()
        });
        Task::ready(Ok(actions))
    }

    fn perform_code_action(
        &self,
        _: Entity<EditorState>,
        action: CodeAction,
        _: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        underlines::perform(
            action,
            |data| {
                let rule = data.get("ignore")?.as_str()?.to_string();
                Some(Box::new(IgnoreGrammarRule { rule }))
            },
            window,
            cx,
        );
        Task::ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn problem(range: std::ops::Range<usize>) -> Problem {
        Problem {
            range,
            message: String::new(),
            replacements: Vec::new(),
            rule: "R".into(),
            issue_type: "grammar".into(),
        }
    }

    #[test]
    fn findings_are_made_relative_to_their_chunk() {
        let found = relative(
            vec![
                problem(10..12),
                problem(3..5),
                problem(18..25),
                problem(19..20),
            ],
            10..20,
        );
        let ranges: Vec<_> = found.iter().map(|p| p.range.clone()).collect();
        // Before the chunk or past its end: not about this chunk.
        assert_eq!(ranges, [0..2, 9..10]);
    }

    /// The LanguageTool installed on this machine, however it is packaged, is started and
    /// answers, as when the app starts it, and stops with the last window using it.
    #[test]
    fn the_installed_languagetool_starts() {
        match installed() {
            Ok(launch) => eprintln!("LanguageTool: {}", launch.command()),
            Err(e) => return test_support::skip("LANGUAGETOOL", &e),
        }
        let url = test_support::http::closed_url();
        let server = Server::new(&url);
        let mut grammar = Grammar::default();
        grammar.spawn(grammar::local_port(&url).unwrap()).unwrap();
        let languages = wait_for(&server, grammar.started().as_deref()).unwrap();
        assert!(
            languages.iter().any(|l| l.starts_with("en")),
            "{languages:?}"
        );
        grammar.stop();
        assert!(
            test_support::within(Duration::from_secs(10), || server.languages().is_err()),
            "the server survived"
        );
    }

    /// Starts `program` with no arguments.
    #[cfg(unix)]
    fn plain(program: &std::path::Path) -> Launch {
        Launch {
            program: program.into(),
            args: Vec::new(),
            dir: None,
        }
    }

    /// Chocolatey's LanguageTool: Java runs the server's jar in LanguageTool's folder.
    #[cfg(unix)]
    #[test]
    fn the_server_jar_runs_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let lt = dir.path().join("languagetool");
        let jar = test_support::write(&lt, "languagetool-server.jar", "");
        let out = dir.path().join("out");
        let java = test_support::executable(
            dir.path(),
            "java",
            &format!(
                "#!/bin/sh\necho \"$(pwd -P) $@\" > '{}'\nexit 3\n",
                out.display()
            ),
        );
        let find = |name: &str| (name == "java").then(|| java.clone());
        let launch = Launch::find(find, &|_| None, std::slice::from_ref(&lt)).unwrap();
        let url = test_support::http::closed_url();
        let port = grammar::local_port(&url).unwrap();
        let mut grammar = Grammar::default();
        grammar.spawn_program(&launch, port).unwrap();
        let e = wait_for(&Server::new(&url), grammar.started().as_deref()).unwrap_err();
        assert!(
            e.contains(&format!("`{}` stopped", launch.command())),
            "{e}"
        );
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            format!(
                "{} -cp {} org.languagetool.server.HTTPServer --port {port}\n",
                std::fs::canonicalize(&lt).unwrap().display(),
                jar.display()
            )
        );
    }

    /// A server that fails at once (Java missing, the port taken...) is reported then, not
    /// after [`START_TIMEOUT`], with how it was started.
    #[cfg(unix)]
    #[test]
    fn a_server_that_fails_is_reported_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let args = dir.path().join("args");
        test_support::executable(
            dir.path(),
            "languagetool",
            &format!(
                "#!/bin/sh\n# Like Arch Linux's: --http starts the server.\n\
                 echo \"$@\" > '{}'\nexit 3\n",
                args.display()
            ),
        );
        let find = |name: &str| Some(dir.path().join(name)).filter(|p| p.exists());
        let launch = Launch::find(find, &|_| None, &[]).unwrap();
        let url = test_support::http::closed_url();
        let port = grammar::local_port(&url).unwrap();
        let mut grammar = Grammar::default();
        grammar.spawn_program(&launch, port).unwrap();
        let start = std::time::Instant::now();
        let e = wait_for(&Server::new(&url), grammar.started().as_deref()).unwrap_err();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        assert!(
            e.contains("languagetool --http` stopped before answering"),
            "{e}"
        );
        assert_eq!(
            std::fs::read_to_string(&args).unwrap(),
            format!("--http --port {port}\n")
        );
        // Not shared, so that the next try starts it again.
        assert!(!Grammar::default().share(port));
    }

    /// A launcher that returns without an error may have left the server running (`start` on
    /// Windows): it is waited for, and shared.
    #[cfg(unix)]
    #[test]
    fn a_launcher_that_returns_is_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let script = test_support::executable(dir.path(), "languagetool-server", "#!/bin/sh\n");
        let port = grammar::local_port(&test_support::http::closed_url()).unwrap();
        let mut grammar = Grammar::default();
        grammar.spawn_program(&plain(&script), port).unwrap();
        let started = grammar.started().unwrap();
        assert!(test_support::within(Duration::from_secs(10), || {
            started.failed();
            started.exited.lock().unwrap().is_some()
        }));
        assert_eq!(started.failed(), None);
        assert!(Grammar::default().share(port));
    }

    #[cfg(unix)]
    #[test]
    fn the_server_stops_with_the_last_window_using_it() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("java.pid");
        // Like `languagetool-server`: a script that runs the server as its child.
        let script = test_support::executable(
            dir.path(),
            "languagetool-server",
            &format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        );
        let alive = |pid: &str| {
            Command::new("/bin/sh")
                .args(["-c", &format!("kill -0 {pid} 2>/dev/null")])
                .status()
                .unwrap()
                .success()
        };

        let mut grammar = Grammar::default();
        grammar.spawn_program(&plain(&script), 0).unwrap();
        assert!(grammar.started_server());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let pid = loop {
            match std::fs::read_to_string(&pid_file) {
                Ok(pid) if pid.ends_with('\n') => break pid.trim().to_string(),
                _ => assert!(
                    std::time::Instant::now() < deadline,
                    "the script did not start"
                ),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(alive(&pid));
        // Another window shares it: it runs until both let go.
        let mut other = Grammar::default();
        assert!(other.share(0));
        assert!(!Grammar::default().share(1));
        grammar.stop();
        assert!(!grammar.started_server());
        assert!(alive(&pid));
        other.stop();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while alive(&pid) {
            assert!(std::time::Instant::now() < deadline, "the server survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
