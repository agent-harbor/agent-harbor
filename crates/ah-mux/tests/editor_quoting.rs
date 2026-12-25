// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The editors get a title, directory, command or text as it was given,
//! whatever characters it contains.
//!
//! Vim, Neovim and Emacs are real ones with a configuration of the test's
//! own, which notes what arrives. The Emacs server is a private one, and
//! stand-ins take the place of the `vterm` package and of new frames, which
//! need a display. A missing editor fails the tests.

#![cfg(all(unix, feature = "emacs", feature = "neovim", feature = "vim"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_mux::{EmacsMultiplexer, NeovimMultiplexer, VimMultiplexer};
use ah_mux_core::{CommandOptions, Multiplexer, WindowOptions};

#[path = "common/basic_environment.rs"]
mod basic_environment;

const TIMEOUT: Duration = Duration::from_secs(60);

/// What each name is about, and the name. All can be names of directories.
const NAMES: [(&str, &str); 6] = [
    ("quotes", r#"it's "it""#),
    ("backslashes", r"a\b \n \\ c\"),
    ("a newline", "a\nb"),
    ("characters Vim expands", "a%b #c <cword> d"),
    ("a bar", "a | b|c"),
    ("a bracket", "a[ b"),
];

/// The configuration of Vim and Neovim. When the backend is done with the
/// editor, it writes the title and directory, or waits for the command in a
/// terminal to answer.
const VIM_CONFIG: &str = r#"set hidden
function! Answer()
  if &buftype ==# 'terminal'
    let tries = 0
    while tries < 150 && !filereadable($AH_ANSWER)
      sleep 100m
      let tries += 1
    endwhile
  else
    call writefile(split(fnamemodify(bufname('%'), ':t') . "\n" . getcwd(), "\n", 1), $AH_ANSWER, 'b')
  endif
  qall!
endfunction
autocmd QuitPre * call Answer()
"#;

/// Neovim's configuration for text: a program that notes what it reads takes
/// the place of the terminal's.
const NEOVIM_TEXT_CONFIG: &str = r#"let b:terminal_job_id = jobstart(['/bin/sh', '-c', 'cat > "$AH_ANSWER"'])
function! Answer()
  call chanclose(b:terminal_job_id, 'stdin')
  call jobwait([b:terminal_job_id])
  qall!
endfunction
autocmd QuitPre * call Answer()
"#;

const EMACS_STAND_INS: &str = r#"
(defun answer (text)
  (when (getenv "AH_CANARY") (setq text "canary"))
  (write-region text nil (getenv "AH_ANSWER") nil 'silent))
(defun make-frame (parameters)
  (modify-frame-parameters (selected-frame) parameters)
  (selected-frame))
(advice-add 'select-frame :before
            (lambda (frame &rest _) (answer (frame-parameter frame 'name))))
(advice-add 'rename-buffer :after
            (lambda (name &rest _) (write-region name nil (getenv "AH_BUFFER") nil 'silent)))
(defun vterm ())
(defun vterm-send-string (text) (answer text))
(defun vterm-send-return ())
"#;

struct Fixture {
    root: tempfile::TempDir,
    search_path: Option<OsString>,
}

impl Fixture {
    fn new() -> Self {
        // Short, for the path of the Emacs server's socket. Emacs starts no
        // server in a directory that others can enter.
        let root = tempfile::Builder::new()
            .prefix("ahe")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("tempdir");
        for name in ["bin", "home/nvim"] {
            std::fs::create_dir_all(root.path().join(name)).expect("create a directory");
        }
        let fixture = Self {
            root,
            search_path: std::env::var_os("PATH"),
        };
        basic_environment::set_canary();
        basic_environment::keep_only_basic_variables();
        let home = fixture.path("home");
        for (name, value) in [
            ("HOME", home.clone()),
            ("XDG_CONFIG_HOME", home.clone()),
            ("XDG_DATA_HOME", home.clone()),
            ("XDG_STATE_HOME", home.clone()),
            ("XDG_CACHE_HOME", home.clone()),
            ("XDG_RUNTIME_DIR", home),
            ("SHELL", "/bin/sh".into()),
            ("TERM", "dumb".into()),
            ("AH_ANSWER", fixture.path("answer")),
            ("AH_BUFFER", fixture.path("buffer")),
        ] {
            unsafe { std::env::set_var(name, value) };
        }
        fixture.configure(VIM_CONFIG);
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn configure(&self, text: &str) {
        for name in ["home/.vimrc", "home/nvim/init.vim"] {
            std::fs::write(self.path(name), text).expect("write the configuration");
        }
    }

    /// Leave only `programs` on `PATH`, so that a backend that prefers
    /// another editor does not find it.
    fn only_programs(&self, programs: &[&str]) {
        for name in programs {
            let program = which::which(name)
                .unwrap_or_else(|err| panic!("{name} is required (development shell): {err}"));
            std::os::unix::fs::symlink(program, self.path("bin").join(name)).expect("link");
        }
        unsafe { std::env::set_var("PATH", self.path("bin")) };
    }

    fn take(&self, name: &str) -> String {
        let text = std::fs::read(self.path(name)).unwrap_or_default();
        let _ = std::fs::remove_file(self.path(name));
        String::from_utf8_lossy(&text).into_owned()
    }

    /// A directory called `name`.
    fn directory(&self, name: &str) -> PathBuf {
        let directory = self.path("directories").join(name);
        std::fs::create_dir_all(&directory).expect("create a directory");
        // As `getcwd` gives it, where `/tmp` is a link.
        directory.canonicalize().expect("the directory's path")
    }

    /// A shell command that answers with `name`, or shows that it inherited a
    /// variable it should not have.
    fn command(&self, name: &str) -> String {
        let quoted = name.replace('\'', r"'\''");
        let answer = self.path("answer");
        let answer = answer.display();
        format!(
            "printf %s '{quoted}'\"${{AH_CANARY+canary}}\" > {answer}.part \
             && mv {answer}.part {answer}"
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(path) = &self.search_path {
            unsafe { std::env::set_var("PATH", path) };
        }
    }
}

/// What arrived differently, for all names together.
#[derive(Default)]
struct Report(String);

impl Report {
    fn compare(&mut self, what: &str, about: &str, expected: &str, got: &str) {
        if got != expected {
            self.0.push_str(&format!(
                "{what}, {about}: expected {expected:?}, got {got:?}\n"
            ));
        }
    }

    fn finish(self) {
        assert!(self.0.is_empty(), "{}", self.0);
    }
}

fn window<'a>(title: &'a str, cwd: Option<&'a Path>) -> WindowOptions<'a> {
    WindowOptions {
        title: Some(title),
        cwd,
        ..Default::default()
    }
}

/// Titles, directories and commands, through `VimMultiplexer`.
fn check_vim_backend(fixture: &Fixture, mux: &VimMultiplexer) {
    let mut report = Report::default();
    let pane = "vim:pane:1".to_string();
    for (about, name) in NAMES {
        let directory = fixture.directory(name);
        let opened = mux.open_window(&window(name, Some(&directory)));
        let expected = format!("{name}\n{}", directory.display());
        let got = fixture.take("answer");
        report.compare("title and directory", about, &expected, &got);
        if let Err(err) = opened {
            report.compare("open_window", about, "no error", &err.to_string());
        }

        let ran = mux.run_command(&pane, &fixture.command(name), &CommandOptions::default());
        report.compare("command", about, name, &fixture.take("answer"));
        if let Err(err) = ran {
            report.compare("run_command", about, "no error", &err.to_string());
        }
    }
    report.finish();
}

#[test]
#[serial_test::serial(env)]
fn names_and_commands_reach_vim_unchanged() {
    let fixture = Fixture::new();
    fixture.only_programs(&["vim", "mv"]);
    check_vim_backend(&fixture, &VimMultiplexer::new().expect("vim is on PATH"));
}

#[test]
#[serial_test::serial(env)]
fn names_and_commands_reach_neovim_through_the_vim_backend_unchanged() {
    let fixture = Fixture::new();
    fixture.only_programs(&["nvim", "mv"]);
    check_vim_backend(&fixture, &VimMultiplexer::new().expect("nvim is on PATH"));
}

#[test]
#[serial_test::serial(env)]
fn names_and_commands_reach_neovim_unchanged() {
    let fixture = Fixture::new();
    fixture.only_programs(&["nvim", "mv"]);
    let mux = NeovimMultiplexer::new().expect("nvim is on PATH");
    let mut report = Report::default();
    for (about, name) in NAMES {
        let _ = mux.open_window(&window(name, None));
        let got = fixture.take("answer");
        let here = std::env::current_dir().expect("the current directory");
        let expected = format!("{name}\n{}", here.display());
        report.compare("title", about, &expected, &got);

        let _ = mux.run_command(
            &"neovim:pane:1".to_string(),
            &fixture.command(name),
            &CommandOptions::default(),
        );
        report.compare("command", about, name, &fixture.take("answer"));
    }
    report.finish();
}

#[test]
#[serial_test::serial(env)]
fn text_reaches_a_neovim_terminal_unchanged() {
    let fixture = Fixture::new();
    fixture.only_programs(&["nvim", "cat"]);
    fixture.configure(NEOVIM_TEXT_CONFIG);
    let vim = VimMultiplexer::new().expect("nvim is on PATH");
    let neovim = NeovimMultiplexer::new().expect("nvim is on PATH");
    let mut report = Report::default();
    for (about, name) in NAMES {
        let text = format!("{name}\n");
        for (backend, mux) in [("vim", &vim as &dyn Multiplexer), ("neovim", &neovim)] {
            let _ = mux.send_text(&"pane".to_string(), &text);
            report.compare(backend, about, &text, &fixture.take("answer"));
        }
    }
    report.finish();
}

/// An Emacs server on a socket of the test's own.
struct EmacsServer(Child);

impl EmacsServer {
    fn start(fixture: &Fixture) -> Self {
        let (socket, stand_ins) = (fixture.path("socket"), fixture.path("stand-ins.el"));
        std::fs::write(&stand_ins, EMACS_STAND_INS).expect("write the stand-ins");
        unsafe { std::env::set_var("EMACS_SOCKET_NAME", &socket) };
        let mut daemon = OsString::from("--fg-daemon=");
        daemon.push(&socket);
        let messages = fixture.path("emacs-messages");
        let server = Command::new("emacs")
            .args([
                OsStr::new("-Q"),
                OsStr::new("-l"),
                stand_ins.as_os_str(),
                &daemon,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&messages).expect("create the file"))
            .spawn()
            .expect("emacs is required (development shell)");
        let mut server = Self(server);
        let deadline = Instant::now() + TIMEOUT;
        while !socket.exists() {
            let ended = server.0.try_wait().expect("query emacs");
            if ended.is_some() || Instant::now() >= deadline {
                let messages = std::fs::read(&messages).unwrap_or_default();
                let messages = String::from_utf8_lossy(&messages);
                panic!(
                    "the Emacs server did not start (ended: {ended:?}); its last message: {}",
                    messages.lines().last().unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        server
    }
}

impl Drop for EmacsServer {
    fn drop(&mut self) {
        // This test's own child.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[serial_test::serial(env)]
fn names_and_commands_reach_emacs_unchanged() {
    let fixture = Fixture::new();
    let _server = EmacsServer::start(&fixture);
    let mux = EmacsMultiplexer::new().expect("the backend");
    let pane = "emacs:pane:1".to_string();
    let mut report = Report::default();
    for (about, name) in NAMES {
        let mut check = |what: &str, result: Result<(), String>, answers: &[&str]| {
            if let Err(err) = result {
                report.compare(what, about, "no error", &err);
            }
            for answer in answers {
                report.compare(what, about, name, &fixture.take(answer));
            }
        };
        let text = |err: ah_mux_core::MuxError| err.to_string();
        let opened = mux.open_window(&window(name, None)).map_err(text);
        let window = opened.clone().unwrap_or_default();
        check("open_window", opened.map(drop), &["answer", "buffer"]);
        // The frame is found by its name.
        let focused = mux.focus_window(&window).map_err(text);
        check("focus_window", focused, &["answer"]);
        let listed = mux.list_windows(Some(name)).map(drop).map_err(text);
        check("list_windows", listed, &[]);
        let ran = mux.run_command(&pane, name, &CommandOptions::default()).map_err(text);
        check("run_command", ran, &["answer"]);
        let sent = mux.send_text(&pane, name).map_err(text);
        check("send_text", sent, &["answer"]);
    }
    report.finish();
}
