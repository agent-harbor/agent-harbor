// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the fixture of the tests that prove a task prompt reaches the
//! agent byte for byte through every backend, and never runs in the host
//! shell.
//!
//! A backend starts a pane by handing a command to its terminal (`wezterm cli
//! split-pane -- …`, `tilix --command …`, `tmux split-window … <command>`,
//! …). These tests run no terminal. A stand-in for the terminal's CLI records
//! the arguments the backend gives it ([`InjectionFixture::install_fake_cli`]);
//! the test turns them into the process that terminal would start, following
//! the terminal's documented rule (an argv run as is, a string split by GLib's
//! `g_shell_parse_argv`, a shell command run by `sh -c`), and runs only that
//! process ([`InjectionFixture::run_pane`]). Its command starts a stand-in
//! agent that records the argv and environment it got.
//!
//! The prompts ([`InjectionFixture::prompts`]) are what a manager or a script
//! may write: they hold `$(…)`, backticks, `;`, single quotes and newlines
//! whose commands would create files named `/tmp/PWNED_<n>`. The command
//! line quotes the prompt the way the caller does
//! (`AgentExecutor::shell_escape`, mirrored by [`agent_executor_shell_escape`]).
//! A test asserts that the agent got the prompt as one argument, byte for
//! byte, that environment values with spaces and quotes arrived unchanged,
//! and that no `/tmp/PWNED_<n>` file exists.
//!
//! Every fixture writes one log of its own (named in every assertion
//! message, with its size) and prints nothing while it passes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The variable every test passes to its pane, holding
/// [`InjectionFixture::env_value`].
pub(crate) const INJECTION_ENV_NAME: &str = "AH_MUX_INJECTION_VALUE";

/// How long a pane's process may run before the test gives up on it.
const PANE_TIMEOUT: Duration = Duration::from_secs(60);

/// `AgentExecutor::shell_escape` (crates/ah-core/src/agent_executor.rs), the
/// quoting a task's command line gets from its caller: a word made only of
/// `[A-Za-z0-9._/-]` stays bare, any other is single-quoted with each `'`
/// written as `'\''`.
pub(crate) fn agent_executor_shell_escape(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    if word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// Split `command_line` into an argv the way GLib's `g_shell_parse_argv`
/// does: Tilix splits its `--command` string with it and starts the result
/// with no shell (tilix `source/gx/tilix/terminal/terminal.d`,
/// `ShellUtils.shellParseArgv`).
///
/// A transcription of `tokenize_command_line` and `g_shell_unquote` in
/// glib/gshell.c (<https://gitlab.gnome.org/GNOME/glib/-/blob/main/glib/gshell.c>):
/// blanks and newlines outside quotes separate words; single quotes keep
/// everything literally; in double quotes a backslash escapes only `"`, `\`,
/// a backtick, `$` and a newline; outside quotes a backslash escapes any
/// character and drops a newline; `#` at the start of the line or after a
/// space or a newline starts a comment. Nothing is expanded: no variables, no
/// command substitution, no globbing.
pub(crate) fn glib_shell_parse_argv(command_line: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = command_line.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    // `\\` after an unquoted backslash, `#` in a comment, else the open quote.
    let mut quote: Option<char> = None;
    // Whether an odd number of backslashes precedes the character: an
    // escaped `"` does not close a double-quoted string.
    let mut escaped = false;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        match quote {
            Some('\\') => {
                if c != '\n' {
                    let token = current.get_or_insert_with(String::new);
                    token.push('\\');
                    token.push(c);
                }
                quote = None;
            }
            Some('#') => {
                while index < chars.len() && chars[index] != '\n' {
                    index += 1;
                }
                quote = None;
                if index == chars.len() {
                    break;
                }
            }
            Some(open) => {
                if c == open && !(open == '"' && escaped) {
                    quote = None;
                }
                current.get_or_insert_with(String::new).push(c);
            }
            None => match c {
                '\n' => tokens.extend(current.take()),
                ' ' | '\t' => {
                    if current.as_ref().is_some_and(|token| !token.is_empty()) {
                        tokens.extend(current.take());
                    }
                }
                '\'' | '"' => {
                    current.get_or_insert_with(String::new).push(c);
                    quote = Some(c);
                }
                '\\' => quote = Some('\\'),
                '#' if index == 0 || matches!(chars[index - 1], ' ' | '\n') => quote = Some('#'),
                _ => current.get_or_insert_with(String::new).push(c),
            },
        }
        escaped = chars[index] == '\\' && !escaped;
        index += 1;
    }
    tokens.extend(current.take());
    match quote {
        None | Some('#') => {}
        Some('\\') => return Err("text ended just after a '\\' character".to_string()),
        Some(open) => {
            return Err(format!(
                "text ended before matching quote was found for {open}"
            ));
        }
    }
    if tokens.is_empty() {
        return Err("text was empty (or contained only whitespace)".to_string());
    }
    tokens.iter().map(|token| glib_shell_unquote(token)).collect()
}

/// `g_shell_unquote` of one token of [`glib_shell_parse_argv`].
fn glib_shell_unquote(token: &str) -> Result<String, String> {
    let mut unquoted = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(next) => unquoted.push(next),
            },
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(next) => unquoted.push(next),
                    None => return Err(format!("unmatched quotation mark in {token:?}")),
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.peek() {
                        Some(&next) if matches!(next, '"' | '\\' | '`' | '$' | '\n') => {
                            unquoted.push(next);
                            chars.next();
                        }
                        _ => unquoted.push('\\'),
                    },
                    Some(next) => unquoted.push(next),
                    None => return Err(format!("unmatched quotation mark in {token:?}")),
                }
            },
            _ => unquoted.push(c),
        }
    }
    Ok(unquoted)
}

/// A temporary directory with a stand-in agent and a stand-in terminal CLI,
/// the hostile prompts of one test, and its log. Dropping it removes the
/// directory and any `/tmp/PWNED_<n>` file a failed run left behind.
pub(crate) struct InjectionFixture {
    backend: &'static str,
    dir: tempfile::TempDir,
    log: PathBuf,
    pwned: Vec<PathBuf>,
    prompts: Vec<String>,
    env_value: String,
    /// The tests run the pane's process themselves ([`InjectionFixture::run_pane`])
    /// after the backend call returned; a pane environment launcher
    /// ([`crate::pane_env`]) is kept for that run instead of being waited
    /// for, and removed with the fixture if it never ran.
    _kept_launchers: crate::pane_env::KeptForTest,
}

impl InjectionFixture {
    /// A fixture for `backend` (it names the log and the `/tmp/PWNED_<n>`
    /// files, so parallel tests of different backends never share one).
    pub(crate) fn new(backend: &'static str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("ah-mux-injection-{backend}-"))
            .tempdir()
            .expect("create the fixture directory");
        let unique = format!(
            "{backend}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before the unix epoch")
                .as_nanos()
        );
        let log = std::env::temp_dir().join(format!("ah-mux-injection-{unique}.log"));
        let pwned: Vec<PathBuf> =
            (0..12).map(|n| PathBuf::from(format!("/tmp/PWNED_{unique}_{n}"))).collect();
        for path in &pwned {
            let _ = std::fs::remove_file(path);
        }
        let p = |n: usize| pwned[n].display().to_string();
        let prompts = vec![
            // A single quote, `$(…)`, backticks and `;`, with spaces.
            format!("it's $(touch {}); `touch {}`; done", p(0), p(1)),
            // The same without blanks, so a word split cannot defuse it.
            format!("fix;$(touch${{IFS}}{});`touch${{IFS}}{}`;it's", p(2), p(3)),
            // Several lines, as a real task description has. A shell runs a
            // line once it has read it whole, so a payload on the first line
            // runs even when a later line leaves a quote open.
            format!(
                "line one; $(touch {})\nit's line two\n`touch {}` \\ \"end\"",
                p(4),
                p(5)
            ),
            // The second prompt without its single quote. Where a second
            // pair of single quotes around the command line inverts the
            // caller's quoting, a prompt with a single quote leaves a quote
            // open and the shell refuses the whole line; this one leaves
            // `$(…)` and backticks bare instead, and, having no blank, in
            // the one word a string splitter such as GLib's hands to
            // `bash -c`, which runs them.
            format!(
                "fix;$(touch${{IFS}}{});`touch${{IFS}}{}`;thanks",
                p(8),
                p(9)
            ),
            // Keys a shell's line editor acts on, for the backends that type
            // the command line into a pane's shell. DEL erases the quote
            // before it, so the rest of the line is a command.
            format!("\u{7f}; touch {}; #", p(10)),
            // Ctrl-U erases the line typed so far, and the newline submits
            // what follows it.
            format!("x\u{15}touch {}\n", p(11)),
            // Tab completes, ESC starts a key sequence, Ctrl-W erases a
            // word, and readline reads a byte with the eighth bit set as a
            // Meta key in an ASCII locale (UTF-8 encodes U+0085 as C2 85,
            // Meta-Ctrl-E: shell-expand-line).
            "tab\there, esc\u{1b}[A, ctrl-w\u{17}, é ✓ \u{85}".to_string(),
        ];
        let env_value = format!(
            "two words 'single' \"double\" $(touch {}) `touch {}`; \\ end",
            p(6),
            p(7)
        );

        let fixture = Self {
            backend,
            dir,
            log,
            pwned,
            prompts,
            env_value,
            _kept_launchers: crate::pane_env::KeptForTest::start(),
        };
        std::fs::create_dir_all(fixture.agent_dir()).expect("create the agent directory");
        let records = fixture.dir.path().display().to_string();
        assert!(
            !records.contains('\''),
            "the fixture directory {records} must not hold a single quote"
        );
        // The stand-in agent: it records its arguments (NUL-terminated), the
        // injection variable when set, and its PATH.
        ah_test_process_tree::write_executable(
            fixture.agent_program(),
            format!(
                "#!/bin/sh\n\
                 : > '{records}/agent-argv'\n\
                 if [ \"$#\" -gt 0 ]; then printf '%s\\0' \"$@\" > '{records}/agent-argv'; fi\n\
                 if [ \"${{{INJECTION_ENV_NAME}+set}}\" = set ]; then\n\
                 \x20 printf '%s' \"${INJECTION_ENV_NAME}\" > '{records}/agent-env'\n\
                 fi\n\
                 printf '%s' \"$PATH\" > '{records}/agent-path'\n"
            ),
        )
        .expect("write the stand-in agent");
        fixture.write_log(
            "fixture",
            &format!("dir={records}\nprompts={:?}\n", fixture.prompts),
        );
        fixture
    }

    /// The hostile prompts.
    pub(crate) fn prompts(&self) -> &[String] {
        &self.prompts
    }

    /// Run `check` with the label and text of every prompt, then fail with
    /// the failures of all of them at once, so a red run shows what each
    /// prompt did rather than stopping at the first.
    pub(crate) fn for_each_prompt(&self, check: impl FnMut(&str, &str)) {
        self.for_each_prompt_with(&[], check);
    }

    /// [`InjectionFixture::for_each_prompt`] over the hostile prompts and
    /// then `extra`, prompts aimed at the escaping of one backend.
    pub(crate) fn for_each_prompt_with(&self, extra: &[String], mut check: impl FnMut(&str, &str)) {
        let mut failures = Vec::new();
        for (index, prompt) in self.prompts.iter().chain(extra).enumerate() {
            let label = format!("prompt {index}");
            self.reset_records();
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&label, prompt)));
            if let Err(panic) = outcome {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()))
                    .unwrap_or_else(|| "a panic without a message".to_string());
                failures.push(message);
            }
        }
        assert!(
            failures.is_empty(),
            "[{}] {} of {} prompts failed:\n{}",
            self.backend,
            failures.len(),
            self.prompts.len() + extra.len(),
            failures.join("\n")
        );
    }

    /// Assert that `typed`, the text a backend types into a pane's shell to
    /// run a command, is printable ASCII (U+0020 to U+007E) up to the one
    /// line end that submits it. A line editor inserts such characters as
    /// they are, so the shell parses exactly the typed text, which is what
    /// the tests then run with `sh -c`. Any other character is a key the
    /// editor may act on whatever the quoting (DEL, Ctrl-U, Tab, ESC, a
    /// newline, a byte with the eighth bit set), so `sh -c` would not show
    /// what the pane's shell runs.
    pub(crate) fn assert_typable(&self, label: &str, typed: &str) {
        let line = typed.strip_suffix('\n').or_else(|| typed.strip_suffix('\r')).unwrap_or(typed);
        if let Some(key) = line.chars().find(|c| !(' '..='~').contains(c)) {
            panic!(
                "[{}] {label}: the typed line holds {key:?}, a key the shell's line editor acts \
                 on: {line:?}; {}",
                self.backend,
                self.log_status()
            );
        }
    }

    /// An environment value with blanks, quotes, `$(…)` and a backtick.
    pub(crate) fn env_value(&self) -> &str {
        &self.env_value
    }

    /// The pane environment every test passes: [`INJECTION_ENV_NAME`] set to
    /// [`InjectionFixture::env_value`].
    pub(crate) fn pane_env(&self) -> Vec<(&'static str, &str)> {
        vec![(INJECTION_ENV_NAME, self.env_value())]
    }

    /// The fixture directory (the stand-ins and their records).
    pub(crate) fn dir(&self) -> &Path {
        self.dir.path()
    }

    fn agent_dir(&self) -> PathBuf {
        self.dir.path().join("agent")
    }

    /// The stand-in agent program.
    pub(crate) fn agent_program(&self) -> PathBuf {
        self.agent_dir().join("stub-agent")
    }

    /// The command line a caller gives the backend to start the agent with
    /// `prompt`: the agent program and the prompt, each quoted as
    /// `AgentExecutor::shell_escape` quotes it.
    pub(crate) fn agent_command(&self, prompt: &str) -> String {
        format!(
            "{} {}",
            agent_executor_shell_escape(&self.agent_program().to_string_lossy()),
            agent_executor_shell_escape(prompt)
        )
    }

    /// The directory of the stand-in terminal CLIs. Its name holds a blank
    /// and a single quote, so the `PATH` a backend hands to its pane does
    /// too.
    pub(crate) fn fake_cli_dir(&self) -> PathBuf {
        self.dir.path().join("terminal bin 'q'")
    }

    /// Write a stand-in for the terminal CLI `name`, which records every
    /// call (its argument count on a line, then each argument NUL-terminated)
    /// and then runs `script_body` (to print what the backend reads back),
    /// and put its directory first on `PATH`.
    ///
    /// Changes the process environment: call it only from a
    /// `#[serial_test::serial(env)]` test, which restores the environment
    /// through the returned snapshot.
    pub(crate) fn install_fake_cli(
        &self,
        name: &str,
        script_body: &str,
    ) -> crate::test_env::EnvSnapshot {
        let snapshot = crate::test_env::EnvSnapshot::take();
        let bin = self.fake_cli_dir();
        std::fs::create_dir_all(&bin).expect("create the stand-in CLI directory");
        let records = self.dir.path().display().to_string();
        ah_test_process_tree::write_executable(
            bin.join(name),
            format!(
                "#!/bin/sh\n\
                 {{ printf '%s\\n' \"$#\"; if [ \"$#\" -gt 0 ]; then printf '%s\\0' \"$@\"; fi; }} \
                 >> '{records}/cli-calls'\n\
                 {script_body}\n"
            ),
        )
        .expect("write the stand-in terminal CLI");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut entries = vec![bin];
        entries.extend(std::env::split_paths(&path));
        std::env::set_var(
            "PATH",
            std::env::join_paths(entries).expect("join the PATH entries"),
        );
        snapshot
    }

    /// The calls the stand-in terminal CLI recorded, oldest first.
    pub(crate) fn cli_calls(&self) -> Vec<Vec<String>> {
        let bytes = std::fs::read(self.dir.path().join("cli-calls")).unwrap_or_default();
        let mut calls = Vec::new();
        let mut rest = &bytes[..];
        while let Some(newline) = rest.iter().position(|&byte| byte == b'\n') {
            let count: usize = String::from_utf8_lossy(&rest[..newline])
                .parse()
                .unwrap_or_else(|_| panic!("a malformed call record; {}", self.log_status()));
            rest = &rest[newline + 1..];
            let mut call = Vec::with_capacity(count);
            for _ in 0..count {
                let end = rest
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or_else(|| panic!("a truncated call record; {}", self.log_status()));
                call.push(String::from_utf8_lossy(&rest[..end]).into_owned());
                rest = &rest[end + 1..];
            }
            calls.push(call);
        }
        self.write_log("terminal CLI calls", &format!("{calls:#?}\n"));
        calls
    }

    /// Forget what the stand-ins recorded, and remove any `/tmp/PWNED_<n>`
    /// file, before the next prompt: a failure then names only the files
    /// that prompt's run created.
    pub(crate) fn reset_records(&self) {
        for name in ["cli-calls", "agent-argv", "agent-env", "agent-path"] {
            let _ = std::fs::remove_file(self.dir.path().join(name));
        }
        for path in &self.pwned {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Run `argv`, the process the terminal would start for the pane, the way
    /// the terminal starts it: no shell, in the fixture directory, with
    /// standard input closed, from a minimal environment (the terminal's
    /// own, not the test's) plus `pane_env` (variables the terminal itself
    /// sets for the pane, such as tmux's `-e`).
    pub(crate) fn run_pane(&self, label: &str, argv: &[String], pane_env: &[(String, String)]) {
        assert!(
            !argv.is_empty(),
            "{label}: an empty pane argv; {}",
            self.log_status()
        );
        self.write_log(&format!("{label}: pane argv"), &format!("{argv:#?}\n"));
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]).current_dir(self.dir.path()).env_clear();
        command.env("PATH", "/usr/bin:/bin");
        if let Some(home) = std::env::var_os("HOME") {
            command.env("HOME", home);
        }
        for (name, value) in pane_env {
            command.env(name, value);
        }
        let result = crate::utils::command_output_with_timeout(command, None, PANE_TIMEOUT);
        let report = match &result {
            Ok(output) => format!(
                "status={}\nstdout={}\nstderr={}\n",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            Err(error) => format!("error={error}\n"),
        };
        self.write_log(&format!("{label}: pane process"), &report);
    }

    /// Assert that the stand-in agent ran once with exactly `[prompt]` as
    /// its arguments; with `expect_env`, that it got
    /// [`InjectionFixture::env_value`] unchanged; with `expect_path`, that
    /// its `PATH` was exactly that; and that no `/tmp/PWNED_<n>` file exists.
    pub(crate) fn assert_agent_got(
        &self,
        label: &str,
        prompt: &str,
        expect_env: bool,
        expect_path: Option<&str>,
    ) {
        let read = |name: &str| std::fs::read(self.dir.path().join(name)).ok();
        let argv = read("agent-argv");
        let env = read("agent-env");
        let path = read("agent-path");
        self.write_log(
            &format!("{label}: agent records"),
            &format!(
                "argv={:?}\nenv={:?}\npath={:?}\n",
                argv.as_deref().map(String::from_utf8_lossy),
                env.as_deref().map(String::from_utf8_lossy),
                path.as_deref().map(String::from_utf8_lossy)
            ),
        );
        self.assert_nothing_injected(label);
        let argv = argv.unwrap_or_else(|| {
            panic!(
                "[{}] {label}: the agent never ran; {}",
                self.backend,
                self.log_status()
            )
        });
        let mut expected = prompt.as_bytes().to_vec();
        expected.push(0);
        assert!(
            argv == expected,
            "[{}] {label}: the agent did not get the prompt as one argument, byte for byte: \
             got {:?}, want {:?}; {}",
            self.backend,
            String::from_utf8_lossy(&argv),
            prompt,
            self.log_status()
        );
        if expect_env {
            assert_eq!(
                env.as_deref().map(String::from_utf8_lossy).as_deref(),
                Some(self.env_value()),
                "[{}] {label}: the environment value did not arrive unchanged; {}",
                self.backend,
                self.log_status()
            );
        }
        if let Some(expected_path) = expect_path {
            assert_eq!(
                path.as_deref().map(String::from_utf8_lossy).as_deref(),
                Some(expected_path),
                "[{}] {label}: the agent's PATH is not the caller's; {}",
                self.backend,
                self.log_status()
            );
        }
    }

    /// Assert that no command a prompt or a value carried has run: none of
    /// the `/tmp/PWNED_<n>` files exists.
    pub(crate) fn assert_nothing_injected(&self, label: &str) {
        let created: Vec<&PathBuf> = self.pwned.iter().filter(|path| path.exists()).collect();
        self.write_log(
            &format!("{label}: injected files"),
            &format!("{created:?}\n"),
        );
        assert!(
            created.is_empty(),
            "[{}] {label}: a prompt or value ran a command in the host shell, creating {created:?}; {}",
            self.backend,
            self.log_status()
        );
    }

    /// Append `body` under `heading` to this fixture's log.
    pub(crate) fn write_log(&self, heading: &str, body: &str) {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log)
        {
            let _ = writeln!(file, "== {heading}\n{body}");
        }
    }

    /// The log's path and size, for an assertion message.
    pub(crate) fn log_status(&self) -> String {
        let size = std::fs::metadata(&self.log).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {}, size: {size} bytes", self.log.display())
    }
}

impl Drop for InjectionFixture {
    fn drop(&mut self) {
        for path in &self.pwned {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The words of `call` after its first `--`: the program and arguments a
/// terminal CLI is told to start (`wezterm cli split-pane -- …`).
pub(crate) fn words_after_double_dash(call: &[String]) -> Option<Vec<String>> {
    let position = call.iter().position(|word| word == "--")?;
    Some(call[position + 1..].to_vec())
}

/// The value of option `name` in `call` (`--command <value>`).
pub(crate) fn option_value(call: &[String], name: &str) -> Option<String> {
    let position = call.iter().position(|word| word == name)?;
    call.get(position + 1).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The GLib model splits the forms the backends produce as GLib does:
    /// quotes of both kinds, escapes, comments, and no expansion.
    #[test]
    #[serial_test::parallel(env)]
    fn glib_shell_parse_argv_follows_gshell() {
        let parse = |line: &str| glib_shell_parse_argv(line).expect(line);
        assert_eq!(parse("a b\tc\nd"), ["a", "b", "c", "d"]);
        assert_eq!(parse("'it'\\''s' x"), ["it's", "x"]);
        assert_eq!(parse("\"a \\\"b\\\" \\$c \\q\""), ["a \"b\" $c \\q"]);
        assert_eq!(parse("a\\ b \\'c"), ["a b", "'c"]);
        assert_eq!(parse("a #comment\nb"), ["a", "b"]);
        assert_eq!(parse("a#b"), ["a#b"]);
        assert_eq!(parse("$(touch x) `y` ;"), ["$(touch", "x)", "`y`", ";"]);
        assert_eq!(parse("'' x"), ["", "x"]);
        assert!(glib_shell_parse_argv("'open").is_err());
        assert!(glib_shell_parse_argv("trailing\\").is_err());
        assert!(glib_shell_parse_argv("  ").is_err());
    }

    /// The mirror of `AgentExecutor::shell_escape` leaves safe words bare and
    /// single-quotes every other.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_executor_shell_escape_matches_the_caller() {
        assert_eq!(
            agent_executor_shell_escape("/abs/ah-1.0_x"),
            "/abs/ah-1.0_x"
        );
        assert_eq!(agent_executor_shell_escape(""), "''");
        assert_eq!(agent_executor_shell_escape("it's"), "'it'\\''s'");
        assert_eq!(agent_executor_shell_escape("a b"), "'a b'");
    }
}
