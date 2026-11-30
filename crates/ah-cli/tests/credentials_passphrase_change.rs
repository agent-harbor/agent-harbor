// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials passphrase change` (CRED-AREQ12; `specs/CLI/credentials.md`
//! § ah credentials passphrase change, `specs/Credential-Automation.md` § The
//! Vault Passphrase on a Device → Changing the passphrase; milestone VP2 of
//! `milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`).
//!
//! Every test drives the real `ah` binary against a temporary `AH_HOME` store
//! of its own, created with the real `ah credentials init` and filled with the
//! real commands: a Claude setup token minted with `mint --from-stdin` and
//! sealed into the vault, a TOTP factor enrolled with `2fa add-totp`, and two
//! accounts encrypted at rest with `encrypt`, one under the vault passphrase
//! and one under another passphrase. Each store has its own `HOME` and XDG
//! directories (CRED-AREQ10): nothing reads or writes this machine's
//! credential store, vault, passphrase file or keyring, and the passphrase
//! sources of the environment (`AH_VAULT_PASSPHRASE`,
//! `AH_VAULT_PASSPHRASE_FILE`, a systemd credentials directory) are removed
//! unless a step sets one on purpose. Commands that would reach a daemon get a
//! private namespace under the store (`common/private_daemon.rs`).
//!
//! What is checked after a change is read back by the real code: the vault
//! is unlocked by `ah credentials unlock`, and the sealed object, the factor
//! and the encrypted credentials are opened by `ah_vault`, `ah_credentials`'
//! factor store and its credential reader (in this process, against the
//! store's files, since no `ah` command prints a sealed secret), and by
//! `ah credentials decrypt`.
//!
//! Interruptions: a debug build of `ah` reads `AH_TEST_PASSPHRASE_CHANGE_FAULT`
//! (`crates/ah-cli/src/credentials/passphrase_change.rs`, compiled out of a
//! release build): `fail:<stage>` makes the change fail at that stage as a
//! write error would, and `pause:<stage>` makes it wait there so that the test
//! kills it with `SIGKILL` (the `ah` process this test spawned, by its own
//! `Child` handle) as a crash or a power loss would. That seam is the only
//! stand-in: the failure it injects goes through the same rollback path as a
//! real write error, and the kill is a real kill.
//!
//! One file under test is written by the test rather than by a command: the
//! pending device enrollment (`vault/pending-enrollment.json`), sealed with
//! the real `ah_vault` types. Posting a real one needs a server's enrollment
//! relay; the command's refusal depends only on the file being there.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_credentials::config::CredentialsConfig;
use ah_credentials::storage::{load_registry, save_registry, write_account_credentials};
use ah_credentials::types::{Account, AgentSoftware};
use ah_process_output::ReliableOutput as _;

/// The passphrase the stores are created with. Distinctive, so finding any
/// part of it in the terminal output means it was echoed.
const OLD: &str = "Old-Vault-Passphrase-4c1d0e";
/// The passphrase the tests change to.
const NEW: &str = "New-Vault-Passphrase-9e2b7a";
/// A passphrase that is neither.
const OTHER: &str = "Another-Passphrase-77a0f3";

/// The account whose Claude setup token is minted and sealed.
const SEALED_ACCOUNT: &str = "sealed-acc";
/// The account with an enrolled TOTP factor.
const FACTOR_ACCOUNT: &str = "factor-acc";
/// The factor's label.
const FACTOR_LABEL: &str = "main";
/// RFC 6238's test seed ("12345678901234567890"), in Base32.
const SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// The account encrypted at rest under the vault passphrase.
const ENC_ACCOUNT: &str = "enc-acc";
/// The account encrypted at rest under [`OTHER`].
const FOREIGN_ACCOUNT: &str = "foreign-acc";

/// How long one step of a terminal session, or a paused change, may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);
/// How long to wait for a prompt to turn the echo off before typing anyway.
const ECHO_OFF_WAIT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A retained per-test log; its path is printed when the test fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!(
            "credentials-passphrase-change-{name}-{}.log",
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

/// What an `ah` run did.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout).unwrap_or(serde_json::Value::Null)
    }

    /// Whether the command failed with exit status 1 and the error `code`.
    fn refused_with(&self, code: &str) -> bool {
        self.code == Some(1) && self.stderr.contains(&format!("{code}:"))
    }
}

/// One step an operator takes at the terminal.
enum Step<'a> {
    /// Wait until the terminal shows this text (counted from the start).
    WaitFor(&'a str),
    /// Wait (at most [`ECHO_OFF_WAIT`]) until the terminal's echo is off.
    WaitForEchoOff,
    /// Type these bytes.
    Type(&'a [u8]),
}

/// What `ah` run on a terminal did.
struct PtyRun {
    status: ExitStatus,
    terminal: String,
    stdout: String,
    echo_went_off: Vec<bool>,
    echo_on_after: bool,
}

/// A temporary credential store and the namespace of every `ah` run on it.
struct Store {
    _dir: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
    scratch: PathBuf,
    daemon: private_daemon::PrivateDaemon,
}

impl Store {
    fn new() -> Self {
        // Short paths under /tmp: a daemon socket path must fit `SUN_LEN`.
        let dir = tempfile::Builder::new().prefix("ah-pc-").tempdir_in("/tmp").expect("tempdir");
        let ah_home = dir.path().join("a");
        let home = dir.path().join("h");
        let scratch = dir.path().join("s");
        std::fs::create_dir_all(ah_home.join("credentials")).expect("credentials dir");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&scratch).expect("scratch");
        let daemon = private_daemon::PrivateDaemon::new(&ah_home);
        Self {
            _dir: dir,
            ah_home,
            home,
            scratch,
            daemon,
        }
    }

    fn credentials(&self) -> PathBuf {
        self.ah_home.join("credentials")
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.credentials()),
            ..Default::default()
        }
    }

    /// A file in the test's scratch directory holding `content`.
    fn file_with(&self, name: &str, content: &str) -> PathBuf {
        let path = self.scratch.join(name);
        std::fs::write(&path, content).expect("write scratch file");
        path
    }

    /// `ah <args>` in this store's namespace, with no passphrase source in the
    /// environment, and `env` added.
    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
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
            .env_remove("AH_TEST_PASSPHRASE_CHANGE_FAULT")
            .env_remove("AH_TEST_PASSPHRASE_CHANGE_PAUSED")
            .env_remove("CREDENTIALS_DIRECTORY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("RUST_LOG")
            .env_remove("TMUX")
            .args(args);
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    /// `ah <args>` with `env` and `stdin` piped in (an empty stdin when `None`).
    fn run(&self, log: &TestLog, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Run {
        let mut command = self.command(args, env);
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
        let run = Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "ah {} (env {:?}): exit {:?}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            env.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            run.code,
            run.stdout,
            run.stderr
        ));
        run
    }

    /// `ah <args>` started in the background with `env`, stdin empty, its
    /// output discarded into the log when it is reaped ([`Self::reap`]).
    fn spawn(&self, args: &[&str], env: &[(&str, &str)]) -> Child {
        let mut command = self.command(args, env);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().expect("spawn ah")
    }

    /// Wait for `child` (one this test spawned) and log its output.
    fn reap(&self, log: &TestLog, what: &str, child: Child) -> Run {
        let output = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(child)
            .expect("wait for ah");
        let run = Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "{what}: {:?} (signal {:?})\nstdout:\n{}\nstderr:\n{}",
            run.code,
            output.status.signal(),
            run.stdout,
            run.stderr
        ));
        run
    }

    /// `ah credentials passphrase change --json <args>`.
    fn change(
        &self,
        log: &TestLog,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Run {
        let mut all = vec!["credentials", "passphrase", "change", "--json"];
        all.extend_from_slice(args);
        self.run(log, &all, env, stdin)
    }

    /// Create the vault with [`OLD`].
    fn init_vault(&self, log: &TestLog) {
        let run = self.run(
            log,
            &[
                "credentials",
                "init",
                "--device-name",
                "passphrase-change-test",
                "--passphrase",
                OLD,
            ],
            &[],
            None,
        );
        log.check(run.ok(), "`ah credentials init` creates the vault");
    }

    /// A store with everything the passphrase protects: the vault, a sealed
    /// object (a minted Claude setup token), a TOTP factor, an account
    /// encrypted under [`OLD`] and one under [`OTHER`].
    fn rich(log: &TestLog) -> Self {
        let store = Self::new();
        store.init_vault(log);

        let token = "sk-ant-oat01-INVENTED-PASSPHRASE-CHANGE-0123456789abcdef\n";
        let run = store.run(
            log,
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                SEALED_ACCOUNT,
                "--from-stdin",
            ],
            &[("AH_VAULT_PASSPHRASE", OLD)],
            Some(token.as_bytes()),
        );
        log.check(run.ok(), "`ah credentials mint` stores the token");
        log.check(
            !store.object_ids().is_empty(),
            "the minted token is sealed into vault/objects/",
        );

        let run = store.run(
            log,
            &[
                "credentials",
                "2fa",
                "add-totp",
                FACTOR_ACCOUNT,
                "--label",
                FACTOR_LABEL,
                "--secret",
                SEED,
                "--vault-passphrase",
                OLD,
            ],
            &[],
            None,
        );
        log.check(run.ok(), "`ah credentials 2fa add-totp` enrolls the factor");

        store.add_plain_accounts(&[ENC_ACCOUNT, FOREIGN_ACCOUNT]);
        for (account, passphrase) in [(ENC_ACCOUNT, OLD), (FOREIGN_ACCOUNT, OTHER)] {
            let run = store.run(
                log,
                &[
                    "credentials",
                    "encrypt",
                    account,
                    "--passphrase",
                    passphrase,
                ],
                &[],
                None,
            );
            log.check(run.ok(), format!("`ah credentials encrypt {account}`"));
            log.check(
                store.enc_file(account).is_file(),
                format!("{account} is encrypted at rest"),
            );
        }
        store
    }

    /// Register plaintext Codex accounts, for `ah credentials encrypt`.
    fn add_plain_accounts(&self, names: &[&str]) {
        let config = self.config();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let mut registry = load_registry(&config).await.expect("load the registry");
            for name in names {
                let account = Account::new(name.to_string(), AgentSoftware::Codex);
                registry.add_account(account.clone());
                save_registry(&config, &registry).await.expect("save the registry");
                write_account_credentials(
                    &config,
                    &account,
                    &serde_json::json!({ "api_key": format!("fixture-key-of-{name}") }),
                    None,
                    None,
                )
                .await
                .expect("write the plaintext credential");
            }
        });
    }

    fn enc_file(&self, account: &str) -> PathBuf {
        self.credentials().join("keys").join(account).join("codex.enc")
    }

    fn object_ids(&self) -> Vec<String> {
        let dir = self.credentials().join("vault/objects");
        let mut ids: Vec<String> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        name.strip_suffix(".json").map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// The bytes of everything a passphrase change may touch, and of the
    /// sealed objects it must not touch: `vault/umk.json`,
    /// `vault/this-device.json`, `vault/objects/*` and `keys/**/*.enc`.
    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        let root = self.credentials();
        let mut files = BTreeMap::new();
        for path in walk(&root) {
            let relative = path.strip_prefix(&root).expect("under the store");
            let text = relative.to_string_lossy().into_owned();
            let wanted = text == "vault/umk.json"
                || text == "vault/this-device.json"
                || text.starts_with("vault/objects/")
                || (text.starts_with("keys/") && text.ends_with(".enc"));
            if wanted {
                files.insert(text, std::fs::read(&path).expect("read"));
            }
        }
        files
    }

    /// The files a passphrase change leaves while it runs: `*.passphrase-new`,
    /// `*.passphrase-old`, and the journal (with its temporary file).
    fn leftovers(&self) -> Vec<String> {
        walk(&self.credentials())
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .filter(|path| {
                path.ends_with(".passphrase-new")
                    || path.ends_with(".passphrase-old")
                    || path.ends_with("passphrase-change.json")
                    || path.ends_with("passphrase-change.json.tmp")
            })
            .collect()
    }

    fn journal_exists(&self) -> bool {
        self.credentials().join("vault/passphrase-change.json").exists()
    }

    /// Whether `ah credentials unlock --passphrase <passphrase>` succeeds.
    fn unlocks(&self, log: &TestLog, passphrase: &str) -> bool {
        self.run(
            log,
            &["credentials", "unlock", "--passphrase", passphrase],
            &[],
            None,
        )
        .ok()
    }

    /// Whether `passphrase` unlocks the vault and opens every sealed object.
    fn objects_open(&self, passphrase: &str) -> bool {
        let mut vault = ah_vault::Vault::open(self.credentials());
        if vault.unlock(passphrase).is_err() {
            return false;
        }
        self.object_ids().iter().all(|id| vault.open_object(id).is_ok())
    }

    /// Whether `passphrase` opens the enrolled factor (through the factor
    /// store, which recovers an interrupted change first).
    fn factor_opens(&self, passphrase: &str) -> bool {
        let store = ah_credentials::two_factor::VaultTwoFactorStore::new(self.config(), passphrase);
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(store.open_secret(FACTOR_ACCOUNT, FACTOR_LABEL)).is_ok()
    }

    /// Whether `passphrase` opens `account`'s encrypted credential (through
    /// the registry's reader, which recovers an interrupted change first).
    fn credential_opens(&self, account: &str, passphrase: &str) -> bool {
        let config = self.config();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let registry = load_registry(&config).await.expect("load the registry");
            let account = registry
                .find_account_by_name_and_agent(account, &AgentSoftware::Codex)
                .expect("the account is registered")
                .clone();
            ah_credentials::storage::read_account_credentials(&config, &account, Some(passphrase))
                .await
                .is_ok()
        })
    }

    fn ed25519_public(&self) -> String {
        let umk: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.credentials().join("vault/umk.json")).expect("read umk.json"),
        )
        .expect("umk.json is JSON");
        umk["ed25519_public"].as_str().expect("ed25519_public").to_string()
    }

    /// Everything the old passphrase opened, it still opens, and the new one
    /// opens none of it; the files are byte for byte `before`; nothing of a
    /// change is left.
    fn assert_unchanged(&self, log: &TestLog, before: &BTreeMap<String, Vec<u8>>, what: &str) {
        log.check(
            self.snapshot() == *before,
            format!("{what}: every wrapped item and sealed object is byte for byte as before"),
        );
        log.check(
            self.leftovers().is_empty(),
            format!("{what}: no .passphrase-* file or journal is left"),
        );
        log.check(
            self.unlocks(log, OLD),
            format!("{what}: the old passphrase still unlocks"),
        );
        log.check(
            !self.unlocks(log, NEW),
            format!("{what}: the new passphrase does not"),
        );
    }

    /// Run `ah <args>` with a new pseudo-terminal as its stdin, stderr and
    /// controlling terminal (stdout piped), take `steps`, and wait for it.
    fn on_pty(&self, log: &TestLog, args: &[&str], env: &[(&str, &str)], steps: &[Step]) -> PtyRun {
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let slave_path = nix::unistd::ttyname(&pty.slave).expect("the terminal's name");
        let slave = std::fs::File::from(pty.slave);
        let mut command = self.command(args, env);
        command
            .stdin(Stdio::from(slave.try_clone().expect("dup")))
            .stderr(Stdio::from(slave.try_clone().expect("dup")))
            .stdout(Stdio::piped());
        // SAFETY: only async-signal-safe calls between fork and exec: a new
        // session whose controlling terminal is the pseudo-terminal on stdin.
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
                            // Only the child this test started.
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
            "ah {} (on a pty): {status:?}\nstdout:\n{stdout}\nterminal:\n{terminal}\n\
             echo went off: {echo_went_off:?}; echo on after: {echo_on_after}",
            args.join(" "),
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

/// Every regular file under `root`, symlinks not followed.
fn walk(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

/// The `ECHO` flag of the terminal whose master side is `master`.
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

/// Wait until `path` exists (the paused change's marker), or fail.
fn wait_for_file(log: &TestLog, path: &Path, child: &mut Child) {
    let deadline = Instant::now() + STEP_TIMEOUT;
    while !path.exists() {
        if let Some(status) = child.try_wait().expect("wait") {
            log.check(
                false,
                format!("the change exited before pausing: {status:?}"),
            );
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            log.check(false, "the change never reached its pause");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Start a change from [`OLD`] to [`NEW`] that pauses at `stage`, and wait
/// until it is there.
fn start_paused_change(log: &TestLog, store: &Store, stage: &str) -> Child {
    let new_file = store.file_with("new-passphrase", &format!("{NEW}\n"));
    let marker = store.scratch.join(format!("paused-at-{stage}"));
    let fault = format!("pause:{stage}");
    let mut child = store.spawn(
        &[
            "credentials",
            "passphrase",
            "change",
            "--json",
            "--passphrase",
            OLD,
            "--new-passphrase-file",
            new_file.to_str().expect("UTF-8 path"),
        ],
        &[
            ("AH_TEST_PASSPHRASE_CHANGE_FAULT", &fault),
            (
                "AH_TEST_PASSPHRASE_CHANGE_PAUSED",
                marker.to_str().expect("UTF-8 path"),
            ),
        ],
    );
    wait_for_file(log, &marker, &mut child);
    log.line(format!("the change paused at {stage}"));
    child
}

/// Kill `child` (an `ah` this test spawned) with SIGKILL and reap it.
fn kill(log: &TestLog, store: &Store, child: Child, what: &str) {
    let mut child = child;
    child.kill().expect("SIGKILL the paused change");
    let run = store.reap(log, what, child);
    log.check(run.code.is_none(), format!("{what} ended by the kill"));
}

// ---------------------------------------------------------------------------
// The change
// ---------------------------------------------------------------------------

/// After a change the new passphrase unlocks the vault and opens the sealed
/// object, the factor and the credential encrypted under the old one; the old
/// passphrase opens none of them; the vault's identity and the sealed objects
/// are byte for byte unchanged; a credential encrypted under another
/// passphrase is left as it is and reported.
#[test]
fn a_changed_passphrase_opens_everything_and_the_old_one_nothing() {
    let log = TestLog::new("a_changed_passphrase_opens_everything_and_the_old_one_nothing");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let identity_before = store.ed25519_public();
    let foreign_before = std::fs::read(store.enc_file(FOREIGN_ACCOUNT)).expect("read");
    log.check(
        store.objects_open(OLD),
        "control: the old passphrase opens the objects",
    );
    log.check(store.factor_opens(OLD), "control: and the factor");
    log.check(
        store.credential_opens(ENC_ACCOUNT, OLD),
        "control: and the encrypted credential",
    );

    let new_file = store.file_with("new-passphrase", &format!("{NEW}\n"));
    let run = store.change(
        &log,
        &[
            "--passphrase",
            OLD,
            "--new-passphrase-file",
            new_file.to_str().expect("UTF-8"),
        ],
        &[],
        None,
    );
    log.check(run.ok(), "the change succeeds (exit 0)");
    let report = run.json();
    log.check(report["status"] == "changed", "status changed");
    log.check(
        report["store"] == store.credentials().display().to_string(),
        "the store is the one AH_HOME names",
    );
    log.check(report["current_source"] == "flag", "current_source flag");
    log.check(report["new_source"] == "file", "new_source file");
    log.check(
        report["rewrapped"]
            == serde_json::json!({
                "vault_key": true, "device_keys": true, "factors": 1, "encrypted_credentials": 1
            }),
        "the vault key, the device keys, one factor and one credential were re-wrapped",
    );
    log.check(
        report["left_unchanged"]
            == serde_json::json!([{
                "path": format!("keys/{FOREIGN_ACCOUNT}/codex.enc"),
                "reason": "other_passphrase"
            }]),
        "the credential under another passphrase is reported as left unchanged",
    );
    log.check(
        report["stale_source"].is_null(),
        "no stale source for a flag",
    );
    log.check(report["other_devices"] == 0, "no other device");
    log.check(
        !shows(&run.stdout, NEW) && !shows(&run.stderr, NEW) && !shows(&run.stdout, OLD),
        "no passphrase is printed",
    );

    log.check(
        store.leftovers().is_empty(),
        "nothing of the change is left",
    );
    log.check(
        store.unlocks(&log, NEW),
        "the new passphrase unlocks the vault",
    );
    log.check(!store.unlocks(&log, OLD), "the old passphrase is refused");
    log.check(
        store.objects_open(NEW),
        "the new passphrase opens the sealed object",
    );
    log.check(!store.objects_open(OLD), "the old one does not");
    log.check(
        store.factor_opens(NEW),
        "the new passphrase opens the factor",
    );
    log.check(!store.factor_opens(OLD), "the old one does not");
    log.check(
        store.credential_opens(ENC_ACCOUNT, NEW),
        "the new passphrase opens the credential encrypted under the old one",
    );
    log.check(
        !store.credential_opens(ENC_ACCOUNT, OLD),
        "the old one does not",
    );
    log.check(
        std::fs::read(store.enc_file(FOREIGN_ACCOUNT)).expect("read") == foreign_before,
        "the credential under another passphrase is byte for byte as it was",
    );
    log.check(
        store.credential_opens(FOREIGN_ACCOUNT, OTHER),
        "and still opens with its own passphrase",
    );
    log.check(
        store.ed25519_public() == identity_before,
        "ed25519_public is unchanged",
    );
    let after = store.snapshot();
    let objects = |files: &BTreeMap<String, Vec<u8>>| {
        files
            .iter()
            .filter(|(path, _)| path.starts_with("vault/objects/"))
            .map(|(path, bytes)| (path.clone(), bytes.clone()))
            .collect::<Vec<_>>()
    };
    log.check(
        !objects(&before).is_empty() && objects(&after) == objects(&before),
        "the sealed objects under vault/objects/ are byte for byte unchanged",
    );
    for changed in [
        "vault/umk.json".to_string(),
        "vault/this-device.json".to_string(),
        format!("keys/{FACTOR_ACCOUNT}/two-factor/{FACTOR_LABEL}.enc"),
        format!("keys/{ENC_ACCOUNT}/codex.enc"),
    ] {
        log.check(
            after.get(&changed) != before.get(&changed),
            format!("{changed} was rewritten"),
        );
    }

    // The registry's own command reads the re-encrypted credential.
    let run = store.run(
        &log,
        &["credentials", "decrypt", ENC_ACCOUNT, "--passphrase", NEW],
        &[],
        None,
    );
    log.check(
        run.ok(),
        "`ah credentials decrypt` opens it with the new passphrase",
    );
}

/// A new passphrase equal to the current one changes nothing: `unchanged`,
/// exit 0, zero counts, every file byte for byte as before (a re-wrap would
/// have changed the salt).
#[test]
fn the_same_passphrase_is_unchanged() {
    let log = TestLog::new("the_same_passphrase_is_unchanged");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let run = store.change(
        &log,
        &["--passphrase", OLD, "--new-passphrase-stdin"],
        &[],
        Some(format!("{OLD}\n").as_bytes()),
    );
    log.check(run.ok(), "exit 0");
    let report = run.json();
    log.check(report["status"] == "unchanged", "status unchanged");
    log.check(
        report["rewrapped"]
            == serde_json::json!({
                "vault_key": false, "device_keys": false, "factors": 0, "encrypted_credentials": 0
            }),
        "zero counts",
    );
    log.check(
        report["left_unchanged"] == serde_json::json!([]),
        "nothing listed",
    );
    log.check(store.snapshot() == before, "nothing was rewritten");
    log.check(store.leftovers().is_empty(), "nothing is left");
    log.check(store.unlocks(&log, OLD), "the passphrase still unlocks");
}

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// One refused invocation: the error code expected, the arguments after
/// `passphrase change --json`, the environment added, and stdin (an empty
/// stdin when `None`).
struct Refusal<'a>(
    &'static str,
    Vec<&'a str>,
    Vec<(&'static str, &'static str)>,
    Option<Vec<u8>>,
);

/// Each refusal exits 1 with its error code and leaves every wrapped item
/// byte for byte as it was, with the old passphrase working; a usage error
/// exits 2.
#[test]
fn a_refused_change_changes_nothing() {
    let log = TestLog::new("a_refused_change_changes_nothing");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let new_file = store.file_with("new-passphrase", &format!("{NEW}\n"));
    let new_file = new_file.to_str().expect("UTF-8");
    let empty_file = store.file_with("empty", "\n");
    let empty_file = empty_file.to_str().expect("UTF-8");
    let missing = store.scratch.join("missing");
    let missing = missing.to_str().expect("UTF-8");

    let cases: Vec<Refusal> = vec![
        Refusal(
            "wrong_current_passphrase",
            vec!["--passphrase", OTHER, "--new-passphrase-file", new_file],
            vec![],
            None,
        ),
        Refusal(
            "wrong_current_passphrase",
            vec!["--new-passphrase-file", new_file],
            vec![("AH_VAULT_PASSPHRASE", OTHER)],
            // A wrong passphrase from the environment is an error, not a
            // reason to read stdin, which holds the right one.
            Some(format!("{OLD}\n").into_bytes()),
        ),
        Refusal(
            "wrong_current_passphrase",
            vec!["--new-passphrase-file", new_file],
            vec![],
            Some(format!("{OTHER}\n").into_bytes()),
        ),
        Refusal(
            "no_vault_passphrase_provided",
            vec!["--new-passphrase-file", new_file],
            vec![],
            Some(b"\n".to_vec()),
        ),
        Refusal(
            "empty_new_passphrase",
            vec!["--passphrase", OLD, "--new-passphrase-file", empty_file],
            vec![],
            None,
        ),
        Refusal(
            "empty_new_passphrase",
            vec!["--passphrase", OLD, "--new-passphrase-stdin"],
            vec![],
            Some(b"\n".to_vec()),
        ),
        Refusal(
            "empty_new_passphrase",
            vec!["--passphrase", OLD, "--new-passphrase-stdin"],
            vec![],
            Some(Vec::new()),
        ),
        Refusal(
            "new_passphrase_unreadable",
            vec!["--passphrase", OLD, "--new-passphrase-file", missing],
            vec![],
            None,
        ),
        Refusal(
            "new_passphrase_required",
            vec!["--passphrase", OLD],
            vec![],
            None,
        ),
        Refusal(
            "stdin_needed_twice",
            vec!["--new-passphrase-stdin"],
            vec![],
            Some(format!("{OLD}\n{NEW}\n").into_bytes()),
        ),
    ];
    for Refusal(code, args, env, stdin) in cases {
        let run = store.change(&log, &args, &env, stdin.as_deref());
        log.check(
            run.refused_with(code),
            format!("{args:?} is refused with {code} (exit 1)"),
        );
        log.check(
            !shows(&run.stderr, OLD) && !shows(&run.stderr, NEW) && !shows(&run.stderr, OTHER),
            format!("{code}: no passphrase is printed"),
        );
        store.assert_unchanged(&log, &before, code);
    }

    // Usage errors.
    let run = store.change(
        &log,
        &[
            "--passphrase",
            OLD,
            "--new-passphrase-file",
            new_file,
            "--new-passphrase-stdin",
        ],
        &[],
        Some(format!("{NEW}\n").as_bytes()),
    );
    log.check(
        run.code == Some(2),
        "both --new-passphrase-file and --new-passphrase-stdin is a usage error (exit 2)",
    );
    let run = store.change(&log, &["--new-passphrase", NEW], &[], None);
    log.check(
        run.code == Some(2),
        "there is no option taking the new passphrase as an argument (exit 2)",
    );
    store.assert_unchanged(&log, &before, "usage errors");

    // A posted, unanswered enrollment.
    let pending = store.credentials().join("vault/pending-enrollment.json");
    {
        let generated = ah_vault::generate_device();
        let request = ah_vault::new_enrollment_request(&generated, "joining");
        let sealed = ah_vault::PendingDeviceEnrollment::seal(
            &generated,
            &request,
            "http://127.0.0.1:9",
            None,
            0,
            OLD,
        )
        .expect("seal a pending enrollment");
        ah_vault::Vault::open(store.credentials())
            .save_pending_enrollment_beside_foreign_vault(&sealed)
            .expect("save the pending enrollment");
    }
    let pending_bytes = std::fs::read(&pending).expect("read");
    let run = store.change(
        &log,
        &["--passphrase", OLD, "--new-passphrase-file", new_file],
        &[],
        None,
    );
    log.check(
        run.refused_with("enrollment_pending"),
        "a pending enrollment is refused with enrollment_pending",
    );
    log.check(
        std::fs::read(&pending).expect("read") == pending_bytes,
        "the pending enrollment is not touched",
    );
    store.assert_unchanged(&log, &before, "enrollment_pending");

    // A store without a vault.
    let empty = Store::new();
    let run = empty.change(
        &log,
        &["--passphrase", OLD, "--new-passphrase-file", new_file],
        &[],
        None,
    );
    log.check(
        run.refused_with("vault_not_initialized"),
        "a store without a vault is refused with vault_not_initialized",
    );
}

// ---------------------------------------------------------------------------
// Interruptions
// ---------------------------------------------------------------------------

/// A failure injected at each stage before the commit is rolled back by the
/// command (`passphrase_change_failed`, exit 1): everything is byte for byte
/// as before. One injected after the commit is a warning: the change took
/// effect (exit 0), and the next command that reads the store removes what is
/// left.
#[test]
fn a_failed_change_is_rolled_back_before_the_commit_and_finished_after_it() {
    let log =
        TestLog::new("a_failed_change_is_rolled_back_before_the_commit_and_finished_after_it");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let new_file = store.file_with("new-passphrase", &format!("{NEW}\n"));
    let new_file = new_file.to_str().expect("UTF-8");
    let args = ["--passphrase", OLD, "--new-passphrase-file", new_file];

    for stage in ["locked", "prepared", "staging", "renaming"] {
        let fault = format!("fail:{stage}");
        let run = store.change(
            &log,
            &args,
            &[("AH_TEST_PASSPHRASE_CHANGE_FAULT", &fault)],
            None,
        );
        log.check(
            run.refused_with("passphrase_change_failed"),
            format!("a failure at {stage} is passphrase_change_failed (exit 1)"),
        );
        store.assert_unchanged(&log, &before, &format!("failure at {stage}"));
    }

    let run = store.change(
        &log,
        &args,
        &[("AH_TEST_PASSPHRASE_CHANGE_FAULT", "fail:committed")],
        None,
    );
    log.check(run.ok(), "a failure after the commit still exits 0");
    log.check(run.json()["status"] == "changed", "status changed");
    log.check(
        run.stderr.contains("warning:"),
        "the failed clean-up is a warning",
    );
    log.check(
        store.journal_exists() && !store.leftovers().is_empty(),
        "the committed journal and the old wrappings are left",
    );
    log.check(
        store.unlocks(&log, NEW),
        "the next command unlocks with the new passphrase",
    );
    log.check(
        store.leftovers().is_empty(),
        "and has removed what the change left",
    );
    log.check(!store.unlocks(&log, OLD), "the old passphrase is refused");
    log.check(store.factor_opens(NEW), "the factor opens with the new one");
}

/// A change killed at `stage`: before the commit the next `ah` reader of the
/// store rolls it back (the store opens with the old passphrase only, every
/// file byte for byte as before), after it the next reader finishes it (the
/// new passphrase only). `first_reader` is what reads the store first: the
/// vault (`ah credentials unlock`), the factor store, or the registry's
/// credential reader, each of which recovers the change before it reads.
fn killed_change_is_recovered_by(stage: &str, first_reader: &str) {
    let log = TestLog::new(&format!("killed_at_{stage}_recovered_by_{first_reader}"));
    let store = Store::rich(&log);
    let before = store.snapshot();
    let child = start_paused_change(&log, &store, stage);
    kill(
        &log,
        &store,
        child,
        &format!("the change killed at {stage}"),
    );
    log.check(
        store.journal_exists(),
        format!("{stage}: the killed change left its journal"),
    );
    if stage == "renaming" {
        log.check(
            !store.credentials().join("vault/umk.json").exists(),
            "renaming: umk.json is renamed aside when the change is killed",
        );
    }

    let committed = stage == "committed";
    let (open_with, refused) = if committed { (NEW, OLD) } else { (OLD, NEW) };
    let opened = match first_reader {
        "unlock" => store.unlocks(&log, open_with),
        "factor" => store.factor_opens(open_with),
        _ => store.credential_opens(ENC_ACCOUNT, open_with),
    };
    log.check(
        opened,
        format!("{stage}: the first reader ({first_reader}) opens with the right passphrase"),
    );
    log.check(
        store.leftovers().is_empty(),
        format!("{stage}: the first reader ({first_reader}) recovered the change"),
    );
    if committed {
        log.check(
            store.objects_open(NEW),
            "committed: the new passphrase opens the objects",
        );
        log.check(
            !store.unlocks(&log, OLD),
            "committed: the old one is refused",
        );
        log.check(
            store.factor_opens(NEW),
            "committed: the factor opens with the new one",
        );
        log.check(
            store.credential_opens(ENC_ACCOUNT, NEW),
            "committed: so does the encrypted credential",
        );
    } else {
        store.assert_unchanged(&log, &before, &format!("killed at {stage}"));
        log.check(
            store.factor_opens(OLD) && !store.factor_opens(refused),
            format!("{stage}: the factor opens with the old passphrase only"),
        );
    }
}

/// Killed after the `prepared` journal: `ah credentials unlock` rolls back.
#[test]
fn a_change_killed_after_the_prepared_journal_is_rolled_back() {
    killed_change_is_recovered_by("prepared", "unlock");
}

/// Killed with one item staged: the factor store rolls back first.
#[test]
fn a_change_killed_mid_staging_is_rolled_back() {
    killed_change_is_recovered_by("staging", "factor");
}

/// Killed with `umk.json` renamed aside: the credential reader rolls back.
#[test]
fn a_change_killed_mid_rename_is_rolled_back() {
    killed_change_is_recovered_by("renaming", "credential");
}

/// Killed after the commit, before the clean-up: `ah credentials unlock`
/// finishes it, on the new passphrase.
#[test]
fn a_change_killed_after_the_commit_is_finished() {
    killed_change_is_recovered_by("committed", "unlock");
}

// ---------------------------------------------------------------------------
// Concurrency
// ---------------------------------------------------------------------------

/// A second change of a store whose change is running is refused
/// (`passphrase_change_in_progress`), and a command that reads the store
/// during the change waits for it: when the running change is killed, the
/// waiting `ah credentials unlock` takes the lock, rolls the change back and
/// unlocks with the old passphrase.
#[test]
fn a_running_change_refuses_a_second_and_makes_a_reader_wait() {
    let log = TestLog::new("a_running_change_refuses_a_second_and_makes_a_reader_wait");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let new_file = store.file_with("other-new", &format!("{OTHER}\n"));

    let first = start_paused_change(&log, &store, "locked");
    let run = store.change(
        &log,
        &[
            "--passphrase",
            OLD,
            "--new-passphrase-file",
            new_file.to_str().expect("UTF-8"),
        ],
        &[],
        None,
    );
    log.check(
        run.refused_with("passphrase_change_in_progress"),
        "a second change is refused while the first holds the lock (exit 1)",
    );
    kill(&log, &store, first, "the first change");
    store.assert_unchanged(&log, &before, "concurrent change");

    let changer = start_paused_change(&log, &store, "prepared");
    let mut reader = store.spawn(&["credentials", "unlock", "--passphrase", OLD], &[]);
    std::thread::sleep(Duration::from_millis(2500));
    log.check(
        reader.try_wait().expect("wait").is_none(),
        "a reader that finds the journal waits for the running change",
    );
    kill(&log, &store, changer, "the paused change");
    let run = store.reap(&log, "the waiting reader", reader);
    log.check(
        run.ok(),
        "the reader then rolls the change back and unlocks with the old passphrase",
    );
    store.assert_unchanged(&log, &before, "reader after a killed change");
}

// ---------------------------------------------------------------------------
// Sources of the passphrases
// ---------------------------------------------------------------------------

/// The new passphrase from the first line of stdin.
#[test]
fn the_new_passphrase_from_stdin() {
    let log = TestLog::new("the_new_passphrase_from_stdin");
    let store = Store::rich(&log);
    let run = store.change(
        &log,
        &["--passphrase", OLD, "--new-passphrase-stdin"],
        &[],
        Some(format!("{NEW}\nignored second line\n").as_bytes()),
    );
    log.check(run.ok(), "the change succeeds");
    log.check(run.json()["new_source"] == "stdin", "new_source stdin");
    log.check(
        store.unlocks(&log, NEW),
        "the first line is the new passphrase",
    );
    log.check(!store.unlocks(&log, OLD), "the old one is refused");
    log.check(store.factor_opens(NEW), "the factor opens with it");
}

/// The current passphrase from `AH_VAULT_PASSPHRASE_FILE` (step 1 of the
/// VAULT UNLOCK ORDER) and from `AH_VAULT_PASSPHRASE`: the change succeeds,
/// the source is reported as stale (it still holds the old passphrase) and
/// is never written, and afterwards it no longer unlocks. The change acts on
/// the store `AH_HOME` names, whose default passphrase file is never read.
#[test]
fn a_kept_source_of_the_current_passphrase_is_reported_stale() {
    let log = TestLog::new("a_kept_source_of_the_current_passphrase_is_reported_stale");

    // AH_VAULT_PASSPHRASE_FILE.
    let store = Store::rich(&log);
    let current_file = store.file_with("current", &format!("{OLD}\n"));
    let current_file = current_file.to_str().expect("UTF-8");
    let new_file = store.file_with("new", &format!("{NEW}\n"));
    let new_file = new_file.to_str().expect("UTF-8");
    let run = store.change(
        &log,
        &["--new-passphrase-file", new_file],
        &[("AH_VAULT_PASSPHRASE_FILE", current_file)],
        None,
    );
    log.check(run.ok(), "the change succeeds");
    let report = run.json();
    log.check(
        report["current_source"] == "AH_VAULT_PASSPHRASE_FILE",
        "current_source AH_VAULT_PASSPHRASE_FILE",
    );
    log.check(
        report["stale_source"] == "AH_VAULT_PASSPHRASE_FILE",
        "stale_source AH_VAULT_PASSPHRASE_FILE",
    );
    log.check(
        run.stderr
            .contains("warning: AH_VAULT_PASSPHRASE_FILE still holds the old passphrase"),
        "the stale source is warned about on stderr",
    );
    log.check(
        report["store"] == store.credentials().display().to_string(),
        "AH_HOME names the store that changed",
    );
    log.check(
        std::fs::read_to_string(current_file).expect("read") == format!("{OLD}\n"),
        "the passphrase file is never written",
    );
    let run = store.run(
        &log,
        &["credentials", "unlock"],
        &[("AH_VAULT_PASSPHRASE_FILE", current_file)],
        Some(format!("{NEW}\n").as_bytes()),
    );
    log.check(
        !run.ok(),
        "the stale file no longer unlocks (an error, not a fall-through to stdin)",
    );
    log.check(store.unlocks(&log, NEW), "the new passphrase unlocks");

    // AH_VAULT_PASSPHRASE.
    let store = Store::rich(&log);
    let new_file = store.file_with("new", &format!("{NEW}\n"));
    let run = store.change(
        &log,
        &["--new-passphrase-file", new_file.to_str().expect("UTF-8")],
        &[("AH_VAULT_PASSPHRASE", OLD)],
        None,
    );
    log.check(run.ok(), "the change succeeds");
    log.check(
        run.json()["current_source"] == "AH_VAULT_PASSPHRASE"
            && run.json()["stale_source"] == "AH_VAULT_PASSPHRASE",
        "AH_VAULT_PASSPHRASE is the current and the stale source",
    );

    // A file that is missing supplies nothing and the order goes on (stdin).
    let store = Store::rich(&log);
    let new_file = store.file_with("new", &format!("{NEW}\n"));
    let missing = store.scratch.join("missing");
    let run = store.change(
        &log,
        &["--new-passphrase-file", new_file.to_str().expect("UTF-8")],
        &[("AH_VAULT_PASSPHRASE_FILE", missing.to_str().expect("UTF-8"))],
        Some(format!("{OLD}\n").as_bytes()),
    );
    log.check(
        run.ok(),
        "a missing AH_VAULT_PASSPHRASE_FILE falls through to stdin",
    );
    log.check(
        run.json()["current_source"] == "stdin" && run.json()["stale_source"].is_null(),
        "current_source stdin, no stale source",
    );

    // Under AH_HOME the default passphrase file is not read.
    let store = Store::rich(&log);
    let default_file = store.home.join(".local/share/agent-harbor/vault-passphrase");
    std::fs::create_dir_all(default_file.parent().expect("parent")).expect("dir");
    std::fs::write(&default_file, format!("{OLD}\n")).expect("write the default file");
    let before = store.snapshot();
    let new_file = store.file_with("new", &format!("{NEW}\n"));
    let run = store.change(
        &log,
        &["--new-passphrase-file", new_file.to_str().expect("UTF-8")],
        &[],
        Some(&b""[..]),
    );
    log.check(
        run.refused_with("no_vault_passphrase_provided"),
        "with AH_HOME set the default file under HOME is not a source",
    );
    store.assert_unchanged(&log, &before, "default file under AH_HOME");
}

// ---------------------------------------------------------------------------
// On a terminal
// ---------------------------------------------------------------------------

/// The current passphrase and the new one twice, typed at a terminal: nothing
/// typed is shown, the echo is off at each prompt and on afterwards, and the
/// change succeeds with `current_source` `prompt`.
#[test]
fn passphrases_typed_on_a_terminal_are_not_echoed_and_change_it() {
    let log = TestLog::new("passphrases_typed_on_a_terminal_are_not_echoed_and_change_it");
    let store = Store::rich(&log);
    let old = format!("{OLD}\r");
    let new = format!("{NEW}\r");
    let run = store.on_pty(
        &log,
        &["credentials", "passphrase", "change", "--json"],
        &[],
        &[
            Step::WaitFor("Vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(old.as_bytes()),
            Step::WaitFor("New vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(new.as_bytes()),
            Step::WaitFor("Repeat the new vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(new.as_bytes()),
        ],
    );
    log.check(run.status.success(), "the change succeeds");
    log.check(
        !shows(&run.terminal, OLD) && !shows(&run.terminal, NEW),
        "no typed passphrase appears on the terminal",
    );
    log.check(
        !shows(&run.stdout, OLD) && !shows(&run.stdout, NEW),
        "nor on stdout",
    );
    log.check(
        run.echo_went_off == [true, true, true],
        "the echo was off at each of the three prompts",
    );
    log.check(run.echo_on_after, "the terminal echoes again afterwards");
    let report: serde_json::Value = serde_json::from_str(&run.stdout).unwrap_or_default();
    log.check(
        report["current_source"] == "prompt" && report["new_source"] == "prompt",
        "both passphrases came from the prompt",
    );
    log.check(store.unlocks(&log, NEW), "the new passphrase unlocks");
    log.check(!store.unlocks(&log, OLD), "the old one is refused");
}

/// Two different answers at the new-passphrase prompts: `new_passphrase_mismatch`
/// (exit 1), and nothing changes.
#[test]
fn a_mismatched_confirmation_changes_nothing() {
    let log = TestLog::new("a_mismatched_confirmation_changes_nothing");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let new = format!("{NEW}\r");
    let other = format!("{OTHER}\r");
    let run = store.on_pty(
        &log,
        &["credentials", "passphrase", "change", "--passphrase", OLD],
        &[],
        &[
            Step::WaitFor("New vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(new.as_bytes()),
            Step::WaitFor("Repeat the new vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(other.as_bytes()),
        ],
    );
    log.check(
        run.status.code() == Some(1) && run.terminal.contains("new_passphrase_mismatch:"),
        "a mismatched confirmation is new_passphrase_mismatch (exit 1)",
    );
    log.check(
        !shows(&run.terminal, NEW) && !shows(&run.terminal, OTHER),
        "neither answer is shown",
    );
    log.check(run.echo_on_after, "the terminal echoes again afterwards");
    store.assert_unchanged(&log, &before, "mismatch");
}

/// `--new-passphrase-stdin` with a terminal on stdin is refused before
/// anything is asked; the operator's other route, `--new-passphrase-file`
/// with the current passphrase typed at the prompt and
/// `AH_VAULT_PASSPHRASE_FILE` unset (the proxy store's re-wrap,
/// `specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The store's passphrase),
/// works.
#[test]
fn stdin_on_a_terminal_is_refused_and_a_file_with_a_typed_current_works() {
    let log = TestLog::new("stdin_on_a_terminal_is_refused_and_a_file_with_a_typed_current_works");
    let store = Store::rich(&log);
    let before = store.snapshot();
    let run = store.on_pty(
        &log,
        &[
            "credentials",
            "passphrase",
            "change",
            "--passphrase",
            OLD,
            "--new-passphrase-stdin",
        ],
        &[],
        &[],
    );
    log.check(
        run.status.code() == Some(1) && run.terminal.contains("new_passphrase_stdin_is_terminal:"),
        "--new-passphrase-stdin on a terminal is refused (exit 1)",
    );
    store.assert_unchanged(&log, &before, "stdin is a terminal");

    let new_file = store.file_with("deployment-secret", &format!("{NEW}\n"));
    let old = format!("{OLD}\r");
    let run = store.on_pty(
        &log,
        &[
            "credentials",
            "passphrase",
            "change",
            "--json",
            "--new-passphrase-file",
            new_file.to_str().expect("UTF-8"),
        ],
        &[],
        &[
            Step::WaitFor("Vault passphrase: "),
            Step::WaitForEchoOff,
            Step::Type(old.as_bytes()),
        ],
    );
    log.check(run.status.success(), "the change succeeds");
    log.check(
        !shows(&run.terminal, OLD),
        "the typed passphrase is not shown",
    );
    let report: serde_json::Value = serde_json::from_str(&run.stdout).unwrap_or_default();
    log.check(
        report["current_source"] == "prompt" && report["new_source"] == "file",
        "current from the prompt, new from the file",
    );
    log.check(store.unlocks(&log, NEW), "the file's passphrase unlocks");
}
