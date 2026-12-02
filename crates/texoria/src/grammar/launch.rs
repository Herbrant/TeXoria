//! How to start LanguageTool's HTTP server, as each package installs it: a program on the
//! path (Nix, Homebrew, Scoop, Arch Linux), or the server's jar run with Java (Chocolatey).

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

/// The server's jar in LanguageTool's folder, and its main class.
const SERVER_JAR: &str = "languagetool-server.jar";
const SERVER_CLASS: &str = "org.languagetool.server.HTTPServer";

/// How to start LanguageTool's HTTP server (`--port` follows the arguments).
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// The folder to run it in, if it matters.
    pub dir: Option<PathBuf>,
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

    /// The first of [`SERVER_PROGRAMS`] that `find` finds, else the server's jar in one of
    /// `jar_dirs`, run with the `java` that `find` finds or `JAVA_HOME`'s (`var` reads the
    /// environment). A `languagetool` is elsewhere the command-line checker (Homebrew, Nix)
    /// or the GUI (Scoop's `languagetool.bat`), so it is used only if it reads `--http`.
    pub fn find(
        find: impl Fn(&str) -> Option<PathBuf>,
        var: &dyn Fn(&str) -> Option<OsString>,
        jar_dirs: &[PathBuf],
    ) -> Result<Self, String> {
        let program = SERVER_PROGRAMS.iter().find_map(|&(name, args)| {
            let path = find(name)?;
            (args.is_empty() || reads_http_flag(&path)).then_some((path, args))
        });
        if let Some((program, args)) = program {
            return Ok(Self {
                program,
                args: args.iter().map(OsString::from).collect(),
                dir: None,
            });
        }
        let Some(dir) = jar_dirs.iter().find(|d| d.join(SERVER_JAR).is_file()) else {
            return Err(
                "LanguageTool is not installed (no languagetool-server or languagetool program)"
                    .into(),
            );
        };
        let jar = dir.join(SERVER_JAR);
        let java = find("java")
            .or_else(|| {
                let java = PathBuf::from(var("JAVA_HOME")?)
                    .join("bin")
                    .join(format!("java{}", std::env::consts::EXE_SUFFIX));
                java.is_file().then_some(java)
            })
            .ok_or_else(|| {
                format!(
                    "LanguageTool needs Java 17 or later (no java program to run {})",
                    jar.display()
                )
            })?;
        Ok(Self {
            program: java,
            args: vec!["-cp".into(), jar.into(), SERVER_CLASS.into()],
            dir: Some(dir.clone()),
        })
    }
}

/// Where Chocolatey's `languagetool` package puts LanguageTool: `languagetool` in its tools
/// folder, which is `ChocolateyToolsLocation` (on the system drive if it names none) or
/// `<system drive>\tools`, as its `Get-ToolsLocation` says. Built as a Windows path on every
/// system (`var` reads the environment).
pub fn chocolatey_dirs(var: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let text = |k: &str| {
        var(k)
            .and_then(|v| v.into_string().ok())
            .filter(|v| !v.is_empty())
    };
    let drive = text("SystemDrive").unwrap_or_else(|| "C:".into());
    let tools = match text("ChocolateyToolsLocation") {
        Some(tools) if has_drive(&tools) => tools,
        Some(tools) => format!("{drive}\\{}", tools.trim_start_matches(['\\', '/'])),
        None => format!("{drive}\\tools"),
    };
    vec![PathBuf::from(format!(
        "{}\\languagetool",
        tools.trim_end_matches(['\\', '/'])
    ))]
}

/// Whether `path` starts with a drive (`C:`), as PowerShell's `-imatch "^\w:"`.
fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [l, b':', ..] if l.is_ascii_alphanumeric() || *l == b'_')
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

    /// An environment with only `vars`.
    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: Vec<(String, OsString)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |k| {
            vars.iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.clone())
        }
    }

    /// `find` over the programs of `dir`.
    fn in_dir(dir: &Path) -> impl Fn(&str) -> Option<PathBuf> + '_ {
        move |name| Some(dir.join(name)).filter(|p| p.is_file())
    }

    /// The program `Launch::find` picks among `files` (name, contents) with no jar, by name,
    /// with its arguments.
    fn pick(files: &[(&str, &str)]) -> Option<(String, Vec<String>)> {
        let dir = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            test_support::write(dir.path(), name, contents);
        }
        let launch = Launch::find(in_dir(dir.path()), &env(&[]), &[]).ok()?;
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

    /// Chocolatey's LanguageTool: the server's jar, run with Java in its folder.
    #[test]
    fn the_server_jar_is_run_with_java() {
        let tools = tempfile::tempdir().unwrap();
        let lt = tools.path().join("languagetool");
        let jar = test_support::write(&lt, SERVER_JAR, "");
        let bin = tempfile::tempdir().unwrap();
        let java = test_support::write(bin.path(), "java", "");
        let dirs = [tools.path().join("missing"), lt.clone()];

        let launch = Launch::find(in_dir(bin.path()), &env(&[]), &dirs).unwrap();
        let expected = Launch {
            program: java,
            args: vec!["-cp".into(), jar.clone().into(), SERVER_CLASS.into()],
            dir: Some(lt.clone()),
        };
        assert_eq!(launch, expected);
        assert_eq!(
            launch.command(),
            format!(
                "{} -cp {} {SERVER_CLASS}",
                expected.program.display(),
                jar.display()
            )
        );

        // A server program on the path comes first.
        test_support::write(bin.path(), "languagetool-server", "");
        let launch = Launch::find(in_dir(bin.path()), &env(&[]), &dirs).unwrap();
        assert_eq!(launch.program, bin.path().join("languagetool-server"));
        assert_eq!(launch.dir, None);
    }

    #[test]
    fn java_is_also_looked_for_in_java_home() {
        let lt = tempfile::tempdir().unwrap();
        test_support::write(lt.path(), SERVER_JAR, "");
        let dirs = [lt.path().to_path_buf()];
        let nothing = |_: &str| None;

        let e = Launch::find(nothing, &env(&[]), &dirs).unwrap_err();
        assert!(e.starts_with("LanguageTool needs Java 17 or later"), "{e}");
        assert!(e.contains(SERVER_JAR), "{e}");

        let home = tempfile::tempdir().unwrap();
        let home_str = home.path().to_str().unwrap();
        // `JAVA_HOME` without Java in it.
        assert!(Launch::find(nothing, &env(&[("JAVA_HOME", home_str)]), &dirs).is_err());
        let java = test_support::write(
            &home.path().join("bin"),
            &format!("java{}", std::env::consts::EXE_SUFFIX),
            "",
        );
        let launch = Launch::find(nothing, &env(&[("JAVA_HOME", home_str)]), &dirs).unwrap();
        assert_eq!(launch.program, java);

        // No jar in the folders: not installed, whatever Java there is.
        let e = Launch::find(nothing, &env(&[("JAVA_HOME", home_str)]), &[]).unwrap_err();
        assert!(e.starts_with("LanguageTool is not installed"), "{e}");
    }

    #[test]
    fn chocolatey_s_folder_is_found_as_chocolatey_finds_it() {
        let dirs = |vars: &[(&str, &str)]| -> Vec<String> {
            chocolatey_dirs(&env(vars))
                .into_iter()
                .map(|d| d.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(dirs(&[]), [r"C:\tools\languagetool"]);
        assert_eq!(dirs(&[("SystemDrive", "D:")]), [r"D:\tools\languagetool"]);
        assert_eq!(
            dirs(&[("SystemDrive", "D:"), ("ChocolateyToolsLocation", "tools2")]),
            [r"D:\tools2\languagetool"]
        );
        assert_eq!(
            dirs(&[("ChocolateyToolsLocation", r"\opt\")]),
            [r"C:\opt\languagetool"]
        );
        assert_eq!(
            dirs(&[("SystemDrive", "D:"), ("ChocolateyToolsLocation", r"E:\x")]),
            [r"E:\x\languagetool"]
        );
        assert_eq!(
            dirs(&[("ChocolateyToolsLocation", "")]),
            [r"C:\tools\languagetool"]
        );
    }
}
