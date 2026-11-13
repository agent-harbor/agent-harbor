// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of `ah server set-password` (`specs/Self-Hosted-Fleet.md`
//! §3.9, `specs/CLI/server.md`): the real `ah` binary, a scratch home, and the
//! real password file beside a scratch daemon database.
//!
//! No mock stands in for anything here: the binary is the one Cargo builds,
//! the password is read through its real stdin and file paths, and the file it
//! writes is checked with the real hasher. The daemon database path is set
//! with `AH_DAEMON_DB_PATH`, the same variable the hub reads, so the file lands
//! where the running hub looks for it. Every password is an invented fixture.

use ah_process_output::ReliableWaitWithOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "common/user_profile.rs"]
mod user_profile;

use ah_rest_server::webui_password::{PASSWORD_FILE_NAME, WebuiPasswordStore};

const PASSWORD: &str = "an-invented-webui-password";

fn ah_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A scratch home, and the daemon database path inside it. The password file
/// is expected beside that database.
struct Scratch {
    _temp: tempfile::TempDir,
    home: PathBuf,
    daemon_database: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().to_path_buf();
        let daemon_database = home.join("data").join("daemon.sqlite");
        Self {
            _temp: temp,
            home,
            daemon_database,
        }
    }

    fn password_file(&self) -> PathBuf {
        self.daemon_database.with_file_name(PASSWORD_FILE_NAME)
    }

    /// Run `ah <args>` with `stdin`, in the scratch home.
    fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        let mut command = Command::new(ah_binary());
        command
            .args(args)
            .envs(user_profile::user_profile_env(&self.home.join("profile")))
            .env("HOME", &self.home)
            .env("AH_HOME", &self.home)
            .env("AH_DAEMON_DB_PATH", &self.daemon_database)
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .current_dir(&self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn ah");
        {
            let mut pipe = child.stdin.take().expect("stdin");
            if let Some(text) = stdin {
                pipe.write_all(text.as_bytes()).expect("write stdin");
            }
        }
        child.reliable_wait_with_output().expect("wait for ah")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// The file's raw bytes contain `needle`.
fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

/// The password file exists, is owner-only, holds only the Argon2id hash of
/// `password`, and never the plaintext.
fn assert_stored_as_owner_only_hash(path: &Path, password: &str) {
    let bytes = std::fs::read(path).expect("the password file was written");
    assert!(
        text(&bytes).contains("$argon2id$"),
        "the file holds an Argon2id hash"
    );
    assert!(
        !contains_bytes(&bytes, password),
        "the plaintext password must not be on disk"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the password file is owner-only");
    }
    assert!(
        WebuiPasswordStore::new(Some(path.to_path_buf())).verify(password),
        "the stored hash verifies the password"
    );
}

#[test]
fn set_password_reads_stdin_and_stores_only_the_owner_only_hash() {
    let scratch = Scratch::new();

    let output = scratch.run(&["server", "set-password"], Some(&format!("{PASSWORD}\n")));

    assert!(
        output.status.success(),
        "set-password succeeds: stderr={}",
        text(&output.stderr)
    );
    assert!(
        !text(&output.stdout).contains(PASSWORD) && !text(&output.stderr).contains(PASSWORD),
        "the password is not echoed"
    );
    assert_stored_as_owner_only_hash(&scratch.password_file(), PASSWORD);
}

#[test]
fn set_password_reads_the_first_line_of_a_password_file() {
    let scratch = Scratch::new();
    let source = scratch.home.join("password.txt");
    std::fs::write(&source, format!("{PASSWORD}\nignored second line\n")).expect("write source");

    let output = scratch.run(
        &[
            "server",
            "set-password",
            "--password-file",
            source.to_str().expect("utf8 path"),
        ],
        None,
    );

    assert!(
        output.status.success(),
        "set-password succeeds: stderr={}",
        text(&output.stderr)
    );
    assert_stored_as_owner_only_hash(&scratch.password_file(), PASSWORD);
}

#[test]
fn a_password_outside_the_length_rules_is_refused_and_writes_nothing() {
    let scratch = Scratch::new();

    let output = scratch.run(&["server", "set-password"], Some("too-short\n"));

    assert!(!output.status.success(), "a short password is refused");
    assert!(
        !scratch.password_file().exists(),
        "a refused password leaves no file behind"
    );
    assert!(
        !text(&output.stderr).contains("too-short"),
        "the refusal does not repeat the password"
    );
}

#[test]
fn the_password_is_never_accepted_as_an_argument() {
    let scratch = Scratch::new();

    let output = scratch.run(&["server", "set-password", "--password", PASSWORD], None);

    assert!(!output.status.success(), "there is no password argument");
    assert!(
        !scratch.password_file().exists(),
        "an argument that is refused writes nothing"
    );
}
