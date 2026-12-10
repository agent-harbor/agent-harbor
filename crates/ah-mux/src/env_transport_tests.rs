// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: how a pane's environment travels from this crate to the
//! program the new pane runs.
//!
//! A pane's environment carries credentials (API keys, proxy URLs with a
//! password, `AH_*` tokens), so three properties are checked here:
//!
//! 1. No value is ever on a command line: not on the argv of the terminal's
//!    CLI this crate runs, nor on any process of the new pane. Any local user
//!    can read every process's `/proc/<pid>/cmdline` (`ps -ef`); only the
//!    owner can read its `/proc/<pid>/environ`. See proc(5):
//!    <https://man7.org/linux/man-pages/man5/proc_pid_cmdline.5.html>,
//!    <https://man7.org/linux/man-pages/man5/proc_pid_environ.5.html>.
//! 2. A file that carries the values is created privately (mode 0600, in a
//!    fresh mode-0700 directory, never through a planted symlink) and does
//!    not outlive its use.
//! 3. Every value reaches the pane's program byte for byte, whatever shell
//!    syntax (`'`, `$(...)`, a newline) it contains.
//!
//! The terminals are stand-ins first on `PATH` (see [`Sandbox::stand_in`]),
//! so no real terminal is needed or touched. Like the terminal it replaces, a
//! stand-in runs the program the new pane would run — synchronously, with
//! stdin closed and its output in a log file — so a recorder program in the
//! pane ([`Sandbox::recorder`]) reports the environment it received and the
//! command line of each of its ancestors.
//!
//! Every test here is `#[serial_test::serial(env)]` and holds a
//! [`crate::test_env::EnvSnapshot`]: it changes `PATH`, `TMPDIR` and `HOME`.

use std::io::Write;
use std::path::{Path, PathBuf};

use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection};

/// The variable every test gives a pane, and its value.
pub(crate) const SECRET_KEY: &str = "SECRET_TOKEN";
pub(crate) const SECRET_VALUE: &str = "xyz123";

/// The variable bounding how long a backend waits for a new pane to take the
/// launcher that carries its environment before it removes the launcher
/// itself (in milliseconds).
pub(crate) const LAUNCHER_TIMEOUT_ENV: &str = "AH_MUX_ENV_LAUNCHER_TIMEOUT_MS";

/// Where a stand-in terminal finds the program a new pane runs.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PaneProgram {
    /// tmux: the last argument of `new-session`, `new-window`,
    /// `split-window` and `respawn-pane` is a shell command, which tmux runs
    /// as `default-shell -c <command>`
    /// (<https://man7.org/linux/man-pages/man1/tmux.1.html>, "shell-command").
    TmuxShellCommand,
    /// `wezterm cli split-pane` and `kitty @ launch`: the argv after `--`,
    /// executed directly.
    ArgvAfterDoubleDash,
    /// Tilix: the value of `--command`.
    TilixCommand,
}

impl PaneProgram {
    fn mode(self) -> &'static str {
        match self {
            PaneProgram::TmuxShellCommand => "tmux",
            PaneProgram::ArgvAfterDoubleDash => "dashdash",
            PaneProgram::TilixCommand => "tilix",
        }
    }
}

/// Whether a stand-in runs the program of each pane it is asked to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunPanes {
    Yes,
    /// The pane never starts (a terminal that accepted the request and then
    /// lost it): whatever was prepared for the pane is never consumed.
    No,
}

/// A stand-in terminal: the record of what it was given.
pub(crate) struct StandIn {
    /// Each argument of each invocation on a line of its own; an invocation
    /// ends with [`END_OF_INVOCATION`].
    pub(crate) args: PathBuf,
    /// For tmux: `ls -ldn` of each launcher script a pane was asked to run
    /// (`sh <script>`) and of its directory, taken before the pane runs it.
    pub(crate) launcher_meta: PathBuf,
}

const END_OF_INVOCATION: &str = "-- end of invocation --";

/// A program for a pane to run that records what it received: the bytes of
/// one environment variable, and the command line of each of its ancestors.
pub(crate) struct Recorder {
    path: PathBuf,
    value: PathBuf,
}

impl Recorder {
    /// The pane command that runs the recorder: its absolute path, which has
    /// no character any shell treats specially.
    pub(crate) fn command(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// The bytes the recorder found in its variable, or `None` when the
    /// recorder never ran or the variable was unset.
    pub(crate) fn received(&self) -> Option<Vec<u8>> {
        std::fs::read(&self.value).ok()
    }

    /// Control: the pane did receive `value`, byte for byte.
    pub(crate) fn assert_received(&self, value: &str, log: &str) {
        let received = self.received();
        let shown = received.as_deref().map(String::from_utf8_lossy);
        assert_eq!(
            received.as_deref(),
            Some(value.as_bytes()),
            "the pane's program must receive the value byte for byte (got {shown:?}); {log}"
        );
    }
}

/// A scratch tree for one test: a directory for stand-ins put first on
/// `PATH`, a world-writable sticky directory set as `TMPDIR` (as `/tmp` is),
/// a `HOME` with no profile, and a directory for the recorders' output.
pub(crate) struct Sandbox {
    test_name: String,
    root: tempfile::TempDir,
    pub(crate) bin: PathBuf,
    pub(crate) tmp: PathBuf,
    out: PathBuf,
    stand_ins: Vec<StandIn>,
    pane_log: PathBuf,
}

impl Sandbox {
    /// Only for a `#[serial_test::serial(env)]` test that holds a
    /// [`crate::test_env::EnvSnapshot`], which puts `PATH`, `TMPDIR` and
    /// `HOME` back.
    pub(crate) fn new(test_name: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("ah-mux-env-transport.")
            .tempdir()
            .expect("create the sandbox");
        let bin = root.path().join("bin");
        let tmp = root.path().join("tmp");
        let home = root.path().join("home");
        let out = root.path().join("out");
        for dir in [&bin, &tmp, &home, &out] {
            std::fs::create_dir(dir)
                .unwrap_or_else(|error| panic!("create {}: {error}", dir.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o1777))
                .expect("make the sandbox TMPDIR world-writable and sticky, as /tmp is");
        }
        let pane_log = root.path().join("panes.log");

        let mut entries = vec![bin.clone()];
        entries.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::set_var("PATH", std::env::join_paths(entries).expect("join PATH"));
        std::env::set_var("TMPDIR", &tmp);
        std::env::set_var("HOME", &home);

        Self {
            test_name: test_name.to_string(),
            root,
            bin,
            tmp,
            out,
            stand_ins: Vec::new(),
            pane_log,
        }
    }

    /// Write a stand-in for the terminal CLI `name` into the sandbox's `bin`.
    ///
    /// It appends each argument to its record, runs the new pane's program
    /// (found as `program` says) when `run` is [`RunPanes::Yes`], and prints
    /// `stdout`.
    pub(crate) fn stand_in(
        &mut self,
        name: &str,
        stdout: &str,
        program: PaneProgram,
        run: RunPanes,
    ) -> &StandIn {
        let args = self.root.path().join(format!("{name}.args"));
        let launcher_meta = self.root.path().join(format!("{name}.launcher-meta"));
        let script = format!(
            r#"#!/bin/sh
# Stand-in {name} for an ah-mux test: records its arguments, runs the
# program of the pane it is asked to open as the terminal would, and prints
# what the terminal would print.
record={record}
meta={meta}
panelog={panelog}
run={run}
{{ for arg in "$@"; do printf '%s\n' "$arg"; done; printf '%s\n' '{end}'; }} >> "$record"

run_pane() {{
  [ "$run" = 1 ] || return 0
  if command -v timeout >/dev/null 2>&1; then
    timeout 60 "$@" </dev/null >>"$panelog" 2>&1
  else
    "$@" </dev/null >>"$panelog" 2>&1
  fi
}}

case {mode} in
tmux)
  if [ "$1" = "-L" ]; then shift 2; fi
  case "$1" in
  new-session|new-window|split-window|respawn-pane)
    eval "pane_command=\${{$#}}"
    case "$pane_command" in
    'sh '*)
      script=${{pane_command#sh }}
      script=${{script#\'}}
      script=${{script%\'}}
      {{ ls -ldn -- "$script"; ls -ldn -- "${{script%/*}}"; }} >> "$meta" 2>&1
      ;;
    esac
    run_pane /bin/sh -c "$pane_command"
    ;;
  esac
  ;;
dashdash)
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
  if [ "$#" -gt 0 ]; then shift; run_pane "$@"; fi
  ;;
tilix)
  while [ "$#" -gt 0 ] && [ "$1" != "--command" ]; do shift; done
  if [ "$#" -gt 1 ]; then run_pane /bin/sh -c "$2"; fi
  ;;
esac
printf '%s\n' {stdout}
"#,
            record = quote(&args.to_string_lossy()),
            meta = quote(&launcher_meta.to_string_lossy()),
            panelog = quote(&self.pane_log.to_string_lossy()),
            run = if run == RunPanes::Yes { "1" } else { "0" },
            end = END_OF_INVOCATION,
            mode = program.mode(),
            stdout = quote(stdout),
        );
        ah_test_process_tree::write_executable(self.bin.join(name), script)
            .unwrap_or_else(|error| panic!("write the stand-in {name}: {error}"));
        self.stand_ins.push(StandIn {
            args,
            launcher_meta,
        });
        self.stand_ins.last().expect("just pushed")
    }

    /// Write a recorder of the variable `key` (see [`Recorder`]).
    pub(crate) fn recorder(&self, key: &str) -> Recorder {
        let path = self.bin.join("record-env");
        let value = self.out.join("value");
        let ancestry = self.out.join("ancestry");
        // The ancestry walk reads /proc (Linux); elsewhere it records nothing
        // and only the stand-ins' own records are checked.
        let script = format!(
            r#"#!/bin/sh
if [ "${{{key}+set}}" = set ]; then printf '%s' "${key}" > {value}; fi
pid=$$
while [ -n "$pid" ] && [ "$pid" -gt 1 ] && [ -r "/proc/$pid/cmdline" ]; do
  tr '\000' ' ' < "/proc/$pid/cmdline" >> {ancestry}
  printf '\n' >> {ancestry}
  pid=$(sed -n 's/^[0-9]* (.*) . \([0-9][0-9]*\) .*/\1/p' "/proc/$pid/stat")
done
exit 0
"#,
            value = quote(&value.to_string_lossy()),
            ancestry = quote(&ancestry.to_string_lossy()),
        );
        ah_test_process_tree::write_executable(&path, script)
            .unwrap_or_else(|error| panic!("write the recorder: {error}"));
        Recorder { path, value }
    }

    /// A path in the sandbox that nothing creates unless a test's shell
    /// syntax is executed.
    pub(crate) fn canary(&self, name: &str) -> PathBuf {
        self.out.join(name)
    }

    /// Save everything the stand-ins and recorders wrote, and a listing of
    /// the sandbox's `TMPDIR`, to a log file of this test's own under
    /// `target/test-logs/ah-mux/`; returns `log: <path> (<n> bytes)` for
    /// assertion messages.
    pub(crate) fn save_log(&self) -> String {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-mux");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("create {}: {error}", dir.display()));
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after the Unix epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{}-{}-{unique}.log",
            self.test_name,
            std::process::id()
        ));
        let mut file = std::fs::File::create(&path)
            .unwrap_or_else(|error| panic!("create {}: {error}", path.display()));
        let mut sections: Vec<(String, PathBuf)> = Vec::new();
        for stand_in in &self.stand_ins {
            sections.push(("stand-in args".to_string(), stand_in.args.clone()));
            sections.push((
                "launcher metadata".to_string(),
                stand_in.launcher_meta.clone(),
            ));
        }
        sections.push(("pane output".to_string(), self.pane_log.clone()));
        sections.push(("recorded value".to_string(), self.out.join("value")));
        sections.push(("recorder ancestry".to_string(), self.out.join("ancestry")));
        for (title, section) in sections {
            let text = std::fs::read(&section)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_else(|_| "<absent>".to_string());
            let _ = writeln!(file, "== {title}: {}\n{text}", section.display());
        }
        let _ = writeln!(file, "== TMPDIR {} after the call:", self.tmp.display());
        for entry in walk(&self.tmp) {
            let _ = writeln!(file, "{}", entry.display());
        }
        drop(file);
        let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", path.display())
    }

    /// Assert that `value` is on no command line: not in any argument a
    /// stand-in terminal was given, and not on the command line of any
    /// ancestor of the recorder (Linux, where `/proc` shows them).
    pub(crate) fn assert_value_on_no_command_line(&self, value: &str, log: &str) {
        for stand_in in &self.stand_ins {
            let args = std::fs::read_to_string(&stand_in.args).unwrap_or_default();
            assert!(
                !args.is_empty(),
                "control: the stand-in {} was never run; {log}",
                stand_in.args.display()
            );
            let leaks = args.lines().filter(|arg| arg.contains(value)).count();
            assert_eq!(
                leaks, 0,
                "a pane environment value is on the terminal's command line \
                 ({leaks} argument(s)), where any local user can read it; {log}"
            );
        }
        let ancestry = std::fs::read_to_string(self.out.join("ancestry")).unwrap_or_default();
        let leaks = ancestry.lines().filter(|line| line.contains(value)).count();
        assert_eq!(
            leaks, 0,
            "a pane environment value is on the command line of a process of \
             the pane ({leaks} process(es)); {log}"
        );
    }

    /// Every path under the sandbox's `TMPDIR`.
    pub(crate) fn temp_entries(&self) -> Vec<PathBuf> {
        walk(&self.tmp)
    }
}

/// Every path under `dir`, depth first, without following symlinks.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        found.push(path.clone());
        if is_dir {
            found.extend(walk(&path));
        }
    }
    found
}

/// `value` as one POSIX shell word, for the stand-ins' own scripts.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// One `ls -ldn` line of a stand-in's launcher metadata.
#[derive(Debug)]
pub(crate) struct ListedEntry {
    pub(crate) mode: String,
    pub(crate) uid: String,
    pub(crate) path: PathBuf,
}

/// Parse `ls -ldn` lines: the mode string, links, uid, gid, size, a
/// three-field date, then the path (which has no spaces in a sandbox).
pub(crate) fn parse_ls_lines(text: &str) -> Vec<ListedEntry> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 9 {
                return None;
            }
            Some(ListedEntry {
                // GNU ls appends `.` or `+` for an SELinux context or an ACL.
                mode: fields[0].chars().take(10).collect(),
                uid: fields[2].to_string(),
                path: PathBuf::from(fields[fields.len() - 1]),
            })
        })
        .collect()
}

/// The uid of this test process (the owner of the files it creates).
#[cfg(unix)]
pub(crate) fn own_uid(sandbox: &Sandbox) -> String {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(sandbox.root.path())
        .expect("stat the sandbox")
        .uid()
        .to_string()
}

/// A value padding a pane's environment past what tmux took inline (its
/// `-e` arguments were limited to 1536 bytes), so the base code used its
/// launcher script too.
pub(crate) fn padding() -> String {
    "p".repeat(2048)
}

/// The options a test opens its pane with.
pub(crate) fn options<'a>(env: &'a [(&'a str, &'a str)]) -> CommandOptions<'a> {
    CommandOptions {
        cwd: None,
        env: Some(env),
    }
}

// ── (1) No value on any command line ─────────────────────────────────────

/// tmux took a pane's environment as `-e KEY=VALUE` arguments, so every value
/// was on the tmux client's argv — and on the tmux *server's* for as long as
/// it runs when that client started the server (on Linux tmux renames the
/// server only through `prctl(PR_SET_NAME)`, which leaves the argv as it was).
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn tmux_pane_env_values_never_reach_a_command_line() {
    let _env = crate::test_env::EnvSnapshot::take();
    let mut sandbox = Sandbox::new("tmux_pane_env_values_never_reach_a_command_line");
    sandbox.stand_in("tmux", "%7", PaneProgram::TmuxShellCommand, RunPanes::Yes);
    let recorder = sandbox.recorder(SECRET_KEY);
    let mux = crate::tmux::TmuxMultiplexer::with_socket_and_existing_session(
        "ah-env-transport-test".to_string(),
        "ah".to_string(),
    );

    let env = [(SECRET_KEY, SECRET_VALUE)];
    let split = mux.split_pane(
        None,
        None,
        SplitDirection::Vertical,
        None,
        &options(&env),
        Some(&recorder.command()),
    );
    let log = sandbox.save_log();

    assert_eq!(
        split.as_deref().ok(),
        Some("%7"),
        "split_pane should succeed against the stand-in: {split:?}; {log}"
    );
    sandbox.assert_value_on_no_command_line(SECRET_VALUE, &log);
    recorder.assert_received(SECRET_VALUE, &log);
}

/// kitty took a pane's environment as `--env KEY=VALUE` arguments of
/// `kitty @ launch`.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn kitty_pane_env_values_never_reach_a_command_line() {
    let _env = crate::test_env::EnvSnapshot::take();
    let mut sandbox = Sandbox::new("kitty_pane_env_values_never_reach_a_command_line");
    sandbox.stand_in(
        "kitty",
        "7",
        PaneProgram::ArgvAfterDoubleDash,
        RunPanes::Yes,
    );
    let recorder = sandbox.recorder(SECRET_KEY);
    let mux = crate::kitty::KittyMultiplexer::with_socket_path(
        sandbox.bin.join("kitty.sock").to_string_lossy().into_owned(),
    );

    let env = [(SECRET_KEY, SECRET_VALUE)];
    let split = mux.split_pane(
        None,
        None,
        SplitDirection::Vertical,
        None,
        &options(&env),
        Some(&recorder.command()),
    );
    let log = sandbox.save_log();

    assert_eq!(
        split.as_deref().ok(),
        Some("7"),
        "split_pane should succeed against the stand-in: {split:?}; {log}"
    );
    sandbox.assert_value_on_no_command_line(SECRET_VALUE, &log);
    recorder.assert_received(SECRET_VALUE, &log);
}

/// Tilix ran a pane's command as `env PATH=... KEY=VALUE bash -c '<cmd>'`.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn tilix_pane_env_values_never_reach_a_command_line() {
    let _env = crate::test_env::EnvSnapshot::take();
    let mut sandbox = Sandbox::new("tilix_pane_env_values_never_reach_a_command_line");
    sandbox.stand_in("tilix", "", PaneProgram::TilixCommand, RunPanes::Yes);
    let recorder = sandbox.recorder(SECRET_KEY);
    let mux = crate::tilix::TilixMultiplexer;

    let env = [(SECRET_KEY, SECRET_VALUE)];
    let split = mux.split_pane(
        None,
        None,
        SplitDirection::Vertical,
        None,
        &options(&env),
        Some(&recorder.command()),
    );
    let log = sandbox.save_log();

    assert!(
        split.is_ok(),
        "split_pane should succeed against the stand-in: {split:?}; {log}"
    );
    sandbox.assert_value_on_no_command_line(SECRET_VALUE, &log);
    recorder.assert_received(SECRET_VALUE, &log);
}

// ── (2) tmux's launcher file ─────────────────────────────────────────────

/// The launcher script that carries a pane's environment is a 0600 file in a
/// fresh 0700 directory of its own, never the shared `TMPDIR` itself, and it
/// is gone once the pane has used it.
///
/// It was written to `$TMPDIR/ah-env-<pid>-<nanos>.sh` with
/// `File::create` — mode 0666 less the umask, through any symlink planted at
/// that name — then made 0700, and its `trap 'rm ...' EXIT` never ran because
/// the script ends in `exec`, so every launcher stayed in `/tmp`. The
/// stand-in tmux lists the script and its directory before running it.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn tmux_launcher_is_private_and_removed_after_use() {
    let _env = crate::test_env::EnvSnapshot::take();
    let mut sandbox = Sandbox::new("tmux_launcher_is_private_and_removed_after_use");
    let launcher_meta = sandbox
        .stand_in("tmux", "%7", PaneProgram::TmuxShellCommand, RunPanes::Yes)
        .launcher_meta
        .clone();
    let recorder = sandbox.recorder(SECRET_KEY);
    let mux = crate::tmux::TmuxMultiplexer::with_socket_and_existing_session(
        "ah-env-transport-test".to_string(),
        "ah".to_string(),
    );

    let padding = padding();
    let env = [
        (SECRET_KEY, SECRET_VALUE),
        ("AH_TEST_PADDING", padding.as_str()),
    ];
    let split = mux.split_pane(
        None,
        None,
        SplitDirection::Vertical,
        None,
        &options(&env),
        Some(&recorder.command()),
    );
    let log = sandbox.save_log();
    assert_eq!(
        split.as_deref().ok(),
        Some("%7"),
        "split_pane should succeed against the stand-in: {split:?}; {log}"
    );

    let listed = parse_ls_lines(&std::fs::read_to_string(&launcher_meta).unwrap_or_default());
    assert_eq!(
        listed.len(),
        2,
        "the stand-in should have listed one launcher script and its directory: \
         {listed:?}; {log}"
    );
    let (script, dir) = (&listed[0], &listed[1]);
    let uid = own_uid(&sandbox);
    assert_eq!(
        script.mode, "-rw-------",
        "the launcher must be a regular file of mode 0600: {script:?}; {log}"
    );
    assert_eq!(script.uid, uid, "the launcher is ours: {script:?}; {log}");
    assert_eq!(
        dir.mode, "drwx------",
        "the launcher's directory must be mode 0700: {dir:?}; {log}"
    );
    assert_eq!(
        dir.uid, uid,
        "the launcher's directory is ours: {dir:?}; {log}"
    );
    assert_ne!(
        dir.path, sandbox.tmp,
        "the launcher must be in a directory of its own, not in the shared TMPDIR: {log}"
    );
    assert_eq!(
        dir.path.parent(),
        Some(sandbox.tmp.as_path()),
        "the launcher's private directory is made in TMPDIR: {dir:?}; {log}"
    );

    assert!(
        !script.path.exists() && !dir.path.exists(),
        "the launcher and its directory must be removed once the pane used them; {log}"
    );
    let left = sandbox.temp_entries();
    assert!(
        left.is_empty(),
        "nothing may be left in TMPDIR after the pane started: {left:?}; {log}"
    );
    recorder.assert_received(SECRET_VALUE, &log);
}

/// A launcher that no pane ever runs (the terminal accepted the request and
/// the pane never started) does not stay behind either: once the pane has
/// had its time to start, the caller removes it.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn tmux_launcher_is_removed_when_the_pane_never_runs_it() {
    let _env = crate::test_env::EnvSnapshot::take();
    let mut sandbox = Sandbox::new("tmux_launcher_is_removed_when_the_pane_never_runs_it");
    sandbox.stand_in("tmux", "%7", PaneProgram::TmuxShellCommand, RunPanes::No);
    std::env::set_var(LAUNCHER_TIMEOUT_ENV, "300");
    let mux = crate::tmux::TmuxMultiplexer::with_socket_and_existing_session(
        "ah-env-transport-test".to_string(),
        "ah".to_string(),
    );

    let padding = padding();
    let env = [
        (SECRET_KEY, SECRET_VALUE),
        ("AH_TEST_PADDING", padding.as_str()),
    ];
    let split = mux.split_pane(
        None,
        None,
        SplitDirection::Vertical,
        None,
        &options(&env),
        Some("true"),
    );
    let log = sandbox.save_log();
    assert_eq!(
        split.as_deref().ok(),
        Some("%7"),
        "split_pane should succeed against the stand-in: {split:?}; {log}"
    );
    let left = sandbox.temp_entries();
    assert!(
        left.is_empty(),
        "a launcher no pane ran must not stay in TMPDIR: {left:?}; {log}"
    );
}
