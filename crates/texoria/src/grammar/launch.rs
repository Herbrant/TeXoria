//! How to start LanguageTool's HTTP server, as each package installs it: a program on the
//! path (Nix, Homebrew, Scoop, Arch Linux).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The programs that start a LanguageTool HTTP server, with the arguments that make them do
/// it, best first: Nix's `languagetool-http-server`, `languagetool-server` (Homebrew's
/// script, Scoop's `.cmd`, which runs the server's jar) and Arch Linux's `languagetool`, the
/// server only with `--http`.
const SERVER_PROGRAMS: &[(&str, &[&str])] = &[
    ("languagetool-http-server", &[]),
    ("languagetool-server", &[]),
    ("languagetool", &["--http"]),
];

/// How to start LanguageTool's HTTP server (`--port` follows the arguments).
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl Launch {
    /// The command line, for messages and the log.
    pub fn command(&self) -> String {
        std::iter::once(self.program.as_os_str())
            .chain(self.args.iter().map(OsString::as_os_str))
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The first of [`SERVER_PROGRAMS`] that `find` finds. A `languagetool` is elsewhere the
    /// command-line checker (Homebrew, Nix) or the GUI (Scoop's `languagetool.bat`), so it is
    /// used only if it reads `--http`.
    pub fn find(find: impl Fn(&str) -> Option<PathBuf>) -> Result<Self, String> {
        SERVER_PROGRAMS
            .iter()
            .find_map(|&(name, args)| {
                let path = find(name)?;
                (args.is_empty() || reads_http_flag(&path)).then_some((path, args))
            })
            .map(|(program, args)| Self {
                program,
                args: args.iter().map(OsString::from).collect(),
            })
            .ok_or_else(|| {
                "LanguageTool is not installed (no languagetool-server or languagetool program)"
                    .into()
            })
    }
}

/// Whether the program at `path` is a script that mentions `--http` in its first 64 KiB, as
/// Arch Linux's `languagetool` does. A binary is not read: any string may be in one (the
/// snap's `languagetool` is snapd's `snap`, and the snap only opens the GUI).
fn reads_http_flag(path: &Path) -> bool {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(64 * 1024).read_to_end(&mut head))
        .is_ok()
        && head.starts_with(b"#!")
        && head.windows(b"--http".len()).any(|w| w == b"--http")
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// Arch Linux's `languagetool` (in short): the server with `--http`.
    const ARCH_LAUNCHER: &str = "#!/bin/bash\n\
        for arg in \"$@\"; do [[ $arg == --http ]] && http_server=true; done\n\
        exec \"$JAVA_HOME/bin/java\" -cp $CP org.languagetool.server.HTTPServer \"${argv[@]}\"\n";

    /// `find` over the programs of `dir`.
    fn in_dir(dir: &Path) -> impl Fn(&str) -> Option<PathBuf> + '_ {
        move |name| Some(dir.join(name)).filter(|p| p.is_file())
    }

    /// The program `Launch::find` picks among `files` (name, contents), by name, with its
    /// arguments.
    fn pick(files: &[(&str, &str)]) -> Option<(String, Vec<String>)> {
        let dir = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            test_support::write(dir.path(), name, contents);
        }
        let launch = Launch::find(in_dir(dir.path())).ok()?;
        let name = launch.program.file_name().unwrap().to_string_lossy();
        let args = launch.args.iter().map(|a| a.to_string_lossy().into());
        Some((name.into_owned(), args.collect()))
    }

    #[test]
    fn the_server_programs_are_found_best_first() {
        let server = |name: &str| Some((name.to_string(), vec![]));
        // Arch Linux: only `languagetool`, the server with `--http`.
        assert_eq!(
            pick(&[("languagetool", ARCH_LAUNCHER)]),
            Some(("languagetool".into(), vec!["--http".into()]))
        );
        // Homebrew: `languagetool` is the command-line checker.
        let homebrew_cli = "#!/bin/bash\nexec java -jar languagetool-commandline.jar \"$@\"\n";
        let homebrew_server = "#!/bin/bash\nexec java -cp languagetool-server.jar \
            org.languagetool.server.HTTPServer \"$@\"\n";
        assert_eq!(
            pick(&[
                ("languagetool", homebrew_cli),
                ("languagetool-server", homebrew_server)
            ]),
            server("languagetool-server")
        );
        assert_eq!(pick(&[("languagetool", homebrew_cli)]), None);
        // Scoop (`languagetool-java`): `languagetool.bat` is the GUI, which must not open.
        let scoop_gui = "@start javaw.exe -jar \"%~dp0\\languagetool.jar\" %*\r\n";
        let scoop_server = "@rem C:\\scoop\\apps\\languagetool-java\\current\\languagetool-server.jar\r\n\
            @java -jar \"C:\\scoop\\apps\\languagetool-java\\current\\languagetool-server.jar\"  %*\r\n";
        assert_eq!(
            pick(&[
                ("languagetool", scoop_gui),
                ("languagetool-server", scoop_server)
            ]),
            server("languagetool-server")
        );
        assert_eq!(pick(&[("languagetool", scoop_gui)]), None);
        // The snap (Ubuntu, Debian): `languagetool` is snapd's binary, and only the GUI; a
        // binary that happens to hold `--http` is not taken for Arch Linux's script.
        assert_eq!(
            pick(&[("languagetool", "\x7fELF\x02\x01 … --http-proxy …")]),
            None
        );
        // Nix: `languagetool-http-server` is the HTTP server for sure.
        assert_eq!(
            pick(&[
                ("languagetool", "exec java -jar languagetool.jar"),
                (
                    "languagetool-server",
                    "exec java -jar languagetool-server.jar"
                ),
                (
                    "languagetool-http-server",
                    "exec java -cp languagetool-server.jar …"
                ),
            ]),
            server("languagetool-http-server")
        );
        assert_eq!(pick(&[]), None);
    }
}
