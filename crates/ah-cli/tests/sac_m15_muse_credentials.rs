// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print diagnostics on failure (repo convention).
#![allow(clippy::disallowed_methods)]
#![cfg(target_os = "linux")]

//! SAC-M15: Muse Code credentials in the vault, so Muse starts on every host
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`;
//! `specs/Credential-Automation.md` CRED-AREQ14 and § Muse Code: an API key
//! and a Meta-account login).
//!
//! Exact milestone test names:
//!
//! * [`sac_m15_import_muse_file_backend`]: a synthetic Muse `auth.json` in a
//!   temporary `HOME` is imported, sealed and listed under Muse Accounts, its
//!   file unchanged; a Meta-account login is imported and kept on the device;
//!   unknown files are refused; the secrets reach no output and no file but
//!   the source, the registry and the vault.
//! * [`sac_m15_add_muse_api_key`]: a Meta API key read from stdin is stored
//!   as a Muse account, sealed, and projected into `ah muse`'s launch home as
//!   Muse's file backend, masking an inherited `META_API_KEY`.
//! * [`sac_m15_muse_launch_uses_synced_credential`]: a second device that
//!   pulled the key launches `ah muse`, and the installed `muse` reads the
//!   projected file and reports itself logged in (`muse usage --json`,
//!   offline); an imported Meta-account login is reported logged in against
//!   a local stand-in for Meta's key mint, and the key Muse minted is
//!   re-imported into the account.
//! * [`sac_m15_refresh_does_not_strand_other_holders`]: the classification is
//!   enforced: the login has one holder (never uploaded in the clear, never
//!   on a second device, refused by `--include-rotating` for want of a
//!   custodian, with or without a refresh token), while the key reaches
//!   every device.
//!
//! # What runs for real, and the substitutions (justification)
//!
//! The real `ah` binary against temporary `AH_HOME`s, a real vault
//! (`ah credentials init`), and a real single-user `ah-rest-server` blind
//! relay in process. The second device shares the first one's wrapped UMK,
//! as the other sync suites do (`credentials_sync_policy_m21.rs`); the
//! enrollment ceremony has its own suites.
//!
//! The agent `ah muse` starts is pinned through the production
//! `AH_MUSE_BINARY` seam to a shell script. In
//! `sac_m15_muse_launch_uses_synced_credential` that script runs the
//! **installed** `muse` (`AH_MUSE_BINARY` of the test's own environment, else
//! `muse` on `PATH`, else `~/.nix-profile/bin/muse`) with the environment the
//! launch gave it, as `muse usage --json`: Muse's own logged-in check, which
//! runs no model turn. It runs in a network namespace with no route out
//! (`unshare -rn`), so Muse can reach nothing but a stand-in for Meta's key
//! mint (`POST /muse-code/key`, via `TBH_MINT_BASE_URL`) started inside the
//! same namespace: a real login needs Meta's servers and an operator's
//! account, which a test must never use. In `sac_m15_add_muse_api_key` the
//! script only records what the launch handed it (argv, the credential
//! variables and the projected file), because what is under test there is
//! Agent Harbor's projection, not Muse. Every credential is an invented dummy
//! value. Nothing reads the operator's `~/.config/muse`, Keychain or Secret
//! Service: every `HOME`, `XDG_*` and `AH_HOME` is the test's own, and
//! `DBUS_SESSION_BUS_ADDRESS` names no bus.
//!
//! When the installed `muse` or an unprivileged network namespace is not
//! available, the launch test says so on stderr and returns: that is a skip,
//! not a pass.

use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeSet;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use failure_log::FailureLog;
use serde_json::{Value, json};

const SUITE: &str = "sac-m15-muse-credentials";
/// The vault passphrase every device shares (device 2 shares the wrapped UMK).
const PASSPHRASE: &str = "sac-m15-muse-vault-passphrase";
/// The `[servers.<name>]` catalog name of the relay.
const RELAY_NAME: &str = "sacm15-relay";

/// Invented credential values. None may appear in any output.
const API_KEY: &str = "dummy-sacm15-meta-api-key-0001";
const ACCESS_TOKEN: &str = "dummy-sacm15-access-token-0002";
const REFRESH_TOKEN: &str = "dummy-sacm15-refresh-token-0003";
/// The key the mint stand-in returns, which Muse stores in the login.
const MINTED_KEY: &str = "dummy-sacm15-minted-key-0004";
/// A key the launching shell exports, which a projected account must mask.
const AMBIENT_KEY: &str = "dummy-sacm15-ambient-key-0005";
const SECRETS: &[&str] = &[
    API_KEY,
    ACCESS_TOKEN,
    REFRESH_TOKEN,
    MINTED_KEY,
    AMBIENT_KEY,
];

/// Ambient variables of the test runner that would steer `ah` elsewhere.
const AMBIENT: &[&str] = &[
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_PROVIDER",
    "AH_BRANCH_TASK_ID",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "AH_SESSION_ID",
    "AH_RECORDINGS_DIR",
    "AH_PERSONAL_BROWSER_HOME",
    "AH_VAULT_PASSPHRASE_FILE",
    "AH_SERVICE_SECRET",
    "AH_MUSE_BINARY",
    "IN_AGENT_SHELL",
    "CREDENTIALS_DIRECTORY",
    "META_API_KEY",
    "TBH_CREDENTIAL_BACKEND",
    "TBH_AUTH_BASE_URL",
    "TBH_MINT_BASE_URL",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GROK_HOME",
];

// =============================================================================
// Muse files
// =============================================================================

/// Muse's API-key entry, as `muse auth set --api-key-stdin` writes it.
fn api_key_entry() -> Value {
    json!({"api_key": API_KEY})
}

/// A Meta-account login entry as Muse writes it before its first mint.
/// `refresh` leaves the refresh token out (Muse recognises a login without
/// one).
fn login_entry(refresh: bool) -> Value {
    let mut entry = json!({
        "mechanism": "oauth",
        "obtained_via": "device_code",
        "access_token": ACCESS_TOKEN,
        "expires_at": 1000,
        "user_email": "sacm15@example.invalid",
        "user_full_name": "SAC M15",
    });
    if refresh {
        entry["refresh_token"] = json!(REFRESH_TOKEN);
    }
    entry
}

/// Muse's file-backend document holding `entry`.
fn auth_file(entry: &Value) -> Value {
    json!({"schema_version": 1, "providers": {"meta": entry}})
}

/// Write `document` as a Muse `auth.json` at `path`, mode 0600.
fn write_auth_file(path: &Path, document: &Value) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir muse config");
    std::fs::write(path, serde_json::to_vec(document).expect("json")).expect("write auth.json");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

/// Every regular file under `root` whose bytes contain `needle`.
fn files_containing(root: &Path, needle: &str) -> BTreeSet<PathBuf> {
    fn walk(dir: &Path, needle: &[u8], out: &mut BTreeSet<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, needle, out);
            } else if kind.is_file() {
                if let Ok(bytes) = std::fs::read(&path) {
                    if bytes.windows(needle.len()).any(|window| window == needle) {
                        out.insert(path);
                    }
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, needle.as_bytes(), &mut out);
    out
}

// =============================================================================
// Hosts: isolated AH homes driving the real `ah` binary
// =============================================================================

struct Host {
    name: &'static str,
    _root: tempfile::TempDir,
    /// `HOME`, `AH_HOME` and the XDG roots.
    home: PathBuf,
    /// Files the test keeps outside the home (fixtures, agent observations).
    outside: PathBuf,
    /// A git repository `ah muse` runs in.
    repo: PathBuf,
}

impl Host {
    fn new(name: &'static str) -> Self {
        let root = tempfile::tempdir().expect("host tempdir");
        let base = root.path().canonicalize().expect("canonical root");
        let home = base.join("home");
        let outside = base.join("outside");
        let repo = base.join("repo");
        for dir in [&home, &outside, &repo] {
            std::fs::create_dir_all(dir).expect("mkdir host dir");
        }
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "sacm15@example.invalid"],
            &["config", "user.name", "SAC M15"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&repo, args);
        }
        std::fs::write(repo.join("README.md"), "scratch\n").expect("write README");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        Self {
            name,
            _root: root,
            home,
            outside,
            repo,
        }
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home.join("credentials")
    }

    /// Muse's own `auth.json` for this host's environment.
    fn muse_auth_file(&self) -> PathBuf {
        self.home.join(".config/muse/auth.json")
    }

    /// The launch home of `ah muse` (`$AH_HOME/agents/muse`).
    fn launch_home(&self) -> PathBuf {
        self.home.join("agents/muse")
    }

    /// The registry's credential file of account `name`.
    fn key_file(&self, name: &str) -> PathBuf {
        self.credentials_dir().join("keys").join(name).join("muse.json")
    }

    fn stored(&self, name: &str) -> Option<Value> {
        let bytes = std::fs::read(self.key_file(name)).ok()?;
        Some(serde_json::from_slice(&bytes).expect("a stored credential is JSON"))
    }

    /// `ah <args>`, isolated to this host.
    fn ah(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        for name in AMBIENT {
            cmd.env_remove(name);
        }
        cmd.args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_CACHE_HOME", self.home.join("cache"))
            .env("AH_DAEMON_DB_PATH", self.home.join("daemon.db"))
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.home.join("browser-profiles"),
            )
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("AH_LOG_LEVEL", "error")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run `cmd` feeding `stdin`; log it; fail if any secret is in its output.
    fn run(
        &self,
        mut cmd: Command,
        what: &str,
        stdin: Option<&str>,
        log: &mut FailureLog,
    ) -> Output {
        if stdin.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn ah ({what}): {e}"));
        if let Some(text) = stdin {
            let mut pipe = child.stdin.take().expect("child stdin");
            pipe.write_all(text.as_bytes()).expect("write child stdin");
        }
        let output = child.reliable_wait_with_output().expect("wait for ah");
        log.output(&format!("[{}] ah {what}", self.name), &output);
        let shown = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for secret in SECRETS {
            assert!(
                !shown.contains(secret),
                "[{}] `ah {what}` printed a credential value; log: {}",
                self.name,
                log.path().display()
            );
        }
        output
    }

    fn must(&self, args: &[&str], stdin: Option<&str>, log: &mut FailureLog) -> Output {
        let output = self.run(self.ah(args), &args.join(" "), stdin, log);
        assert!(
            output.status.success(),
            "[{}] `ah {}` failed; log: {}",
            self.name,
            args.join(" "),
            log.path().display()
        );
        output
    }

    fn must_json(&self, args: &[&str], stdin: Option<&str>, log: &mut FailureLog) -> Value {
        let output = self.must(args, stdin, log);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "`ah {}` prints JSON ({e}); log: {}",
                args.join(" "),
                log.path().display()
            )
        })
    }

    fn must_fail(&self, args: &[&str], stdin: Option<&str>, log: &mut FailureLog) -> String {
        let output = self.run(self.ah(args), &args.join(" "), stdin, log);
        assert!(
            !output.status.success(),
            "[{}] `ah {}` must be refused; log: {}",
            self.name,
            args.join(" "),
            log.path().display()
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// `ah muse` with `agent` pinned as the Muse binary, in this host's repo.
    /// `extra_env` is added to the launching environment.
    fn launch_muse(
        &self,
        agent: &Path,
        account: Option<&str>,
        extra_env: &[(&str, &str)],
        log: &mut FailureLog,
    ) -> Output {
        let repo = self.repo.to_string_lossy().into_owned();
        let mut args = vec![
            "muse",
            "--no-record",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--cwd",
            &repo,
        ];
        if let Some(account) = account {
            args.extend(["--account", account]);
        }
        args.push("say hello");
        let mut cmd = self.ah(&args);
        cmd.env("AH_MUSE_BINARY", agent);
        for (name, value) in extra_env {
            cmd.env(name, value);
        }
        self.run(cmd, &args.join(" "), None, log)
    }

    /// Share this host's wrapped UMK with `other` (the device-2 enrollment
    /// equivalent) and register the relay there.
    fn enroll_second_device(&self, other: &Host, relay: &Relay, log: &mut FailureLog) {
        let vault_dir = other.credentials_dir().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("mkdir target vault");
        std::fs::copy(
            self.credentials_dir().join("vault").join("umk.json"),
            vault_dir.join("umk.json"),
        )
        .expect("share the wrapped UMK");
        relay.register_on(other, log);
    }

    /// Paths under this host's home holding `secret`, minus `allowed`
    /// prefixes.
    fn unexpected_copies(&self, secret: &str, allowed: &[PathBuf]) -> BTreeSet<PathBuf> {
        files_containing(&self.home, secret)
            .into_iter()
            .filter(|path| !allowed.iter().any(|prefix| path.starts_with(prefix)))
            .collect()
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(status.success(), "git {args:?} failed");
}

// =============================================================================
// The relay: a real in-process ah-rest-server
// =============================================================================

struct Relay {
    harness: RestHarness,
    api_key: String,
    objects_dir: tempfile::TempDir,
}

impl Relay {
    async fn start() -> Self {
        let objects_dir = tempfile::tempdir().expect("relay objects dir");
        std::env::set_var("AH_VAULT_OBJECTS_DIR", objects_dir.path());
        let api_key = format!("sacm15-relay-key-{}", uuid::Uuid::new_v4());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!("sacm15-session-secret-{}", uuid::Uuid::new_v4())),
                deployment_mode: DeploymentMode::SingleUser,
                acp: AcpConfig {
                    enabled: false,
                    bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
                    ..AcpConfig::default()
                },
                ..ah_rest_server::ServerConfig::default()
            },
        )
        .await;
        Self {
            harness,
            api_key,
            objects_dir,
        }
    }

    fn url(&self) -> &str {
        &self.harness.rest_url
    }

    /// Every stored object's raw on-disk bytes, as text.
    fn stored_blobs(&self) -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    out.push(text);
                }
            }
        }
        let mut out = Vec::new();
        walk(self.objects_dir.path(), &mut out);
        out
    }

    fn register_on(&self, host: &Host, log: &mut FailureLog) {
        let key_file = host.outside.join(format!("{RELAY_NAME}.apikey"));
        std::fs::write(&key_file, format!("{}\n", self.api_key)).expect("write relay key");
        let key_file = key_file.to_string_lossy().into_owned();
        host.must(
            &[
                "servers",
                "add",
                RELAY_NAME,
                self.url(),
                "--api-key-file",
                &key_file,
            ],
            None,
            log,
        );
    }
}

/// The `registry.outcomes` entry of a push report for `label`.
fn outcome<'a>(report: &'a Value, label: &str) -> &'a Value {
    report["registry"]["outcomes"]
        .as_array()
        .and_then(|all| all.iter().find(|o| o["label"] == label))
        .unwrap_or_else(|| {
            panic!(
                "no outcome for {label} in {}",
                report["registry"]["outcomes"]
            )
        })
}

/// The plaintext of `host`'s sealed vault object of account `name`, opened
/// under the UMK, or `None` when the vault holds none.
fn sealed_account(host: &Host, name: &str) -> Option<Value> {
    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock the test vault");
    let object = vault.read_sealed_object(&ah_vault::object_id(name, "muse")).expect("read")?;
    let bytes = vault.open_sealed_object(&object).expect("open the sealed object");
    Some(serde_json::from_slice(&bytes).expect("a registry envelope"))
}

// =============================================================================
// Stand-in agents
// =============================================================================

/// The installed Muse Code binary, or `None`.
fn installed_muse() -> Option<PathBuf> {
    let candidates = std::env::var_os("AH_MUSE_BINARY")
        .map(PathBuf::from)
        .into_iter()
        .chain(std::env::var_os("PATH").into_iter().flat_map(|path| {
            std::env::split_paths(&path).map(|dir| dir.join("muse")).collect::<Vec<_>>()
        }))
        .chain(
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".nix-profile/bin/muse")),
        );
    candidates.into_iter().find(|path| path.is_file())
}

/// `unshare`, when an unprivileged network namespace can be created here.
fn netns_unshare() -> Option<PathBuf> {
    let unshare = [
        "/run/current-system/sw/bin/unshare",
        "/usr/bin/unshare",
        "/bin/unshare",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|path| path.is_file())?;
    let works = Command::new(&unshare)
        .args(["-rn", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    works.then_some(unshare)
}

/// `ip`, which brings the namespace's loopback up.
fn ip_tool() -> Option<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .chain([PathBuf::from("/run/current-system/sw/bin")])
        .map(|dir| dir.join("ip"))
        .find(|path| path.is_file())
}

fn python3() -> Option<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file())
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod script");
}

/// A stand-in agent that records what the launch handed it into `observed`:
/// argv, `HOME`, `XDG_CONFIG_HOME`, `TBH_CREDENTIAL_BACKEND`, whether
/// `META_API_KEY` is set and its length (never its value), and a copy of the
/// projected `auth.json` with its mode.
fn recording_agent(dir: &Path, observed: &Path) -> PathBuf {
    let script = dir.join("muse-recorder");
    write_script(
        &script,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo 'Muse Code 1.4.15 (1.4.15-R8339.1)'; exit 0; fi
if [ "$1" = "plugins" ]; then echo '{{}}'; exit 0; fi
O="{observed}"
mkdir -p "$O"
for a in "$@"; do printf '%s\n' "$a"; done > "$O/argv"
{{
  echo "HOME=$HOME"
  echo "XDG_CONFIG_HOME=$XDG_CONFIG_HOME"
  echo "TBH_CREDENTIAL_BACKEND=$TBH_CREDENTIAL_BACKEND"
  if [ "${{META_API_KEY+set}}" = set ]; then echo "META_API_KEY_LEN=${{#META_API_KEY}}"; else echo "META_API_KEY=unset"; fi
}} > "$O/env"
F="$XDG_CONFIG_HOME/muse/auth.json"
if [ -f "$F" ]; then cp "$F" "$O/auth.json"; stat -c %a "$F" > "$O/auth.mode"; fi
exit 0
"#,
            observed = observed.display()
        ),
    );
    script
}

/// The mint stand-in, run inside the namespace: answers `POST
/// /muse-code/key` with [`MINTED_KEY`] and logs each request's method, path
/// and the SHA-256 of its bearer token (never the token).
const MINT_STAND_IN: &str = r#"
import hashlib, http.server, json, sys
port_file, log_file, minted = sys.argv[1], sys.argv[2], sys.argv[3]
class Handler(http.server.BaseHTTPRequestHandler):
    def _answer(self):
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        bearer = (self.headers.get("Authorization") or "").removeprefix("Bearer ")
        with open(log_file, "a") as log:
            log.write(json.dumps({"method": self.command, "path": self.path,
                                  "bearer_sha256": hashlib.sha256(bearer.encode()).hexdigest()}) + "\n")
        if self.command == "POST" and self.path.startswith("/muse-code/key"):
            code, body = 200, {"api_key": minted, "base_url": "http://127.0.0.1:9/v1",
                               "require_payment": False, "user_full_name": "SAC M15",
                               "user_email": "sacm15@example.invalid", "is_subs_active": False}
        else:
            code, body = 404, {"error": "not served by the SAC-M15 stand-in"}
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    do_GET = do_POST = do_PUT = _answer
    def log_message(self, *args):
        pass
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(port_file + ".tmp", "w") as out:
    out.write(str(server.server_address[1]))
import os
os.rename(port_file + ".tmp", port_file)
server.serve_forever()
"#;

/// Tools the real-Muse agent needs.
struct RealMuse {
    muse: PathBuf,
    unshare: PathBuf,
    ip: PathBuf,
    python: PathBuf,
}

impl RealMuse {
    fn find() -> Result<Self, String> {
        let muse = installed_muse().ok_or("Muse Code (`muse`) is not installed on this host")?;
        let unshare = netns_unshare()
            .ok_or("an unprivileged network namespace (`unshare -rn`) is not available")?;
        let ip = ip_tool().ok_or("`ip` (iproute2) is not on PATH")?;
        let python = python3().ok_or("`python3` is not on PATH")?;
        Ok(Self {
            muse,
            unshare,
            ip,
            python,
        })
    }

    /// An agent that runs the installed `muse usage --json` with the
    /// launch's environment inside a fresh network namespace (loopback only),
    /// beside the mint stand-in when `mint` is set, and records its stdout,
    /// stderr and exit status in `observed`.
    fn agent(&self, dir: &Path, observed: &Path, mint: bool) -> PathBuf {
        let stand_in = dir.join("mint_stand_in.py");
        std::fs::write(&stand_in, MINT_STAND_IN).expect("write the mint stand-in");
        let inner = dir.join(if mint { "inner-mint.sh" } else { "inner.sh" });
        let start_mint = if mint {
            format!(
                r#""{python}" -I "{stand_in}" "$O/port" "$O/mint.log" "{minted}" 2> "$O/stand-in.err" &
srv=$!
i=0; while [ ! -s "$O/port" ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done
export TBH_MINT_BASE_URL="http://127.0.0.1:$(cat "$O/port")"
export TBH_AUTH_BASE_URL="$TBH_MINT_BASE_URL"
"#,
                python = self.python.display(),
                stand_in = stand_in.display(),
                minted = MINTED_KEY,
            )
        } else {
            "srv=\n".to_string()
        };
        write_script(
            &inner,
            &format!(
                r#"#!/bin/sh
O="{observed}"
"{ip}" link set lo up
{start_mint}"{muse}" usage --json > "$O/usage.out" 2> "$O/usage.err"
echo $? > "$O/usage.code"
if [ -n "$srv" ]; then kill "$srv"; wait "$srv" 2>/dev/null; fi
exit 0
"#,
                observed = observed.display(),
                ip = self.ip.display(),
                muse = self.muse.display(),
            ),
        );
        let script = dir.join(if mint { "muse-real-mint" } else { "muse-real" });
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then exec "{muse}" --version; fi
if [ "$1" = "plugins" ]; then echo '{{}}'; exit 0; fi
O="{observed}"
rm -f "$O/port" "$O/usage.code"
mkdir -p "$O"
exec "{unshare}" -rn "{inner}"
"#,
                muse = self.muse.display(),
                observed = observed.display(),
                unshare = self.unshare.display(),
                inner = inner.display(),
            ),
        );
        script
    }
}

/// What the real-Muse agent recorded: exit status and parsed stdout.
fn usage_result(observed: &Path) -> (Option<i32>, Option<Value>, String) {
    let code = std::fs::read_to_string(observed.join("usage.code"))
        .ok()
        .and_then(|text| text.trim().parse().ok());
    let stdout = std::fs::read_to_string(observed.join("usage.out")).unwrap_or_default();
    let stderr = std::fs::read_to_string(observed.join("usage.err")).unwrap_or_default();
    let parsed = serde_json::from_str(stdout.trim()).ok();
    (code, parsed, stderr)
}

// =============================================================================
// The four milestone tests
// =============================================================================

/// A synthetic Muse `auth.json` in a temporary `HOME` is imported, sealed and
/// listed under Muse Accounts, and its file is unchanged; a Meta-account
/// login (from `--secret-file`) is stored but kept on this device; an unknown
/// `schema_version`, an unrecognised entry and a logged-out file are refused,
/// storing nothing; no secret reaches any output or any file but the source,
/// the registry's key files and the (encrypted) vault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn sac_m15_import_muse_file_backend() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = FailureLog::new(SUITE, "import-file-backend");
    let host = Host::new("a");
    host.must(
        &["credentials", "init", "--device-name", "sacm15-a"],
        None,
        &mut log,
    );

    // --- An API key in Muse's own file: imported, sealed, listed -----------------
    let source = host.muse_auth_file();
    write_auth_file(&source, &auth_file(&api_key_entry()));
    let before_bytes = std::fs::read(&source).expect("read source");
    let before_meta = std::fs::metadata(&source).expect("stat source");
    std::thread::sleep(std::time::Duration::from_millis(20));

    let report = host.must_json(
        &["credentials", "--json", "import", "muse", "meta-file"],
        None,
        &mut log,
    );
    assert_eq!(report["action"], "imported", "{report}");
    assert!(
        report["credential_kind"].is_null(),
        "a static key: {report}"
    );
    assert!(
        report["vault_object"].is_string(),
        "an API key is sealed for every device: {report}"
    );
    assert_eq!(host.stored("meta-file"), Some(api_key_entry()));
    let sealed = sealed_account(&host, "meta-file").expect("the key is sealed in the vault");
    assert_eq!(
        sealed["credential"],
        api_key_entry(),
        "the sealed copy is the stored entry"
    );

    // The source is only read: same bytes, mode and mtime.
    let after_meta = std::fs::metadata(&source).expect("stat source");
    assert_eq!(std::fs::read(&source).expect("read source"), before_bytes);
    assert_eq!(after_meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        after_meta.modified().expect("mtime"),
        before_meta.modified().expect("mtime"),
        "import never touches Muse's file"
    );

    let listing =
        String::from_utf8_lossy(&host.must(&["credentials", "list"], None, &mut log).stdout)
            .into_owned();
    assert!(
        listing.contains("Muse Accounts") && listing.contains("meta-file"),
        "listed under Muse Accounts; log: {}",
        log.path().display()
    );

    // --- A Meta-account login, from a file the operator names -------------------
    let login_file = host.outside.join("login/config/muse/auth.json");
    write_auth_file(&login_file, &auth_file(&login_entry(true)));
    let login_path = login_file.to_string_lossy().into_owned();
    let output = host.must(
        &[
            "credentials",
            "--json",
            "import",
            "muse",
            "meta-login",
            "--secret-file",
            &login_path,
        ],
        None,
        &mut log,
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("import JSON");
    assert_eq!(report["credential_kind"], "rotating-token", "{report}");
    assert!(
        report["vault_object"].is_null(),
        "a login is not sealed: {report}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Muse Meta-account login"),
        "the import says why the login stays here; log: {}",
        log.path().display()
    );
    assert_eq!(host.stored("meta-login"), Some(login_entry(true)));
    assert!(
        sealed_account(&host, "meta-login").is_none_or(|sealed| sealed["credential"].is_null()),
        "the login is never sealed for every device"
    );

    // --- Refusals: nothing is stored --------------------------------------------
    let refuse = |document: Value, name: &str, expect: &str, log: &mut FailureLog| {
        let file = host.outside.join(format!("{name}.json"));
        write_auth_file(&file, &document);
        let file = file.to_string_lossy().into_owned();
        let stderr = host.must_fail(
            &[
                "credentials",
                "import",
                "muse",
                name,
                "--secret-file",
                &file,
            ],
            None,
            log,
        );
        assert!(stderr.contains(expect), "{name}: {stderr}");
        assert!(host.stored(name).is_none(), "{name}: nothing is stored");
    };
    refuse(
        json!({"schema_version": 2, "providers": {"meta": api_key_entry()}}),
        "future-schema",
        "schema_version 2",
        &mut log,
    );
    refuse(
        auth_file(&json!({"token": API_KEY})),
        "odd-shape",
        "unrecognised shape",
        &mut log,
    );
    let mut no_via = login_entry(true);
    no_via.as_object_mut().expect("object").remove("obtained_via");
    refuse(auth_file(&no_via), "no-via", "unrecognised shape", &mut log);

    // Logged out in Muse's own file: refused with the file-login command.
    write_auth_file(&source, &json!({"schema_version": 1, "providers": {}}));
    let stderr = host.must_fail(
        &["credentials", "import", "muse", "logged-out"],
        None,
        &mut log,
    );
    assert!(
        stderr.contains("no Muse login found")
            && stderr.contains("TBH_CREDENTIAL_BACKEND=file muse login")
            && stderr.contains("ah credentials import muse logged-out --secret-file"),
        "{stderr}"
    );
    // `--secret-file` is Muse's alone.
    let stderr = host.must_fail(
        &[
            "credentials",
            "import",
            "codex",
            "x",
            "--secret-file",
            &login_path,
        ],
        None,
        &mut log,
    );
    assert!(stderr.contains("--secret-file"), "{stderr}");

    // --- No copy anywhere else ---------------------------------------------------
    let keys = host.credentials_dir().join("keys");
    for secret in [API_KEY, ACCESS_TOKEN, REFRESH_TOKEN] {
        let stray = host.unexpected_copies(secret, std::slice::from_ref(&keys));
        assert!(
            stray.is_empty(),
            "a credential value is stored outside the registry: {stray:?}"
        );
    }
}

/// A Meta API key read from stdin is stored as a Muse account (Muse's own
/// `{"api_key"}` entry, a static key), sealed, and projected by `ah muse` as
/// the launch home's file backend: `.config/muse/auth.json`, mode 0600, with
/// `TBH_CREDENTIAL_BACKEND=file` and an inherited `META_API_KEY` blanked; the
/// key is on no argv. An empty answer stores nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn sac_m15_add_muse_api_key() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = FailureLog::new(SUITE, "add-api-key");
    let host = Host::new("a");
    host.must(
        &["credentials", "init", "--device-name", "sacm15-a"],
        None,
        &mut log,
    );

    let report = host.must_json(
        &["credentials", "--json", "add", "muse", "meta-key"],
        Some(&format!("{API_KEY}\n")),
        &mut log,
    );
    assert_eq!(report["action"], "added", "{report}");
    assert!(
        report["credential_kind"].is_null(),
        "a static key: {report}"
    );
    assert!(report["vault_object"].is_string(), "sealed: {report}");
    assert_eq!(host.stored("meta-key"), Some(api_key_entry()));
    assert_eq!(
        sealed_account(&host, "meta-key").expect("sealed")["credential"],
        api_key_entry()
    );

    let stderr = host.must_fail(
        &["credentials", "add", "muse", "empty-key"],
        Some(""),
        &mut log,
    );
    assert!(stderr.contains("no Meta API key provided"), "{stderr}");
    assert!(host.stored("empty-key").is_none(), "nothing is stored");

    // --- Projection into the launch home ----------------------------------------
    let observed = host.outside.join("observed");
    let agent = recording_agent(&host.outside, &observed);
    let output = host.launch_muse(
        &agent,
        Some("meta-key"),
        &[("META_API_KEY", AMBIENT_KEY)],
        &mut log,
    );
    assert!(
        output.status.success(),
        "ah muse failed; log: {}",
        log.path().display()
    );
    let env = std::fs::read_to_string(observed.join("env")).expect("the agent ran");
    log.note(&format!("agent environment:\n{env}"));
    let launch_home = host.launch_home();
    assert!(
        env.contains(&format!("HOME={}\n", launch_home.display())),
        "{env}"
    );
    assert!(
        env.contains(&format!(
            "XDG_CONFIG_HOME={}\n",
            launch_home.join(".config").display()
        )),
        "{env}"
    );
    assert!(env.contains("TBH_CREDENTIAL_BACKEND=file\n"), "{env}");
    assert!(
        env.contains("META_API_KEY_LEN=0\n"),
        "an inherited META_API_KEY would replace the account; it is blanked: {env}"
    );
    let projected: Value = serde_json::from_slice(
        &std::fs::read(observed.join("auth.json")).expect("the launch home holds auth.json"),
    )
    .expect("auth.json is JSON");
    assert_eq!(projected, auth_file(&api_key_entry()));
    assert_eq!(
        std::fs::read_to_string(observed.join("auth.mode")).expect("mode").trim(),
        "600"
    );
    let argv = std::fs::read_to_string(observed.join("argv")).expect("argv");
    assert!(!argv.contains(API_KEY), "the key is never on argv");

    // Only the registry, the vault (encrypted) and the launch home hold it.
    let allowed = [host.credentials_dir().join("keys"), launch_home];
    let stray = host.unexpected_copies(API_KEY, &allowed);
    assert!(stray.is_empty(), "the key is stored elsewhere: {stray:?}");
    assert!(host.unexpected_copies(AMBIENT_KEY, &[]).is_empty());
}

/// On a device that pulled the vault entry, `ah muse`'s launch home holds the
/// key in Muse's file backend and the installed `muse` reads it: `muse usage
/// --json` reports `"reason":"api_key"`, offline. On the device that imported
/// a Meta-account login, the projected login is reported logged in against
/// the mint stand-in (`"reason":"no_allowance"`), the stand-in saw the
/// login's access token, and the key Muse minted and wrote into the launch
/// home is re-imported into the account at the next launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn sac_m15_muse_launch_uses_synced_credential() {
    let _env = env_snapshot::EnvSnapshot::take();
    let real = match RealMuse::find() {
        Ok(real) => real,
        Err(reason) => {
            eprintln!("SKIP sac_m15_muse_launch_uses_synced_credential: {reason} (not a pass)");
            return;
        }
    };
    let mut log = FailureLog::new(SUITE, "launch-uses-synced-credential");
    log.note(&format!("muse: {}", real.muse.display()));
    let relay = Relay::start().await;

    // --- Device A adds the key and pushes it ---------------------------------
    let a = Host::new("a");
    a.must(
        &["credentials", "init", "--device-name", "sacm15-a"],
        None,
        &mut log,
    );
    a.must(
        &["credentials", "add", "muse", "meta-key"],
        Some(&format!("{API_KEY}\n")),
        &mut log,
    );
    relay.register_on(&a, &mut log);
    a.must(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        None,
        &mut log,
    );

    // --- Device B pulls it and launches Muse ---------------------------------
    let b = Host::new("b");
    a.enroll_second_device(&b, &relay, &mut log);
    b.must(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        None,
        &mut log,
    );
    assert_eq!(
        b.stored("meta-key"),
        Some(api_key_entry()),
        "B pulled the key"
    );

    let observed = b.outside.join("observed-key");
    let agent = real.agent(&b.outside, &observed, false);
    let output = b.launch_muse(&agent, None, &[("META_API_KEY", AMBIENT_KEY)], &mut log);
    assert!(
        output.status.success(),
        "ah muse on B; log: {}",
        log.path().display()
    );
    let (code, usage, stderr) = usage_result(&observed);
    log.note(&format!(
        "B usage: code {code:?}, stdout {usage:?}, stderr {stderr}"
    ));
    assert_eq!(
        code,
        Some(0),
        "muse reports logged in; log: {}",
        log.path().display()
    );
    assert_eq!(
        usage.as_ref().map(|usage| usage["reason"].clone()),
        Some(json!("api_key")),
        "with the projected key, not the inherited variable; log: {}",
        log.path().display()
    );
    let projected: Value = serde_json::from_slice(
        &std::fs::read(b.launch_home().join(".config/muse/auth.json")).expect("projected"),
    )
    .expect("json");
    assert_eq!(projected, auth_file(&api_key_entry()));

    // --- Device A's own Meta-account login, against the mint stand-in --------
    let login_file = a.outside.join("login/config/muse/auth.json");
    write_auth_file(&login_file, &auth_file(&login_entry(true)));
    a.must(
        &[
            "credentials",
            "import",
            "muse",
            "meta-login",
            "--secret-file",
            &login_file.to_string_lossy(),
        ],
        None,
        &mut log,
    );
    let observed = a.outside.join("observed-login");
    let agent = real.agent(&a.outside, &observed, true);
    let output = a.launch_muse(&agent, Some("meta-login"), &[], &mut log);
    assert!(
        output.status.success(),
        "ah muse on A; log: {}",
        log.path().display()
    );
    let (code, usage, stderr) = usage_result(&observed);
    log.note(&format!(
        "A usage: code {code:?}, stdout {usage:?}, stderr {stderr}"
    ));
    let mint_log = std::fs::read_to_string(observed.join("mint.log")).unwrap_or_default();
    log.note(&format!("mint stand-in requests:\n{mint_log}"));
    assert_eq!(
        code,
        Some(0),
        "the login is logged in; log: {}",
        log.path().display()
    );
    assert_eq!(
        usage.as_ref().map(|usage| usage["reason"].clone()),
        Some(json!("no_allowance")),
        "log: {}",
        log.path().display()
    );
    let access_sha = {
        use sha2::Digest as _;
        hex::encode(sha2::Sha256::digest(ACCESS_TOKEN.as_bytes()))
    };
    assert!(
        mint_log.contains("\"path\": \"/muse-code/key\"") && mint_log.contains(&access_sha),
        "Muse minted its key with the projected access token; log: {}",
        log.path().display()
    );

    // Muse wrote the minted key into the launch home; the next launch
    // re-imports it into the account.
    let rewritten: Value = serde_json::from_slice(
        &std::fs::read(a.launch_home().join(".config/muse/auth.json")).expect("rewritten"),
    )
    .expect("json");
    assert_eq!(rewritten["providers"]["meta"]["api_key"], json!(MINTED_KEY));
    assert_eq!(
        a.stored("meta-login").expect("stored")["api_key"],
        Value::Null,
        "not yet re-imported"
    );
    let output = a.launch_muse(&agent, Some("meta-login"), &[], &mut log);
    assert!(output.status.success(), "second ah muse on A");
    let stored = a.stored("meta-login").expect("stored");
    assert_eq!(
        stored["api_key"],
        json!(MINTED_KEY),
        "the minted key is kept"
    );
    assert_eq!(stored["access_token"], json!(ACCESS_TOKEN));

    // Nothing reached B but the key; nothing is anywhere else on B.
    assert!(b.stored("meta-login").is_none());
    for secret in [ACCESS_TOKEN, REFRESH_TOKEN, MINTED_KEY, AMBIENT_KEY] {
        assert!(
            b.unexpected_copies(secret, &[]).is_empty(),
            "B holds no login"
        );
    }
    let allowed = [b.credentials_dir().join("keys"), b.launch_home()];
    assert!(b.unexpected_copies(API_KEY, &allowed).is_empty());
}

/// The classification is enforced. A Meta-account login has one holder: a
/// push uploads no copy of it, `--include-rotating` refuses it (no
/// custodian: the LLM proxy does not serve Muse), and a second device that
/// pulls gets no live copy; this holds with and without a refresh token in
/// the login. The Meta API key reaches every device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn sac_m15_refresh_does_not_strand_other_holders() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = FailureLog::new(SUITE, "one-holder");
    let relay = Relay::start().await;
    let a = Host::new("a");
    a.must(
        &["credentials", "init", "--device-name", "sacm15-a"],
        None,
        &mut log,
    );
    for (name, refresh) in [("meta-login", true), ("meta-login-nort", false)] {
        let file = a.outside.join(format!("{name}/auth.json"));
        write_auth_file(&file, &auth_file(&login_entry(refresh)));
        let report = a.must_json(
            &[
                "credentials",
                "--json",
                "import",
                "muse",
                name,
                "--secret-file",
                &file.to_string_lossy(),
            ],
            None,
            &mut log,
        );
        assert_eq!(
            report["credential_kind"], "rotating-token",
            "{name}: {report}"
        );
        assert!(report["vault_object"].is_null(), "{name}: {report}");
    }
    a.must(
        &["credentials", "add", "muse", "meta-key"],
        Some(&format!("{API_KEY}\n")),
        &mut log,
    );
    relay.register_on(&a, &mut log);

    let pushed = a.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        None,
        &mut log,
    );
    let key = outcome(&pushed, "meta-key/muse");
    assert!(
        matches!(key["status"].as_str(), Some("synced" | "unchanged")),
        "the key is pushed: {key}"
    );
    for name in ["meta-login", "meta-login-nort"] {
        let login = outcome(&pushed, &format!("{name}/muse"));
        assert_eq!(login["status"], "skipped", "{name} stays here: {login}");
    }
    let refused = a.must_json(
        &[
            "credentials",
            "--json",
            "push",
            "--server",
            RELAY_NAME,
            "--include-rotating",
        ],
        None,
        &mut log,
    );
    for name in ["meta-login", "meta-login-nort"] {
        let login = outcome(&refused, &format!("{name}/muse"));
        assert_eq!(login["status"], "refused", "{name}: {login}");
        assert!(
            login["reason"]
                .as_str()
                .unwrap_or_default()
                .starts_with("rotating_login_has_no_custodian"),
            "{name}: {login}"
        );
    }
    // The relay is blind and holds no copy of the login at all.
    let blobs = relay.stored_blobs();
    assert!(!blobs.is_empty(), "the relay stored the key");
    for secret in [API_KEY, ACCESS_TOKEN, REFRESH_TOKEN] {
        assert!(
            blobs.iter().all(|blob| !blob.contains(secret)),
            "the relay holds a plaintext credential"
        );
    }
    for name in ["meta-login", "meta-login-nort"] {
        assert!(
            sealed_account(&a, name).is_none_or(|sealed| sealed["credential"].is_null()),
            "{name}: never sealed for every device"
        );
    }

    // --- A second device ----------------------------------------------------
    let b = Host::new("b");
    a.enroll_second_device(&b, &relay, &mut log);
    b.must(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        None,
        &mut log,
    );
    assert_eq!(
        b.stored("meta-key"),
        Some(api_key_entry()),
        "the key is on B"
    );
    for name in ["meta-login", "meta-login-nort"] {
        assert!(b.stored(name).is_none(), "{name}: B holds no copy");
        assert_eq!(
            a.stored(name),
            Some(login_entry(name == "meta-login")),
            "A still holds it"
        );
    }
    for secret in [ACCESS_TOKEN, REFRESH_TOKEN] {
        let copies = files_containing(&b.home, secret);
        assert!(copies.is_empty(), "B holds the login: {copies:?}");
    }
    // A sync on B changes none of it.
    b.must(
        &["credentials", "--json", "sync", "--server", RELAY_NAME],
        None,
        &mut log,
    );
    assert!(b.stored("meta-login").is_none() && b.stored("meta-login-nort").is_none());
    assert!(files_containing(&b.home, ACCESS_TOKEN).is_empty());
}
