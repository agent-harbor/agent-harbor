// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Secret prompts do not echo (CRED-AREQ11, `specs/Credential-Automation.md`
//! § The Vault Passphrase on a Device → Secret prompts, and
//! `specs/CLI/credentials.md` § Secret prompts; milestone VP1 of
//! `milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`).
//!
//! The real `ah` binary runs with a new pseudo-terminal as its stdin, stderr
//! and controlling terminal (stdout stays a pipe, so what it prints there is
//! told apart from what the terminal shows). The test types at the prompt as
//! an operator would, Enter being the carriage return a terminal sends, and
//! then checks what the terminal displayed and the terminal's settings once
//! `ah` has exited. Ctrl-C is the byte the terminal turns into `SIGINT` for
//! `ah`'s process group, as at a real terminal.
//!
//! Every store is a temporary `AH_HOME` with its own `HOME` and XDG
//! directories (CRED-AREQ10): nothing reads or writes this machine's
//! credential store, vault, passphrase file or keyring
//! (`AH_DISABLE_KEYCHAIN_FALLBACK`, no session bus), and the passphrase
//! sources of the environment (`AH_VAULT_PASSPHRASE`,
//! `AH_VAULT_PASSPHRASE_FILE`, a systemd credentials directory) are removed
//! unless a step sets one on purpose. Commands that would reach a daemon get
//! a private namespace under the store (`common/private_daemon.rs`).
//!
//! No mocks: the prompts, the vault and the legacy encrypted accounts are the
//! real code, against real files.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_credentials::config::CredentialsConfig;
use ah_credentials::storage::{save_registry, write_account_credentials};
use ah_credentials::types::{Account, AccountRegistry, AgentSoftware};
use ah_process_output::ReliableOutput as _;

/// The vault passphrase of the stores these tests create. Distinctive, so
/// finding any part of it in the terminal output means it was echoed.
const VAULT_PASSPHRASE: &str = "Pty-Vault-Passphrase-7f3a91";

/// How long one step of a terminal session may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(60);

/// How long to wait for a prompt to turn the echo off before typing anyway
/// (and letting the assertions say what the terminal then showed).
const ECHO_OFF_WAIT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A retained per-test log; its path and size are printed when the test
/// fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!(
            "credentials-secret-prompts-{name}-{}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open log");
        writeln!(file, "{}", text.as_ref()).expect("append log");
    }

    #[track_caller]
    fn check(&self, ok: bool, what: impl AsRef<str>) {
        self.line(format!(
            "check {}: {}",
            if ok { "ok" } else { "FAILED" },
            what.as_ref()
        ));
        assert!(ok, "{} (log: {})", what.as_ref(), self.path.display());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// One step an operator takes at the terminal.
enum Step<'a> {
    /// Wait until the terminal shows this text.
    WaitFor(&'a str),
    /// Wait (at most [`ECHO_OFF_WAIT`]) until the terminal's echo is off.
    WaitForEchoOff,
    /// Type these bytes.
    Type(&'a [u8]),
    /// Let the terminal settle: whatever it echoes is read by then. Ctrl-C
    /// discards output the terminal has not yet delivered (`NOFLSH` unset),
    /// so without a pause an echo would be dropped before the test saw it.
    Pause(Duration),
}

/// What `ah` run on a terminal did.
struct PtyRun {
    status: ExitStatus,
    /// Everything the terminal displayed: what `ah` wrote to stderr, and the
    /// echo of what was typed, if any.
    terminal: String,
    stdout: String,
    /// Whether the echo was off at each [`Step::WaitForEchoOff`].
    echo_went_off: Vec<bool>,
    /// The terminal's `ECHO` flag after `ah` exited.
    echo_on_after: bool,
}

/// A temporary credential store and the namespace of every `ah` run on it.
struct Store {
    _dir: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
    daemon: private_daemon::PrivateDaemon,
}

impl Store {
    fn new() -> Self {
        // Short paths under /tmp: a daemon socket path must fit `SUN_LEN`.
        let dir = tempfile::Builder::new().prefix("ah-sp-").tempdir_in("/tmp").expect("tempdir");
        let ah_home = dir.path().join("a");
        let home = dir.path().join("h");
        std::fs::create_dir_all(ah_home.join("credentials")).expect("credentials dir");
        std::fs::create_dir_all(&home).expect("home");
        let daemon = private_daemon::PrivateDaemon::new(&ah_home);
        Self {
            _dir: dir,
            ah_home,
            home,
            daemon,
        }
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.ah_home.join("credentials")),
            ..Default::default()
        }
    }

    /// `ah <args>` in this store's namespace, with no passphrase source in
    /// the environment.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        command
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.ah_home.join("browser-profiles"),
            )
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env("AH_DAEMON_INPROC", "1")
            .env("NO_COLOR", "1")
            .env_remove("AH_VAULT_PASSPHRASE")
            .env_remove("AH_VAULT_PASSPHRASE_FILE")
            .env_remove("AH_TOTP_SECRET")
            .env_remove("CREDENTIALS_DIRECTORY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("RUST_LOG")
            .env_remove("TMUX")
            .args(args);
        command
    }

    /// `ah <args>` with `stdin` piped in (an empty stdin when `None`):
    /// `(success, stdout, stderr)`.
    fn run(&self, log: &TestLog, args: &[&str], stdin: Option<&[u8]>) -> (bool, String, String) {
        let mut command = self.command(args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = match stdin {
            None => command.stdin(Stdio::null()).reliable_output().expect("run ah"),
            Some(bytes) => {
                command.stdin(Stdio::piped());
                let mut child = command.spawn().expect("spawn ah");
                let mut pipe = child.stdin.take().expect("stdin");
                pipe.write_all(bytes).expect("write stdin");
                drop(pipe);
                ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(child)
                    .expect("wait for ah")
            }
        };
        let result = (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        );
        log.line(format!(
            "ah {} (stdin {:?}): success={}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            stdin.map(String::from_utf8_lossy),
            result.0,
            result.1,
            result.2
        ));
        result
    }

    /// Create this store's vault with [`VAULT_PASSPHRASE`].
    fn init_vault(&self, log: &TestLog) {
        let (ok, _, _) = self.run(
            log,
            &[
                "credentials",
                "init",
                "--device-name",
                "secret-prompt-test",
                "--passphrase",
                VAULT_PASSPHRASE,
            ],
            None,
        );
        log.check(ok, "`ah credentials init` creates the vault");
    }

    /// Register a plaintext (not encrypted) Codex account `name`, for the
    /// legacy `encrypt` prompt.
    fn add_plain_account(&self, name: &str) {
        let config = self.config();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let account = Account::new(name.to_string(), AgentSoftware::Codex);
            let mut registry = AccountRegistry::new();
            registry.add_account(account.clone());
            save_registry(&config, &registry).await.expect("save the registry");
            write_account_credentials(
                &config,
                &account,
                &serde_json::json!({ "api_key": "fixture-not-a-real-key" }),
                None,
                None,
            )
            .await
            .expect("write the plaintext credential");
        });
    }

    /// Run `ah <args>` with a new pseudo-terminal as its stdin, stderr and
    /// controlling terminal (stdout piped), take `steps`, and wait for it to
    /// exit. `env` is added to [`Store::command`]'s environment.
    fn on_pty(&self, log: &TestLog, args: &[&str], env: &[(&str, &str)], steps: &[Step]) -> PtyRun {
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let slave_path = nix::unistd::ttyname(&pty.slave).expect("the terminal's name");
        let slave = std::fs::File::from(pty.slave);
        let mut command = self.command(args);
        for (name, value) in env {
            command.env(name, value);
        }
        command
            .stdin(Stdio::from(slave.try_clone().expect("dup")))
            .stderr(Stdio::from(slave.try_clone().expect("dup")))
            .stdout(Stdio::piped());
        // SAFETY: only async-signal-safe calls between fork and exec: a new
        // session, whose controlling terminal becomes the pseudo-terminal on
        // stdin, so the terminal's Ctrl-C reaches `ah` as `SIGINT`.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().expect("spawn ah on a pty");
        drop(command);
        drop(slave);

        let mut master = std::fs::File::from(pty.master);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let reader = {
            let shown = shown.clone();
            let mut master = master.try_clone().expect("dup");
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                // EIO once the last slave descriptor is closed.
                while let Ok(n) = master.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    shown.lock().expect("lock").extend_from_slice(&buffer[..n]);
                }
            })
        };
        let mut stdout_pipe = child.stdout.take().expect("stdout");
        let stdout_reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout_pipe.read_to_string(&mut text);
            text
        });

        let shown_text = |shown: &Arc<Mutex<Vec<u8>>>| {
            String::from_utf8_lossy(&shown.lock().expect("lock")).into_owned()
        };
        let mut echo_went_off = Vec::new();
        for step in steps {
            match step {
                Step::WaitFor(text) => {
                    let deadline = Instant::now() + STEP_TIMEOUT;
                    while !shown_text(&shown).contains(text) {
                        if Instant::now() > deadline || child.try_wait().expect("wait").is_some() {
                            let _ = child.kill();
                            let _ = child.wait();
                            log.line(format!("terminal so far:\n{}", shown_text(&shown)));
                            panic!(
                                "the terminal never showed {text:?} (log: {})",
                                log.path.display()
                            );
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                Step::WaitForEchoOff => {
                    let deadline = Instant::now() + ECHO_OFF_WAIT;
                    let mut off = !echo_flag(&master);
                    while !off && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                        off = !echo_flag(&master);
                    }
                    echo_went_off.push(off);
                }
                Step::Type(bytes) => master.write_all(bytes).expect("type at the terminal"),
                Step::Pause(duration) => std::thread::sleep(*duration),
            }
        }

        let deadline = Instant::now() + STEP_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait") {
                break status;
            }
            if Instant::now() > deadline {
                // Only the child this test started.
                let _ = child.kill();
                let status = child.wait().expect("reap");
                log.line(format!("terminal:\n{}", shown_text(&shown)));
                panic!("ah did not exit: {status:?} (log: {})", log.path.display());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let stdout = stdout_reader.join().expect("stdout");
        reader.join().expect("reader");
        // The terminal's settings as the next program on it finds them: open
        // it again, now that `ah` is gone, and read its flags.
        let echo_on_after = {
            let reopened = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(&slave_path)
                .expect("reopen the terminal");
            nix::sys::termios::tcgetattr(&reopened)
                .expect("tcgetattr")
                .local_flags
                .contains(nix::sys::termios::LocalFlags::ECHO)
        };
        drop(master);
        let terminal = shown_text(&shown);
        log.line(format!(
            "ah {} (on a pty): {status:?} (signal {:?})\nstdout:\n{stdout}\nterminal:\n{terminal}\n\
             echo went off: {echo_went_off:?}; echo on after: {echo_on_after}",
            args.join(" "),
            status.signal(),
        ));
        PtyRun {
            status,
            terminal,
            stdout,
            echo_went_off,
            echo_on_after,
        }
    }
}

/// The `ECHO` flag of the terminal whose master side is `master` (a
/// pseudo-terminal's mode requests on the master act on the terminal, on
/// Linux and the BSDs alike).
fn echo_flag(master: &std::fs::File) -> bool {
    nix::sys::termios::tcgetattr(master)
        .expect("tcgetattr")
        .local_flags
        .contains(nix::sys::termios::LocalFlags::ECHO)
}

/// Whether `haystack` shows `secret` or a recognisable part of it.
fn shows(haystack: &str, secret: &str) -> bool {
    let tail = &secret[secret.len().saturating_sub(8)..];
    haystack.contains(secret) || haystack.contains(tail)
}

// ---------------------------------------------------------------------------
// The vault passphrase
// ---------------------------------------------------------------------------

/// CRED-AREQ11 at the VAULT UNLOCK ORDER's prompt (step 5): the passphrase
/// typed at `ah credentials unlock` on a terminal is not shown, the vault
/// unlocks, and the terminal echoes again once `ah` has exited. A wrong
/// passphrase typed the same way is refused, so "it unlocked" means the typed
/// passphrase arrived intact.
#[test]
fn vault_passphrase_typed_on_a_terminal_is_not_echoed_and_unlocks() {
    let log = TestLog::new("vault_passphrase_typed_on_a_terminal_is_not_echoed_and_unlocks");
    let store = Store::new();
    store.init_vault(&log);

    let mut typed = VAULT_PASSPHRASE.as_bytes().to_vec();
    typed.push(b'\r');
    let run = store.on_pty(
        &log,
        &["credentials", "unlock"],
        &[],
        &[
            Step::WaitFor("Vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(&typed),
        ],
    );
    log.check(
        !shows(&run.terminal, VAULT_PASSPHRASE),
        "the typed passphrase does not appear on the terminal",
    );
    log.check(
        !shows(&run.stdout, VAULT_PASSPHRASE),
        "the passphrase is not written to stdout",
    );
    log.check(
        !run.stdout.contains("Vault passphrase"),
        "the prompt goes to the terminal (stderr), not stdout",
    );
    log.check(run.status.success(), "`ah credentials unlock` succeeds");
    log.check(
        run.echo_went_off == [true],
        "the echo was off while the passphrase was typed",
    );
    log.check(
        run.echo_on_after,
        "the terminal echoes again after `ah` exited",
    );

    // Negative control: the same prompt with a wrong passphrase fails.
    let run = store.on_pty(
        &log,
        &["credentials", "unlock"],
        &[],
        &[
            Step::WaitFor("Vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(b"not-the-vault-passphrase\r"),
        ],
    );
    log.check(!run.status.success(), "a wrong passphrase does not unlock");
    log.check(
        !run.terminal.contains("not-the-vault-passphrase"),
        "a wrong passphrase is not shown either",
    );
    log.check(
        run.echo_on_after,
        "the terminal echoes after a failed unlock",
    );
}

/// Ctrl-C at the vault prompt ends `ah` and leaves the terminal echoing; the
/// half-typed passphrase was never shown.
#[test]
fn ctrl_c_at_the_vault_prompt_leaves_the_echo_on() {
    let log = TestLog::new("ctrl_c_at_the_vault_prompt_leaves_the_echo_on");
    let store = Store::new();
    store.init_vault(&log);

    let run = store.on_pty(
        &log,
        &["credentials", "unlock"],
        &[],
        &[
            Step::WaitFor("Vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(b"half-typed-7f3a91"),
            Step::Pause(Duration::from_millis(500)),
            // VINTR: the terminal sends SIGINT to `ah`'s process group.
            Step::Type(b"\x03"),
        ],
    );
    log.check(
        !run.status.success(),
        "Ctrl-C ends the command without unlocking",
    );
    log.check(
        run.status.signal() == Some(libc::SIGINT) || run.status.code().is_some_and(|c| c != 0),
        "`ah` ended by the SIGINT, or failed because of it",
    );
    log.check(
        !run.terminal.contains("half-typed-7f3a91"),
        "the half-typed passphrase was not shown",
    );
    log.check(
        run.echo_went_off == [true],
        "the echo was off at the prompt",
    );
    log.check(run.echo_on_after, "the terminal echoes again after Ctrl-C");
}

/// A piped stdin still supplies the vault passphrase (CRED-AREQ11: "the same
/// command with the secret piped on stdin succeeds"), with only its line
/// terminator removed: a passphrase with leading and trailing spaces unlocks
/// when piped with `\r\n`, and the same passphrase without its spaces does
/// not.
#[test]
fn piped_vault_passphrase_unlocks_with_only_the_line_terminator_removed() {
    let log = TestLog::new("piped_vault_passphrase_unlocks_with_only_the_line_terminator_removed");
    let store = Store::new();
    let spaced = "  spaced vault passphrase  ";
    let (ok, _, _) = store.run(
        &log,
        &[
            "credentials",
            "init",
            "--device-name",
            "piped",
            "--passphrase",
            spaced,
        ],
        None,
    );
    log.check(ok, "`ah credentials init` creates the vault");

    for terminator in ["\n", "\r\n"] {
        let piped = format!("{spaced}{terminator}");
        let (ok, stdout, _) = store.run(&log, &["credentials", "unlock"], Some(piped.as_bytes()));
        log.check(
            ok,
            format!("the piped passphrase ending in {terminator:?} unlocks"),
        );
        log.check(
            !stdout.contains(spaced.trim()),
            "the passphrase is not echoed to stdout",
        );
    }
    let (ok, _, stderr) = store.run(
        &log,
        &["credentials", "unlock"],
        Some(format!("{}\n", spaced.trim()).as_bytes()),
    );
    log.check(!ok, "the passphrase without its spaces does not unlock");
    log.check(
        !stderr.contains(spaced.trim()),
        "the refusal does not quote the passphrase",
    );
    let (ok, _, stderr) = store.run(&log, &["credentials", "unlock"], Some(b""));
    log.check(!ok, "an empty stdin does not unlock");
    log.check(
        stderr.contains("no vault passphrase provided"),
        "an empty answer is reported as no passphrase",
    );
}

// ---------------------------------------------------------------------------
// Other secret prompts
// ---------------------------------------------------------------------------

/// The passphrase of a legacy encrypted account (`ah credentials encrypt`,
/// formerly the echoing `maybe_prompt_passphrase`) typed on a terminal: not
/// shown, and it encrypts the account under exactly what was typed, so
/// `decrypt` with that passphrase opens it.
#[test]
fn encrypted_account_passphrase_typed_on_a_terminal_is_not_echoed() {
    let log = TestLog::new("encrypted_account_passphrase_typed_on_a_terminal_is_not_echoed");
    let store = Store::new();
    store.add_plain_account("pty-account");
    let passphrase = "Pty-Account-Passphrase-c81d2e";

    let mut typed = passphrase.as_bytes().to_vec();
    typed.push(b'\r');
    let run = store.on_pty(
        &log,
        &["credentials", "encrypt", "pty-account"],
        &[],
        &[
            Step::WaitFor("Encryption passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(&typed),
        ],
    );
    log.check(
        !shows(&run.terminal, passphrase),
        "the typed passphrase is not shown",
    );
    log.check(!shows(&run.stdout, passphrase), "nor written to stdout");
    log.check(run.status.success(), "`ah credentials encrypt` succeeds");
    log.check(
        run.echo_went_off == [true],
        "the echo was off at the prompt",
    );
    log.check(run.echo_on_after, "the terminal echoes again afterwards");

    let (ok, _, _) = store.run(
        &log,
        &[
            "credentials",
            "decrypt",
            "pty-account",
            "--passphrase",
            passphrase,
        ],
        None,
    );
    log.check(
        ok,
        "the passphrase typed at the prompt decrypts the account",
    );
}

/// The same prompt with the passphrase piped: only the line terminator is
/// removed. (`maybe_prompt_passphrase` used to trim all trailing whitespace,
/// so the account was encrypted under a different passphrase than given.)
#[test]
fn piped_encrypted_account_passphrase_keeps_its_spaces() {
    let log = TestLog::new("piped_encrypted_account_passphrase_keeps_its_spaces");
    let store = Store::new();
    store.add_plain_account("piped-account");
    let passphrase = " piped account passphrase \t";

    let (ok, stdout, stderr) = store.run(
        &log,
        &["credentials", "encrypt", "piped-account"],
        Some(format!("{passphrase}\r\n").as_bytes()),
    );
    log.check(ok, "`ah credentials encrypt` accepts the piped passphrase");
    log.check(
        !stdout.contains(passphrase.trim()) && !stderr.contains(passphrase.trim()),
        "the piped passphrase is never written out",
    );
    let (ok, _, _) = store.run(
        &log,
        &[
            "credentials",
            "decrypt",
            "piped-account",
            "--passphrase",
            passphrase.trim(),
        ],
        None,
    );
    log.check(
        !ok,
        "the passphrase without its whitespace does not decrypt",
    );
    let (ok, _, _) = store.run(
        &log,
        &[
            "credentials",
            "decrypt",
            "piped-account",
            "--passphrase",
            passphrase,
        ],
        None,
    );
    log.check(ok, "the passphrase exactly as piped decrypts the account");
}

/// A Codex credential JSON pasted at `ah credentials mint --from-stdin` on a
/// terminal: a document of several lines, read without echo up to
/// end-of-input (Ctrl-D). None of its tokens is shown, and the mint succeeds,
/// so the whole document arrived (a partial one is not valid JSON).
#[test]
fn credential_json_pasted_at_mint_from_stdin_is_not_echoed() {
    let log = TestLog::new("credential_json_pasted_at_mint_from_stdin_is_not_echoed");
    let store = Store::new();
    let refresh = "Pty-Mint-Refresh-5b07e4";
    let access = "Pty-Mint-Access-93c1aa";
    let pasted = format!(
        "{{\r  \"OPENAI_API_KEY\": null,\r  \"tokens\": {{\"id_token\": \"pty-mint-id\", \
         \"access_token\": \"{access}\",\r    \"refresh_token\": \"{refresh}\", \
         \"account_id\": \"pty-mint-account\"}},\r  \"last_refresh\": \"2026-10-01T00:00:00Z\"\r}}\r"
    );

    let run = store.on_pty(
        &log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "pty-minted",
            "--from-stdin",
        ],
        &[],
        &[
            Step::WaitFor("credential JSON"),
            Step::WaitForEchoOff,
            Step::Type(pasted.as_bytes()),
            // VEOF at the start of a line: the end of the pasted document.
            Step::Type(b"\x04"),
        ],
    );
    for secret in [refresh, access] {
        log.check(
            !shows(&run.terminal, secret),
            format!("the pasted token {secret} is not shown"),
        );
        log.check(
            !shows(&run.stdout, secret),
            format!("the pasted token {secret} is not written to stdout"),
        );
    }
    log.check(
        run.status.success(),
        "`ah credentials mint --from-stdin` accepts the pasted JSON",
    );
    log.check(
        run.echo_went_off == [true],
        "the echo was off while the JSON was pasted",
    );
    log.check(run.echo_on_after, "the terminal echoes again afterwards");
}

/// The TOTP seed of `ah credentials 2fa add-totp` typed on a terminal (the
/// vault passphrase comes from the environment): not shown, and enrolled.
#[test]
fn totp_seed_typed_on_a_terminal_is_not_echoed() {
    let log = TestLog::new("totp_seed_typed_on_a_terminal_is_not_echoed");
    let store = Store::new();
    store.init_vault(&log);
    // RFC 6238's test seed ("12345678901234567890"), in Base32.
    let seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    let mut typed = seed.as_bytes().to_vec();
    typed.push(b'\r');
    let run = store.on_pty(
        &log,
        &[
            "credentials",
            "2fa",
            "add-totp",
            "pty-account",
            "--label",
            "main",
        ],
        &[("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE)],
        &[
            Step::WaitFor("TOTP seed (Base32): "),
            Step::WaitForEchoOff,
            Step::Type(&typed),
        ],
    );
    log.check(!shows(&run.terminal, seed), "the typed seed is not shown");
    log.check(!shows(&run.stdout, seed), "nor written to stdout");
    log.check(
        run.status.success(),
        "`ah credentials 2fa add-totp` succeeds",
    );
    log.check(
        run.echo_went_off == [true],
        "the echo was off at the prompt",
    );
    log.check(run.echo_on_after, "the terminal echoes again afterwards");
}
