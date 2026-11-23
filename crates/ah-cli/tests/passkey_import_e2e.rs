// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Passkey Credential Importer end to end, through the real `ah` binary
//! (`specs/Passkey-Credential-Importer.md`; milestones PCI-M1 onward of
//! `milestones/2026-11-20-Passkey-Credential-Importer.milestones.org`).
//!
//! Each test runs `ah` with its own `AH_HOME` and `HOME` in a temporary
//! directory, and a repository directory whose `.agents/config.toml` is the
//! repository configuration layer. Nothing reads or writes this machine's own
//! registry, configuration or Bitwarden vault.
//!
//! # Mocks
//!
//! - **Bitwarden CLI** (`common/fake_bw.rs`): a script first on `PATH` that
//!   records its argv and environment and serves fixed JSON shaped like
//!   `bw status` and `bw get item`. Justification: no Bitwarden server or
//!   vault is available in CI, and a test must never read the operator's real
//!   vault. The check of a real Bitwarden item is DEFERRED-NEEDS-LIVE (PCI-M3)
//!   and is not claimed by any test here.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/fake_bw.rs"]
mod fake_bw;
#[path = "common/passkey_sentinel.rs"]
mod passkey_sentinel;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::io::Write as _;
use std::path::PathBuf;

use ah_process_output::ReliableOutput;
use fake_bw::FakeBw;
use serde_json::Value;

/// A retained per-test log; its path is printed when a check fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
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

/// What one `ah` run returned.
struct Run {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Run {
    /// stdout as JSON (the `--json` answer, success or refusal).
    fn json(&self, log: &TestLog) -> Value {
        let parsed = serde_json::from_str(self.stdout.trim());
        log.check(parsed.is_ok(), format!("stdout is JSON: {:?}", self.stdout));
        parsed.expect("checked")
    }
}

/// One operator's device: its own `AH_HOME`, `HOME`, a repository directory
/// and a fake `bw`.
struct Device {
    _root: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    bw: FakeBw,
}

impl Device {
    fn new(bw_status: &str) -> Self {
        let root = tempfile::Builder::new().prefix("pci").tempdir_in("/tmp").expect("tempdir");
        let ah_home = root.path().join("a");
        let home = root.path().join("h");
        let repo = root.path().join("repo");
        for dir in [&ah_home, &home, &repo.join(".git"), &repo.join(".agents")] {
            std::fs::create_dir_all(dir).expect("create device dir");
        }
        let bw = FakeBw::new(&root.path().join("fake-bw"), bw_status);
        Self {
            _root: root,
            ah_home,
            home,
            repo,
            bw,
        }
    }

    /// The operator's personal configuration layer (`$AH_HOME/config.toml`).
    fn write_user_config(&self, toml: &str) {
        std::fs::write(self.ah_home.join("config.toml"), toml).expect("write user config");
    }

    /// The repository's configuration layer (`<repo>/.agents/config.toml`).
    fn write_repo_config(&self, toml: &str) {
        std::fs::write(self.repo.join(".agents/config.toml"), toml).expect("write repo config");
    }

    /// `ah --repo <repository> <args>`, run in the repository directory.
    ///
    /// `--repo` is what makes `ah` read the repository's `.agents/config.toml`:
    /// without it a command loads no repository layer at all
    /// (`config_core::paths::discover_paths(None)`), and a test of what the
    /// floor does to that layer would pass without the layer ever being read.
    fn ah(&self, log: &TestLog, args: &[&str]) -> Run {
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"));
        private_daemon::PrivateDaemon::new(&self.ah_home).configure(&mut command);
        let path = std::env::var("PATH").unwrap_or_default();
        command
            .arg("--repo")
            .arg(&self.repo)
            .args(args)
            .current_dir(&self.repo)
            .stdin(std::process::Stdio::null())
            .env("PATH", self.bw.path_with(&path))
            .env("HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_DAEMON_INPROC", "1")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env_remove("BW_SESSION")
            .env_remove("RUST_LOG");
        let output = command.reliable_output().expect("spawn ah");
        let run = Run {
            ok: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "ah {}: success={}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            run.ok,
            run.stdout,
            run.stderr
        ));
        run
    }
}

/// `ah credentials passkey import --source bitwarden --item <id> --json`.
fn import_bitwarden(item: &str) -> Vec<&str> {
    vec![
        "credentials",
        "passkey",
        "import",
        "--source",
        "bitwarden",
        "--item",
        item,
        "--json",
    ]
}

/// PCI-M1: with no configuration, `ah credentials passkey import` exits
/// non-zero and its stderr and `--json` error name `credentials.passkey-import`;
/// no source adapter is started (the fake `bw` records no call). Negative
/// control: the same run with the key enabled in the user layer reaches the
/// source adapter.
#[test]
fn pci_import_disabled_by_default_refuses_naming_config_key() {
    let log = TestLog::new("pci_import_disabled_by_default_refuses_naming_config_key");
    let device = Device::new("unauthenticated");

    let run = device.ah(&log, &import_bitwarden("item-1"));
    log.check(!run.ok, "a disabled importer exits non-zero");
    log.check(
        run.stderr.contains("credentials.passkey-import"),
        "stderr names credentials.passkey-import",
    );
    let answer = run.json(&log);
    log.check(
        answer["error"]["code"] == "passkey_import_disabled",
        format!("the JSON error is passkey_import_disabled: {answer}"),
    );
    log.check(
        answer["error"]["configKey"] == "credentials.passkey-import",
        "the JSON error names credentials.passkey-import",
    );
    log.check(
        device.bw.calls().is_empty(),
        "no source adapter was started",
    );

    // Negative control: enabled in the user's own layer, the run reaches the
    // Bitwarden adapter (its first act is `bw status`).
    device.write_user_config("[credentials.passkey-import]\nenabled = true\n");
    let run = device.ah(&log, &import_bitwarden("item-1"));
    let calls = device.bw.calls();
    log.check(
        calls.first().is_some_and(|call| call.args == ["status"]),
        format!("the enabled importer reached the source adapter: {calls:?}"),
    );
    let answer = run.json(&log);
    log.check(
        answer["error"]["code"] != "passkey_import_disabled",
        "the enabled importer is not refused as disabled",
    );
}

/// PCI-M1: a repository configuration that sets both keys to true leaves both
/// disabled for a user whose personal configuration does not enable them, and
/// the run warns which layer was ignored.
#[test]
fn pci_project_config_cannot_enable_passkey_keys() {
    let log = TestLog::new("pci_project_config_cannot_enable_passkey_keys");
    let device = Device::new("unlocked");
    device.write_repo_config(
        "[credentials.passkey-import]\nenabled = true\n\n\
         [credentials.passkey-unattended]\nchatgpt = true\n",
    );

    // The importer stays disabled, and the run says which layer was ignored.
    let run = device.ah(&log, &import_bitwarden("item-1"));
    log.check(!run.ok, "the importer is still refused");
    log.check(
        run.json(&log)["error"]["code"] == "passkey_import_disabled",
        "refused as disabled",
    );
    log.check(
        device.bw.calls().is_empty(),
        "no source adapter was started",
    );
    for key in [
        "credentials.passkey-import.enabled",
        "credentials.passkey-unattended.chatgpt",
    ] {
        log.check(
            run.stderr.lines().any(|line| line.contains(key) && line.contains("repo")),
            format!("stderr warns that the repo layer's {key} was ignored"),
        );
    }

    // Unattended sign-in stays disabled for chatgpt too.
    let run = device.ah(&log, &["credentials", "passkey", "policy", "--json"]);
    log.check(run.ok, "`passkey policy` succeeds");
    let policy = run.json(&log);
    log.check(policy["importEnabled"] == false, "importEnabled is false");
    log.check(
        policy["unattended"]["chatgpt"]["enabled"] == false,
        format!("chatgpt unattended sign-in stays off: {policy}"),
    );
    let notices = policy["ignored"].as_array().cloned().unwrap_or_default();
    log.check(
        notices.len() == 2,
        format!("both ignored keys are reported: {notices:?}"),
    );

    // Negative control: the user's own layer enables them.
    device.write_user_config(
        "[credentials.passkey-import]\nenabled = true\n\n\
         [credentials.passkey-unattended]\nchatgpt = true\n",
    );
    let policy = device.ah(&log, &["credentials", "passkey", "policy", "--json"]).json(&log);
    log.check(
        policy["importEnabled"] == true,
        "the user layer enables import",
    );
    log.check(
        policy["unattended"]["chatgpt"]["enabled"] == true,
        "the user layer enables chatgpt",
    );
    log.check(
        policy["unattended"]["chatgpt"]["support"] == "confirmed",
        "chatgpt is a confirmed passkey provider",
    );
}

/// Every refusal and answer above is about configuration: the policy command
/// never mentions key material, and a provider the operator enabled that is not
/// known to support passkey sign-in is reported as such.
#[test]
fn pci_policy_reports_unconfirmed_provider_as_not_known() {
    let log = TestLog::new("pci_policy_reports_unconfirmed_provider_as_not_known");
    let device = Device::new("unlocked");
    device.write_user_config("[credentials.passkey-unattended]\nclaude = true\n");
    let policy = device.ah(&log, &["credentials", "passkey", "policy", "--json"]).json(&log);
    log.check(
        policy["unattended"]["claude"]["enabled"] == true,
        "the key is recorded as set",
    );
    log.check(
        policy["unattended"]["claude"]["support"] == "not-known",
        format!("claude is not assumed to support passkey sign-in: {policy}"),
    );
    log.check(
        policy["unattended"]["claude"]["effective"] == false,
        "and stays inert until a self-test passes",
    );
}

/// PCI-M2: the no-key-material sentinel harness finds the planted sentinel on
/// every surface kind it scans (a file, stdout, and on Linux a child's argv and
/// environment) and in every encoding a leak could take. This is the vacuity
/// guard of `pci_key_material_absent_from_every_output_surface`, which lands
/// with the import path (PCI-M3, PCI-M4): a scan that finds nothing proves
/// something only because this one finds everything.
#[test]
fn pci_sentinel_harness_finds_a_planted_key() {
    let scratch = tempfile::Builder::new()
        .prefix("pci-sentinel")
        .tempdir_in("/tmp")
        .expect("tempdir");
    passkey_sentinel::self_test(scratch.path());
}
