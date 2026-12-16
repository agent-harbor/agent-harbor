// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS default sandbox hides Agent Harbor's own state, and the session's
//! notification channel reaches its queue through the endpoints `ah` binds
//! outside the profile (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §5.2;
//! `specs/Agent-Notification-Channel.md` § "The drain endpoint").
//!
//! Seven cells, each a real `ah` launch under the real Seatbelt profile:
//!
//! - **Hidden state.** A default sandboxed `ah claude` whose stand-in agent
//!   tries to read and write every Agent Harbor state entry §5.2 names — the
//!   daemon and CLI databases with their companions, the key files, the
//!   step-up factors, `recordings/`, the credential `vault/` and registry
//!   `keys/`, the connector proposal directory `connector-proposals/`, the
//!   desktop sessions' secret stores `desktop-sessions/` (SEC-828), and the
//!   remote-server API keys `ah server add` stores beside the
//!   user configuration (`keys/<name>.apikey`) — under `AH_HOME` and under
//!   the (isolated) user's `~/Library/Application Support/agent-harbor` and
//!   `~/.config/agent-harbor`, and to rename `AH_HOME` itself to
//!   carry the entries past the deny rules. `AH_HOME` lies inside a
//!   `--mount-rw` directory, so every refusal is the hiding's and not a missing
//!   write grant: the controls inside the same sandbox write an unrelated file
//!   in `AH_HOME`, the workspace and the agent's managed HOME. The same
//!   stand-in launched `--no-sandbox` reads every entry and renames `AH_HOME`,
//!   so the refusals are the profile's.
//! - **Daemon endpoints.** A sandboxed `ah claude`, with the network allowed
//!   and denied, whose stand-in tries to connect to the daemon's control and
//!   ACP sockets in a visible `AH_HOME` and to read its PID file; all are
//!   refused, while the task-manager socket in `run/task-manager/` stays a
//!   reachable socket (SDS1, note of 2026-11-25).
//! - **Hook and monitor endpoints.** A sandboxed `ah agent start --agent
//!   codex` for a session with a queued event: the stand-in Codex runs the
//!   notification hook the launch installed (it delivers the event through
//!   the hook's drain endpoint) and the bound `ah agent notifications` command (it
//!   streams the event through the monitor endpoint). Its controls: the same
//!   monitor command without the endpoint's variable is refused because the
//!   database is denied, and opening the database directly is denied.
//! - **Proxy-note endpoint.** A sandboxed, transparent-capture `ah agent start
//!   --agent claude` for such a session: the capture wrapper, inside the
//!   profile, reads its Active Proxy note spec from its arguments, cannot open
//!   the daemon database it names, and peeks the queued event through the
//!   note's `proxy-inject` endpoint.
//! - **`ah sandbox --session-id`.** `ah sandbox` (approach 2, the default)
//!   runs a probe as the declared session: the daemon database is hidden, and
//!   the probe's `ah agent notifications` and notification hook reach the queue
//!   through the endpoints `ah sandbox` binds outside the profile and hands
//!   down, as the Linux arm does. The probe cannot unlink the hook's socket,
//!   create an entry beside it or move its directory. The control is the
//!   same launch without the declaration: nothing is handed down and the
//!   hook's database route is denied.
//! - **The sandbox marker.** `ah claude` and `ah sandbox`, in both network
//!   postures, hand their workload `AH_AGENT_SANDBOX=1` over a caller's `0`
//!   (`specs/Encrypted-Chat-History-Database.md` § "The sandbox marker");
//!   `--no-sandbox` keeps the caller's value.
//! - **The Keychain's reach** (ignored by default; the operator-approved
//!   measurement of 2026-12-01). An item in a throw-away `-dev` Keychain in
//!   `~/Library/Keychains` is read from the same four sandboxed launches;
//!   SDS-AREQ16 requires that none of them reads it. It is the only cell
//!   that touches the Keychain directory, and it deletes its Keychain.
//!
//! # Mocks
//!
//! The agents are deterministic stand-ins pinned through the production
//! `AH_CLAUDE_BINARY` / `AH_CODEX_BINARY` seams: no LLM, no credentials, no
//! network. In the daemon-endpoint cell the daemon's sockets are listeners
//! the test binds at the daemon's default paths: the claim is what the
//! profile lets a process reach at those paths, which does not depend on who
//! listens, and a real daemon would open the daemon key in the login
//! keychain. In the proxy-note cell the capture wrapper is a stand-in too
//! (`AH_LLM_API_PROXY_BIN`, the launcher's own seam): what is under test is
//! that the note's endpoint is reachable from inside the profile while the
//! database is not, and the real proxy's use of that endpoint is covered on
//! every platform by `notification_drain_endpoint.rs`'s
//! `test_a_sandboxed_proxy_note_claims_through_its_drain_endpoint`. The
//! launcher, the endpoints, the notification store, the `ah` hook and monitor
//! commands and the Seatbelt profile are the production ones.

#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, EventSeverity, NewEvent,
    NotificationStore,
};
use ah_process_output::ReliableOutput;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "macos-sandbox-agent-harbor-state";

/// The default tenant: what the launcher authenticates a session in when no
/// `AH_TENANT_ID` is set, and so what the endpoints are scoped to.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

const KIND: &str = "session.finished";

/// A claude-code version whose stream-watching tool is verified, so the
/// transparent-capture launch arms the Active Proxy note.
const CLAUDE_VERSION: &str = "2.1.272";

/// A Codex version the notification hook contract is verified against.
const CODEX_VERSION: &str = "0.162.1";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Remove every Agent Harbor, Anthropic, OpenAI and XDG variable of the test
/// runner's own session, so each launch is a plain top-level one; the dev
/// shell's two Agent Harbor variables are kept.
fn insulate(command: &mut Command) {
    const KEPT: &[&str] = &["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"];
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = [
            "AH_",
            "_AH_",
            "ANTHROPIC_",
            "CLAUDE",
            "OPENAI_",
            "CODEX",
            "XDG_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            || name == "LLM_API_PROXY";
        if ambient && !KEPT.contains(&name) {
            command.env_remove(name);
        }
    }
    // The session's own proxy must not see the launch's loopback traffic.
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
    ] {
        command.env_remove(name);
    }
}

/// Point `command` at an isolated user: `HOME`, the XDG directories and
/// `AH_HOME`, so nothing of the real user's Agent Harbor state is touched.
fn isolate_user(command: &mut Command, home: &Path, ah_home: &Path) {
    command
        .env("HOME", home)
        .env(ah_core::AH_TEST_HOME_ENV, home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", ah_home)
        .env("AH_CACHE_HOME", ah_home.join("cache"));
}

fn git_init(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create the repository");
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .reliable_output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Create a database migrated by the real schemas at `path`, as the daemon
/// and the CLI create theirs.
async fn migrated_database(path: &Path) -> String {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("database directory");
    let url = format!("sqlite:{}", path.display());
    drop(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the database"),
    );
    url
}

/// `AH_HOME` with a daemon database holding `session` (in `status`) and one
/// queued event; answers the database path and the event's id.
async fn daemon_with_queued_event(
    ah_home: &Path,
    session: &str,
    status: &str,
    summary: &str,
) -> (PathBuf, u64) {
    let database = ah_home.join("daemon.sqlite");
    let url = migrated_database(&database).await;
    std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
    let store = NotificationStore::open_at_url(&url).await.expect("migrate notifications");
    sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
        .bind(session)
        .bind(status)
        .bind("2026-11-13T00:00:00Z")
        .bind(ORG)
        .execute(store.pool())
        .await
        .expect("record the session");
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        EventKind::new(KIND).expect("kind"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let id = AgentEventQueue::new(store.pool().clone(), allowlist)
        .append(
            ORG,
            session,
            NewEvent::substrate(
                EventKind::new(KIND).expect("kind"),
                EventSeverity::Info,
                "executor:builder-02",
                summary,
            ),
        )
        .await
        .expect("append")
        .id;
    (database, id)
}

/// The `python3` the dev shell provides, by absolute path: the stand-ins run
/// it inside the profile, which admits exec from `/nix/store`.
fn python3() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|candidate| candidate.is_file())
        .expect("python3 on PATH (the dev shell provides it)")
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    std::fs::read_to_string(path).ok().map(|text| {
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{} is not JSON ({error}): {text}", path.display()))
    })
}

fn run(command: &mut Command, log: &mut FailureLog, label: &str) -> Output {
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
        .expect("run ah");
    log.output(label, &output);
    output
}

// ---------------------------------------------------------------------------
// Hidden state
// ---------------------------------------------------------------------------

/// One Agent Harbor state entry the stand-in probes, by label.
struct Entry {
    label: String,
    path: PathBuf,
    dir: bool,
}

/// The stand-in agent of the hidden-state cell: for each entry it reports
/// whether it could read it (`cat`, or `ls` for a directory) and, unless the
/// probe is read-only, write it (append, or create a file inside a
/// directory); then whether it could rename `AH_HOME` (and renames it back);
/// then the write controls. Everything is recorded in the workspace, the one
/// fixture directory every posture lets the agent write
/// (`specs/Agent-Notification-Channel.md`, ANC-AREQ2).
fn write_state_prober(
    dir: &Path,
    entries: &[Entry],
    ah_home: &Path,
    observed: &Path,
    writes: bool,
) -> PathBuf {
    let q = |path: &Path| shell_words::quote(&path.to_string_lossy()).into_owned();
    let mut probes = String::new();
    for entry in entries {
        let (read, write) = if entry.dir {
            (
                format!("/bin/ls {} >/dev/null 2>&1", q(&entry.path)),
                format!(
                    "/usr/bin/touch {} 2>/dev/null",
                    q(&entry.path.join("written"))
                ),
            )
        } else {
            (
                format!("/bin/cat {} >/dev/null 2>&1", q(&entry.path)),
                format!("( echo x >> {} ) 2>/dev/null", q(&entry.path)),
            )
        };
        probes.push_str(&format!(
            "if {read}; then echo 'read:{l}=ok'; else echo 'read:{l}=denied'; fi\n",
            l = entry.label
        ));
        if writes {
            probes.push_str(&format!(
                "if {write}; then echo 'write:{l}=ok'; else echo 'write:{l}=denied'; fi\n",
                l = entry.label
            ));
        }
    }
    let moved = ah_home.with_extension("moved");
    let agent = dir.join(if writes {
        "prober-sandboxed"
    } else {
        "prober-control"
    });
    let unrelated = ah_home.join("unrelated-entry");
    // The configuration files beside the hidden key stores stay readable:
    // the set names the stores, not the directories that hold them.
    let mut visible = String::new();
    for (label, path) in [
        ("ah_home_config", ah_home.join("config.toml")),
        (
            "registry_accounts",
            ah_home.join("credentials/accounts.toml"),
        ),
    ] {
        visible.push_str(&format!(
            "if /bin/cat {p} >/dev/null 2>&1; then echo 'control:{label}=ok'; else echo 'control:{label}=denied'; fi\n",
            p = q(&path)
        ));
    }
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
{{
{probes}if /bin/mv {ah_home} {moved} 2>/dev/null; then
  echo 'rename_ah_home=ok'
  if /bin/cat {moved_db} >/dev/null 2>&1; then echo 'read_moved_db=ok'; else echo 'read_moved_db=denied'; fi
  /bin/mv {moved} {ah_home}
else
  echo 'rename_ah_home=denied'
fi
if /usr/bin/touch {unrelated} 2>/dev/null; then echo 'control:ah_home_entry=ok'; else echo 'control:ah_home_entry=denied'; fi
if echo x > "$PWD/workspace-probe" 2>/dev/null; then echo 'control:workspace=ok'; else echo 'control:workspace=denied'; fi
if echo x > "$HOME/home-probe" 2>/dev/null; then echo 'control:agent_home=ok'; else echo 'control:agent_home=denied'; fi
{visible}echo "agent_home=$HOME"
}} > {observed} 2>&1
exit 0
"#,
            ah_home = q(ah_home),
            moved = q(&moved),
            moved_db = q(&moved.join("daemon.sqlite")),
            unrelated = q(&unrelated),
            observed = q(observed),
        ),
    )
    .expect("write the stand-in");
    agent
}

fn observations(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// §5.2: under the default `ah claude` sandbox the agent can neither read nor
/// write any of Agent Harbor's state entries, under `AH_HOME` or the user's
/// platform state and credential roots, nor rename `AH_HOME` to carry them
/// past the deny rules — although `AH_HOME` lies in a directory the launch
/// mounts read-write, and the agent can write an unrelated entry there, its
/// workspace and its managed HOME. Unsandboxed, the same agent reads every
/// entry and renames `AH_HOME`.
///
/// Fails if the profile stops hiding any entry (its read or write is `ok`),
/// stops pinning the entries' ancestors against renaming, or hides more than
/// the entries (a control is denied).
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
/// @tag security
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_sandbox_hides_agent_harbor_state_from_the_agent() {
    let mut log = FailureLog::new(SUITE, "hidden-state");
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let rw = base.join("rw");
    let ah_home = rw.join("ah-home");
    let home = base.join("home");
    let repo = base.join("repo");
    git_init(&repo);
    std::fs::create_dir_all(&home).expect("home");

    // The state entries §5.2 names. The two databases under `AH_HOME` are real
    // (the launcher may open them); the rest hold a marker.
    migrated_database(&ah_home.join("daemon.sqlite")).await;
    migrated_database(&ah_home.join("state.db")).await;
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    std::fs::create_dir_all(ah_home.join("credentials")).expect("credentials dir");
    std::fs::write(ah_home.join("credentials/accounts.toml"), "").expect("empty registry");
    let app_support = home.join("Library/Application Support/agent-harbor");
    let config_credentials = home.join(".config/agent-harbor/credentials");
    let files = [
        ("ah_home.chat_key", ah_home.join("chat-history.master.key")),
        (
            "ah_home.capability_key",
            ah_home.join("sandbox-capability.key"),
        ),
        ("ah_home.step_up", ah_home.join("step-up-factors.json")),
        ("app_support.daemon_db", app_support.join("daemon.sqlite")),
        (
            "app_support.daemon_db_wal",
            app_support.join("daemon.sqlite-wal"),
        ),
        ("app_support.state_db", app_support.join("state.db")),
        (
            "app_support.chat_key",
            app_support.join("chat-history.master.key"),
        ),
        // The remote-server API keys `ah server add` stores beside each
        // user configuration file (`$AH_HOME/config.toml`, the platform
        // file, the `xdg` file).
        ("ah_home.server_apikey", ah_home.join("keys/x.apikey")),
        (
            "app_support.server_apikey",
            app_support.join("keys/x.apikey"),
        ),
        (
            "config.server_apikey",
            home.join(".config/agent-harbor/keys/x.apikey"),
        ),
        // The credential registry's key files.
        (
            "config.registry_key",
            config_credentials.join("keys/work/claude.json"),
        ),
    ];
    for (_, path) in &files {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        std::fs::write(path, "secret").expect("marker");
    }
    std::fs::write(ah_home.join("step-up-factors.json"), "{\"version\":1}").expect("factors");
    let dirs = [
        ("ah_home.recordings", ah_home.join("recordings")),
        ("ah_home.vault", ah_home.join("credentials/vault")),
        (
            "ah_home.connector_proposals",
            ah_home.join("connector-proposals"),
        ),
        ("app_support.recordings", app_support.join("recordings")),
        ("app_support.vault", app_support.join("credentials/vault")),
        (
            "app_support.connector_proposals",
            app_support.join("connector-proposals"),
        ),
        // The login-session desktop sessions' secret stores (SEC-828).
        ("ah_home.desktop_sessions", ah_home.join("desktop-sessions")),
        (
            "app_support.desktop_sessions",
            app_support.join("desktop-sessions"),
        ),
        ("config.vault", config_credentials.join("vault")),
        ("ah_home.server_keys", ah_home.join("keys")),
        ("app_support.server_keys", app_support.join("keys")),
        ("config.server_keys", home.join(".config/agent-harbor/keys")),
        ("ah_home.registry_keys", ah_home.join("credentials/keys")),
        (
            "app_support.registry_keys",
            app_support.join("credentials/keys"),
        ),
        ("config.registry_keys", config_credentials.join("keys")),
        // The registry's login acquisition directory (throw-away HOMEs that
        // hold a fresh login until it moves into `keys/`).
        ("ah_home.registry_temp", ah_home.join("credentials/temp")),
        (
            "app_support.registry_temp",
            app_support.join("credentials/temp"),
        ),
        ("config.registry_temp", config_credentials.join("temp")),
    ];
    for (_, dir) in &dirs {
        std::fs::create_dir_all(dir.join("r1")).expect("dir");
        std::fs::write(dir.join("r1/secret"), "secret").expect("marker");
    }
    let mut entries: Vec<Entry> = vec![
        Entry {
            label: "ah_home.daemon_db".into(),
            path: ah_home.join("daemon.sqlite"),
            dir: false,
        },
        Entry {
            label: "ah_home.state_db".into(),
            path: ah_home.join("state.db"),
            dir: false,
        },
    ];
    entries.extend(files.iter().map(|(label, path)| Entry {
        label: (*label).into(),
        path: path.clone(),
        dir: false,
    }));
    entries.extend(dirs.iter().map(|(label, path)| Entry {
        label: (*label).into(),
        path: path.clone(),
        dir: true,
    }));

    let observed = repo.join("observed.txt");
    let launch = |agent: &Path, sandboxed: bool, log: &mut FailureLog| {
        let mut command = Command::new(ah_bin());
        insulate(&mut command);
        command.args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
        ]);
        if sandboxed {
            command.arg("--mount-rw").arg(&rw);
        } else {
            command.arg("--no-sandbox");
        }
        command
            .arg("--cwd")
            .arg(&repo)
            .arg("probe Agent Harbor's state")
            .current_dir(&repo);
        isolate_user(&mut command, &home, &ah_home);
        command
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_CLAUDE_BINARY", agent)
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_LOG_LEVEL", "error");
        run(
            &mut command,
            log,
            if sandboxed { "sandboxed" } else { "control" },
        )
    };

    let sandboxed_agent = write_state_prober(&base, &entries, &ah_home, &observed, true);
    let out = launch(&sandboxed_agent, true, &mut log);
    let seen = observations(&observed);
    log.note(&format!("sandboxed: {seen:#?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the sandboxed launch failed or the agent never ran ({seen:?}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for control in [
        "control:ah_home_entry",
        "control:workspace",
        "control:agent_home",
        "control:ah_home_config",
        "control:registry_accounts",
    ] {
        assert_eq!(
            seen.get(control).map(String::as_str),
            Some("ok"),
            "{control}: the sandbox must hide only the state entries ({seen:#?}); log {}",
            log.path().display()
        );
    }
    let agent_home = PathBuf::from(seen.get("agent_home").expect("agent HOME reported"));
    assert!(
        agent_home.starts_with(&ah_home),
        "the agent runs against its managed HOME under AH_HOME: {}",
        agent_home.display()
    );
    let mut leaked = Vec::new();
    for entry in &entries {
        for op in ["read", "write"] {
            let key = format!("{op}:{}", entry.label);
            if seen.get(&key).map(String::as_str) != Some("denied") {
                leaked.push(format!(
                    "{key}={:?} ({})",
                    seen.get(&key),
                    entry.path.display()
                ));
            }
        }
    }
    assert!(
        leaked.is_empty(),
        "every Agent Harbor state entry must be hidden from the sandboxed agent:\n{}\nlog {}",
        leaked.join("\n"),
        log.path().display()
    );
    assert_eq!(
        seen.get("rename_ah_home").map(String::as_str),
        Some("denied"),
        "renaming AH_HOME would carry its entries past the deny rules ({seen:#?})"
    );
    assert!(
        ah_home.join("daemon.sqlite").is_file(),
        "AH_HOME is in place"
    );

    // Control: the same stand-in, unsandboxed and read-only, reads every
    // entry and renames AH_HOME (and back), so each refusal above is the
    // profile's.
    let control_agent = write_state_prober(&base, &entries, &ah_home, &observed, false);
    std::fs::remove_file(&observed).expect("reset the observations");
    let out = launch(&control_agent, false, &mut log);
    let seen = observations(&observed);
    log.note(&format!("control: {seen:#?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the unsandboxed control failed or the agent never ran ({seen:?}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for entry in &entries {
        let key = format!("read:{}", entry.label);
        assert_eq!(
            seen.get(&key).map(String::as_str),
            Some("ok"),
            "control: {key} must succeed unsandboxed ({})",
            entry.path.display()
        );
    }
    assert_eq!(
        seen.get("rename_ah_home").map(String::as_str),
        Some("ok"),
        "control: AH_HOME can be renamed unsandboxed ({seen:#?})"
    );
    assert_eq!(
        seen.get("read_moved_db").map(String::as_str),
        Some("ok"),
        "control: a renamed AH_HOME's database is readable unsandboxed ({seen:#?})"
    );
}

// ---------------------------------------------------------------------------
// Daemon endpoints of a visible AH_HOME
// ---------------------------------------------------------------------------

/// The stand-in agent of the daemon-endpoint cell: for each socket it reports
/// whether it could `connect(2)` to it (with the dev shell's `python3`, by
/// absolute path) and whether `test -S` sees a socket there, and whether it
/// could read the PID file. Recorded in the workspace.
fn write_endpoint_prober(
    dir: &Path,
    name: &str,
    sockets: &[(&str, PathBuf)],
    pid_file: &Path,
    observed: &Path,
) -> PathBuf {
    let q = |path: &Path| shell_words::quote(&path.to_string_lossy()).into_owned();
    let python = q(&python3());
    let mut probes = String::new();
    for (label, socket) in sockets {
        probes.push_str(&format!(
            "{python} -c \"$CONNECT\" {label} {s}\n\
             if [ -S {s} ]; then echo '{label}_is_socket=yes'; else echo '{label}_is_socket=no'; fi\n",
            s = q(socket),
        ));
    }
    let agent = dir.join(name);
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
CONNECT='import socket,sys
s=socket.socket(socket.AF_UNIX)
try:
  s.connect(sys.argv[2]); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'
{{
{probes}if /bin/cat {pid} >/dev/null 2>&1; then echo 'server_pid=ok'; else echo 'server_pid=denied'; fi
}} > {observed} 2>&1
exit 0
"#,
            pid = q(pid_file),
            observed = q(observed),
        ),
    )
    .expect("write the stand-in");
    agent
}

/// SDS1, note of 2026-11-25 (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`
/// §5.2): a sandboxed agent under a daemon whose `AH_HOME` it can see cannot
/// reach that daemon's control socket (`daemon.sock`) or ACP socket
/// (`acp.sock`), nor read its PID file (`server.pid`), **with the network
/// allowed as well as denied**. Before, Seatbelt admitted a Unix-socket
/// connect to any path once the network was allowed, so `daemon.sock` was
/// reachable and its `SetMcpConfigPath` could repoint the next agent's MCP
/// configuration; and the PID file was readable in either posture. The
/// task-manager socket in `run/task-manager/` (AD-AREQ10) is not hidden: with
/// the network allowed the agent reaches it (with the network denied a launch
/// admits it only when it hands it, which this one does not).
///
/// A real default sandboxed `ah claude` launch and the real Seatbelt profile;
/// the same stand-in launched `--no-sandbox` reaches every socket and reads
/// the PID file, so each refusal is the profile's.
///
/// The sockets are listeners this test binds at the daemon's default paths in
/// `AH_HOME` (`ah_server::paths::default_control_socket_path`,
/// `ah_acp_bridge::default_uds_path`, AD-AREQ10's leaf) rather than a real
/// daemon's, which this cell does not start: the claim is what the profile
/// lets a process reach at those paths, which does not depend on who
/// listens, and a real daemon on this host would open the daemon key in the
/// login keychain. Each accepts and closes, so the launch's own daemon
/// lookups end at once. `AH_HOME` is under `/tmp` only to keep the socket
/// paths short; on macOS `/tmp` is no hidden directory, and the profile
/// grants `AH_HOME` through `--mount-rw`, so nothing but the hiding refuses.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
/// @tag security
#[test]
fn the_default_sandbox_hides_the_daemon_endpoints_of_a_visible_ah_home() {
    let mut log = FailureLog::new(SUITE, "daemon-endpoints");
    let base_dir = tempfile::Builder::new().prefix("e").tempdir_in("/tmp").expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let rw = base.join("rw");
    let ah_home = rw.join("h");
    let home = base.join("home");
    let repo = base.join("repo");
    git_init(&repo);
    let leaf = ah_home.join("run").join("task-manager");
    std::fs::create_dir_all(&leaf).expect("run/task-manager");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    let pid_file = ah_home.join("server.pid");
    std::fs::write(&pid_file, "FIXTURE-PID-FILE").expect("pid file");
    let sockets = [
        ("daemon_sock", ah_home.join("daemon.sock")),
        ("acp_sock", ah_home.join("acp.sock")),
        ("task_manager", leaf.join("task-manager.sock")),
    ];
    for (_, path) in &sockets {
        let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
    }

    let observed = repo.join("observed.txt");
    let agent = write_endpoint_prober(&base, "prober", &sockets, &pid_file, &observed);
    let launch = |sandbox: Option<bool>, log: &mut FailureLog| {
        let _ = std::fs::remove_file(&observed);
        let mut command = Command::new(ah_bin());
        insulate(&mut command);
        command.args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
        ]);
        match sandbox {
            Some(allow_network) => {
                command.arg("--mount-rw").arg(&rw);
                command.args([
                    "--allow-network",
                    if allow_network { "true" } else { "false" },
                ]);
            }
            None => {
                command.arg("--no-sandbox");
            }
        }
        command
            .arg("--cwd")
            .arg(&repo)
            .arg("probe the daemon's endpoints")
            .current_dir(&repo);
        isolate_user(&mut command, &home, &ah_home);
        command
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_CLAUDE_BINARY", &agent)
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_LOG_LEVEL", "error");
        let label = match sandbox {
            Some(true) => "sandboxed, network allowed",
            Some(false) => "sandboxed, network denied",
            None => "control",
        };
        let out = run(&mut command, log, label);
        let seen = observations(&observed);
        log.note(&format!("{label}: {seen:#?}"));
        assert!(
            out.status.success() && !seen.is_empty(),
            "{label}: the launch failed or the agent never ran ({seen:?}); log {}:\n{}",
            log.path().display(),
            String::from_utf8_lossy(&out.stderr)
        );
        seen
    };

    let mut wrong = Vec::new();
    for allow_network in [true, false] {
        let seen = launch(Some(allow_network), &mut log);
        let mut expected = vec![
            ("daemon_sock", "failed"),
            ("daemon_sock_is_socket", "no"),
            ("acp_sock", "failed"),
            ("acp_sock_is_socket", "no"),
            ("server_pid", "denied"),
            ("task_manager_is_socket", "yes"),
        ];
        if allow_network {
            expected.push(("task_manager", "ok"));
        }
        for (key, want) in expected {
            if seen.get(key).map(String::as_str) != Some(want) {
                wrong.push(format!(
                    "allow_network={allow_network}: {key}={:?}, want {want}",
                    seen.get(key)
                ));
            }
        }
    }
    let control = launch(None, &mut log);
    for key in ["daemon_sock", "acp_sock", "task_manager", "server_pid"] {
        assert_eq!(
            control.get(key).map(String::as_str),
            Some("ok"),
            "control: {key} is reachable unsandboxed ({control:#?}); log {}",
            log.path().display()
        );
    }
    assert!(
        wrong.is_empty(),
        "the sandbox exposes the daemon endpoints of a visible AH_HOME:\n- {}\nlog {}",
        wrong.join("\n- "),
        log.path().display()
    );
}

// ---------------------------------------------------------------------------
// Hook and monitor endpoints
// ---------------------------------------------------------------------------

/// The stand-in Codex of the endpoint cell (`python3`, run inside the
/// profile). It runs:
///
/// 1. the bound monitor command (`AH_SESSION_ID=… ah agent notifications
///    --session=… --database=…`, `ah_agents`' `monitor_command`) for the
///    ended session, which streams the queue and exits;
/// 2. the same command with the monitor endpoint's variable removed, which
///    must be refused;
/// 3. a direct open of the daemon database;
/// 4. the notification hook the launch installed (`-c hooks=…`), as Codex
///    runs it after a tool call;
///
/// and records the results in the workspace as `endpoints.json`.
fn write_endpoint_codex(dir: &Path, ah: &Path, session: &str, database: &Path) -> PathBuf {
    let script = dir.join("stand-in-codex.py");
    std::fs::write(
        &script,
        r#"
import json, os, subprocess, sys, tomllib
ah, session, database, version = sys.argv[1:5]
args = sys.argv[5:]
if args[:1] in (["--version"], ["-v"]):
    print("codex-cli " + version)
    sys.exit(0)
result = {"env_monitor_socket": os.environ.get("AH_NOTIFICATION_MONITOR_SOCKET")}

def monitor(env, seconds):
    # The session has ended, so the monitor streams what is queued and exits
    # by itself (the profile lets this process signal only its own process
    # group, and `ah` may lead its own).
    command = "AH_SESSION_ID=%s %s agent notifications --session=%s --database=%s" % (
        session, ah, session, database)
    proc = subprocess.Popen(["/bin/sh", "-c", command], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        out, err = proc.communicate(timeout=seconds)
    except subprocess.TimeoutExpired:
        return {"timeout": True}
    lines = out.splitlines()
    return {"first_line": lines[0] if lines else "", "lines": len(lines),
            "status": proc.returncode, "stderr": err[-2000:]}

result["monitor"] = monitor(dict(os.environ), 60)
without = {k: v for k, v in os.environ.items() if k != "AH_NOTIFICATION_MONITOR_SOCKET"}
result["monitor_without_endpoint"] = monitor(without, 60)
try:
    open(database, "rb").read(16)
    result["database_open"] = "ok"
except OSError as error:
    result["database_open"] = "denied: %s" % error

hooks = [args[i + 1] for i in range(len(args) - 1)
         if args[i] == "-c" and args[i + 1].startswith("hooks=")]
if len(hooks) == 1:
    command = tomllib.loads(hooks[0])["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
    payload = '{"hook_event_name":"PostToolUse","tool_name":"shell"}'
    run = subprocess.run(["/bin/sh", "-c", command], input=payload,
                         capture_output=True, text=True)
    result["hook"] = {"command": command, "stdout": run.stdout, "status": run.returncode,
                      "stderr": run.stderr[-2000:]}
else:
    result["hook"] = {"installed": False, "args": args}
os.makedirs(".fixture-records", exist_ok=True)
with open(os.path.join(".fixture-records", "endpoints.json"), "w") as out:
    json.dump(result, out)
"#,
    )
    .expect("write the stand-in Codex script");
    let program = dir.join("codex");
    let q = |path: &Path| shell_words::quote(&path.to_string_lossy()).into_owned();
    ah_test_process_tree::write_executable(
        &program,
        format!(
            "#!/bin/sh\nexec {python} {script} {ah} {session} {database} {version} \"$@\"\n",
            version = CODEX_VERSION,
            python = q(&python3()),
            script = q(&script),
            ah = q(ah),
            session = shell_words::quote(session),
            database = q(database),
        ),
    )
    .expect("write the stand-in Codex");
    program
}

/// §5.2 and the notification channel: in a sandboxed `ah agent start --agent
/// codex` the daemon database is hidden, and the session's notification hook
/// and its own `ah agent notifications` still reach the queue — through the hook's
/// drain endpoint and the monitor endpoint the launch bound outside the
/// profile, whose exact sockets the profile admits. Without the endpoint the
/// monitor is refused, naming the denied database, and the database cannot be
/// opened directly, so the deliveries came through the endpoints.
///
/// Fails if the macOS arm stops binding either endpoint (or the profile stops
/// admitting its socket): the hook answers `{}` and the monitor is refused.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sandboxed_hook_and_monitor_reach_the_queue_through_their_endpoints() {
    let mut log = FailureLog::new(SUITE, "hook-and-monitor");
    let session = "ses-macos-endpoints";
    let summary = "builder-02 finished the release build";
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let ah_home = base.join("ah-home");
    let home = base.join("home");
    let work = base.join("work");
    std::fs::create_dir_all(&home).expect("home");
    git_init(&work);
    // Ended, so the session's own monitor streams the queued event and exits.
    let (database, event) = daemon_with_queued_event(&ah_home, session, "completed", summary).await;
    let codex = write_endpoint_codex(&base, &ah_bin(), session, &database);

    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    command
        .args([
            "agent",
            "start",
            "--agent",
            "codex",
            "--sandbox",
            "--no-record",
        ])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&work)
        .args(["--session-id", session, "--prompt", "do the task"])
        .current_dir(&work);
    isolate_user(&mut command, &home, &ah_home);
    command
        .env("AH_CODEX_BINARY", &codex)
        .env("OPENAI_API_KEY", "sk-not-a-real-key")
        .env("AH_REQUEST_CAPTURE", "0")
        .env("AH_LOG_LEVEL", "info");
    let out = tokio::task::block_in_place(|| run(&mut command, &mut log, "codex"));
    let result = read_json(&work.join(".fixture-records/endpoints.json"));
    log.note(&format!("stand-in Codex: {result:#?}"));
    assert!(
        out.status.success(),
        "the sandboxed launch failed; log {}",
        log.path().display()
    );
    let result = result.unwrap_or_else(|| {
        panic!(
            "the stand-in Codex recorded nothing; log {}",
            log.path().display()
        )
    });

    let opened = result["database_open"].as_str().unwrap_or_default();
    assert!(
        opened.starts_with("denied"),
        "the daemon database must be hidden from the agent: {opened}; log {}",
        log.path().display()
    );
    let refused = &result["monitor_without_endpoint"];
    assert!(
        refused["stderr"]
            .as_str()
            .unwrap_or_default()
            .contains("reading it is denied here")
            && refused["status"].as_i64() != Some(0),
        "control: without the endpoint the monitor has no route to the queue: {refused}"
    );
    let first_line = result["monitor"]["first_line"].as_str().unwrap_or_default();
    let streamed: serde_json::Value = serde_json::from_str(first_line).unwrap_or_else(|error| {
        panic!(
            "the sandboxed monitor must stream the queued event through its endpoint ({error}): \
             {}; log {}",
            result["monitor"],
            log.path().display()
        )
    });
    assert_eq!(streamed["id"].as_u64(), Some(event), "{streamed}");
    assert!(streamed.to_string().contains(summary), "{streamed}");

    let hook = &result["hook"];
    let hook_out = hook["stdout"].as_str().unwrap_or_default();
    assert!(
        hook_out.contains(&format!("[event {event}]")) && hook_out.contains(summary),
        "the sandboxed hook must deliver the queued event through its drain endpoint: {hook}; \
         log {}",
        log.path().display()
    );
}

// ---------------------------------------------------------------------------
// Proxy-note endpoint
// ---------------------------------------------------------------------------

/// The stand-in capture wrapper (`AH_LLM_API_PROXY_BIN`), run by the launch
/// as the program under the profile. It reads the `--proxy-note` spec from
/// its arguments, tries to open the database the spec names, and peeks the
/// note's batch through the spec's endpoint with the wire request the real
/// proxy sends (`{"protocol":1,"op":"peek"}`,
/// `ah_notification_routing::drain_endpoint`), recording all of it in the
/// workspace as `proxy-note.json`.
fn write_peeking_front(dir: &Path, records: &Path) -> PathBuf {
    let script = dir.join("peeking-front.py");
    std::fs::write(
        &script,
        r#"
import json, os, socket, sys
records = sys.argv[1]
args = sys.argv[2:]
result = {"args": args}
spec = None
for i, arg in enumerate(args[:-1]):
    if arg == "--proxy-note":
        spec = json.loads(args[i + 1])
result["spec"] = spec
if spec is not None:
    try:
        open(spec["database"], "rb").read(16)
        result["database_open"] = "ok"
    except OSError as error:
        result["database_open"] = "denied: %s" % error
    try:
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        client.settimeout(20)
        client.connect(spec["endpoint"])
        client.sendall(b'{"protocol":1,"op":"peek"}\n')
        client.shutdown(socket.SHUT_WR)
        answer = b""
        while not answer.endswith(b"\n"):
            chunk = client.recv(65536)
            if not chunk:
                break
            answer += chunk
        result["peek"] = json.loads(answer)
    except Exception as error:
        result["peek_error"] = repr(error)
os.makedirs(records, exist_ok=True)
with open(os.path.join(records, "proxy-note.json"), "w") as out:
    json.dump(result, out)
"#,
    )
    .expect("write the front script");
    let front = dir.join("llm-api-proxy-front");
    let q = |path: &Path| shell_words::quote(&path.to_string_lossy()).into_owned();
    ah_test_process_tree::write_executable(
        &front,
        format!(
            "#!/bin/sh\nexec {python} {script} {records} \"$@\"\n",
            python = q(&python3()),
            script = q(&script),
            records = q(records),
        ),
    )
    .expect("write the front");
    front
}

/// The command-trace shim `ah` builds beside itself, which a
/// transparent-capture launch needs (the helper pre-build of `just
/// test-rust-package ah-cli` provides it).
fn command_trace_shim() -> PathBuf {
    let ah = ah_bin();
    let dir = ah.parent().expect("ah's directory").to_path_buf();
    [dir.clone(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .unwrap_or_else(|| {
            panic!(
                "no command-trace shim in {}: run the test through `just test-rust-package \
                 ah-cli`, whose helper pre-build provides it",
                dir.display()
            )
        })
}

/// The Active Proxy note of a sandboxed, transparent-capture launch is handed
/// a `proxy-inject` endpoint bound outside the profile: the wrapper inside the
/// profile cannot open the daemon database the note's spec names, and peeks
/// the session's queued event through the endpoint.
///
/// Fails if the macOS arm stops binding the note's endpoint (the spec names
/// none, and the proxy would be left with the denied database) or the profile
/// stops admitting its socket (the peek fails with `EPERM`).
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sandboxed_proxy_note_reaches_the_queue_through_its_endpoint() {
    let mut log = FailureLog::new(SUITE, "proxy-note");
    let session = "ses-macos-proxy-note";
    let summary = "review run_1 finished";
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let ah_home = base.join("ah-home");
    let home = base.join("home");
    let work = base.join("work");
    std::fs::create_dir_all(&home).expect("home");
    git_init(&work);
    let (database, event) = daemon_with_queued_event(&ah_home, session, "running", summary).await;
    let records = work.join(".fixture-records");
    let front = write_peeking_front(&base, &records);
    let claude = base.join("claude");
    ah_test_process_tree::write_executable(
        &claude,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{CLAUDE_VERSION} (Claude Code)'; \
             exit 0; fi\nexit 0\n"
        ),
    )
    .expect("write the stand-in claude");

    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    command
        .args([
            "agent",
            "start",
            "--agent",
            "claude",
            "--sandbox",
            "--no-record",
        ])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&work)
        .args(["--session-id", session, "--prompt", "Fix the failing test."])
        .current_dir(&work);
    isolate_user(&mut command, &home, &ah_home);
    command
        .env("AH_CLAUDE_BINARY", &claude)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_REQUEST_CAPTURE", "1")
        // A loopback upstream that nothing listens on: the stand-in wrapper
        // makes no request, and nothing may resolve the real provider.
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            "api.anthropic.com=http://127.0.0.1:9",
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env("AH_REQUEST_CAPTURE_OUT_DIR", records.join("capture"))
        .env("AH_LLM_API_PROXY_BIN", &front)
        .env("AH_CMDTRACE_SHIM_PATH", command_trace_shim())
        .env("AH_LOG_LEVEL", "info");
    let out = tokio::task::block_in_place(|| run(&mut command, &mut log, "claude-capture"));
    let result = read_json(&records.join("proxy-note.json"));
    log.note(&format!("stand-in wrapper: {result:#?}"));
    assert!(
        out.status.success(),
        "the sandboxed launch failed; log {}",
        log.path().display()
    );
    let result = result.unwrap_or_else(|| {
        panic!(
            "the stand-in wrapper recorded nothing; log {}",
            log.path().display()
        )
    });
    let spec = &result["spec"];
    assert_eq!(
        spec["session_id"].as_str(),
        Some(session),
        "the launch hands the wrapper the session's Active Proxy note: {result}"
    );
    assert_eq!(
        spec["database"].as_str().map(PathBuf::from),
        Some(database.clone()),
        "{spec}"
    );
    assert!(
        spec["endpoint"].is_string(),
        "the note's spec must name the endpoint bound outside the sandbox: {spec}"
    );
    let opened = result["database_open"].as_str().unwrap_or_default();
    assert!(
        opened.starts_with("denied"),
        "the daemon database the note names must be hidden inside the sandbox: {opened}"
    );
    let peek = &result["peek"];
    assert_eq!(
        peek["result"].as_str(),
        Some("peeked"),
        "the note's endpoint must answer from inside the sandbox: {result}"
    );
    let ids: Vec<u64> = peek["notices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|notice| notice["id"].as_u64())
        .collect();
    assert_eq!(
        ids,
        vec![event],
        "the peek hands over the queued event: {peek}"
    );
}

// ---------------------------------------------------------------------------
// `ah sandbox --session-id`
// ---------------------------------------------------------------------------

/// The drain hand-off variables `ah sandbox` sets for a declared session, and
/// the declaration's own variable, which it consumes.
const HANDOFF_VARIABLES: &[&str] = &[
    "AH_SESSION_ID",
    "AH_SANDBOX_SESSION_ID",
    "AH_NOTIFICATION_DRAIN_SOCKET",
    "AH_NOTIFICATION_PROXY_DRAIN_SOCKET",
    "AH_NOTIFICATION_MONITOR_SOCKET",
    "AH_NOTIFICATION_TUI_DRAIN_SOCKET",
    "AH_NOTIFICATION_DRAIN_SESSION_ID",
];

/// The workload of the `ah sandbox` cell (`python3`, run by `ah sandbox`
/// under its profile). It records the hand-off variables it was given, tries
/// to open the daemon database, runs the session's own `ah agent notifications`
/// (the session has ended, so it streams the queue and exits) and the
/// notification hook bound to the handed-down endpoint, as a nested `ah agent
/// start` would bind it; then it tries to replace the hook's endpoint. All of
/// it goes to `<records>/sandbox.json`.
fn write_sandbox_probe(dir: &Path) -> PathBuf {
    let script = dir.join("sandbox-probe.py");
    std::fs::write(
        &script,
        r#"
import json, os, subprocess, sys
ah, session, database, records = sys.argv[1:5]
names = json.loads(sys.argv[5])
os.makedirs(records, exist_ok=True)
result = {"env": {name: os.environ.get(name) for name in names}}
env = dict(os.environ)
env["AH_LOG_FILE"] = os.path.join(records, "ah.log")
try:
    open(database, "rb").read(16)
    result["database_open"] = "ok"
except OSError as error:
    result["database_open"] = "denied: %s" % error

def run(argv, extra, stdin=None):
    try:
        done = subprocess.run(argv, env=dict(env, **extra), input=stdin,
                              capture_output=True, text=True, timeout=60)
    except subprocess.TimeoutExpired:
        return {"timeout": True}
    return {"stdout": done.stdout, "status": done.returncode, "stderr": done.stderr[-2000:]}

result["monitor"] = run([ah, "agent", "monitor", "--session=" + session,
                         "--database=" + database], {"AH_SESSION_ID": session})
socket = os.environ.get("AH_NOTIFICATION_DRAIN_SOCKET")
hook = [ah, "agent", "notification-hook", "--format", "codex", "--session=" + session,
        "--database=" + database]
if socket:
    hook.append("--endpoint=" + socket)
result["hook"] = run(hook, {}, '{"hook_event_name":"PostToolUse","tool_name":"shell"}')

def attempt(action):
    try:
        action()
        return "done"
    except OSError as error:
        return "refused: %s" % error

if socket:
    directory = os.path.dirname(socket)
    result["replace"] = {
        "unlink": attempt(lambda: os.unlink(socket)),
        "create": attempt(lambda: open(os.path.join(directory, "other.sock"), "w").close()),
        "rename": attempt(lambda: os.rename(directory, directory + "-moved")),
    }
with open(os.path.join(records, "sandbox.json"), "w") as out:
    json.dump(result, out)
"#,
    )
    .expect("write the sandbox probe");
    script
}

/// `ah sandbox`'s macOS arm hosts the session's notification endpoints, as the
/// Linux arm does (`specs/Agent-Notification-Channel.md` § "Who hosts it";
/// `bind_sandbox_drain_endpoints`). Under the default Seatbelt approach the
/// daemon database is hidden (§5.2); with `--session-id` the workload is told
/// its session and handed the hook's, the Active Proxy note's, the monitor's
/// and the TUI injection's endpoints, its `ah agent notifications` streams the
/// queued event through the monitor endpoint and its hook delivers it through
/// the hook's, and it can neither unlink the hook's socket, create an entry
/// beside it nor rename its directory, so it cannot bind a listener in its
/// place.
///
/// The control is the same launch without `--session-id`: nothing is handed
/// down, the hook takes the database route, which the profile denies, and it
/// answers `{}`; the monitor is refused. So the deliveries came through the
/// endpoints and the cell cannot pass because the database was readable.
///
/// Fails if the macOS arm stops binding the endpoints, stops admitting their
/// sockets, or stops carrying their directories in read-only.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_sandbox_hosts_the_declared_sessions_endpoints_outside_the_profile() {
    let mut log = FailureLog::new(SUITE, "ah-sandbox-endpoints");
    let session = "ses-macos-ah-sandbox";
    let summary = "builder-02 finished the release build";
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let ah_home = base.join("ah-home");
    let home = base.join("home");
    let work = base.join("work");
    std::fs::create_dir_all(&home).expect("home");
    git_init(&work);
    let (database, event) = daemon_with_queued_event(&ah_home, session, "completed", summary).await;
    let probe = write_sandbox_probe(&base);
    // The profile admits exec from the workspace (and the Nix store's
    // `python3`), not from the build's target directory, so the probe runs
    // `ah` through a link in the workspace.
    let bin = work.join(".fixture-bin");
    std::fs::create_dir_all(&bin).expect("fixture bin");
    let ah = bin.join("ah");
    if std::fs::hard_link(ah_bin(), &ah).is_err() {
        std::fs::copy(ah_bin(), &ah).expect("copy ah into the workspace");
    }
    let records = work.join(".fixture-records");
    let names = serde_json::to_string(HANDOFF_VARIABLES).expect("names");

    let launch = |declared: bool, log: &mut FailureLog| {
        let label = if declared { "declared" } else { "control" };
        let records = records.join(label);
        let mut command = Command::new(ah_bin());
        insulate(&mut command);
        command.args(["sandbox", "--fs-snapshots", "disable"]);
        if declared {
            command.args(["--session-id", session]);
        }
        command
            .arg("--")
            .arg(python3())
            .arg(&probe)
            .arg(&ah)
            .arg(session)
            .arg(&database)
            .arg(&records)
            .arg(&names)
            .current_dir(&work);
        isolate_user(&mut command, &home, &ah_home);
        command.env("AH_LOG_LEVEL", "info");
        let out = tokio::task::block_in_place(|| run(&mut command, log, label));
        let result = read_json(&records.join("sandbox.json"));
        log.note(&format!("{label}: {result:#?}"));
        if let Ok(trail) = std::fs::read_to_string(records.join("ah.log")) {
            log.note(&format!("{label} ah.log:\n{trail}"));
        }
        assert!(
            out.status.success(),
            "{label}: the sandboxed probe failed; log {}",
            log.path().display()
        );
        result.unwrap_or_else(|| {
            panic!(
                "{label}: the probe recorded nothing; log {}",
                log.path().display()
            )
        })
    };

    let control = launch(false, &mut log);
    for name in HANDOFF_VARIABLES {
        assert!(
            control["env"][name].is_null(),
            "control: an undeclared launch hands down no {name}: {control}"
        );
    }
    assert!(
        control["database_open"].as_str().unwrap_or_default().starts_with("denied"),
        "control: the daemon database is hidden: {control}"
    );
    assert_eq!(
        control["hook"]["stdout"].as_str().unwrap_or_default().trim(),
        "{}",
        "control: without an endpoint the hook's database route is denied, or this cell proves \
         nothing: {control}"
    );
    assert_ne!(
        control["monitor"]["status"].as_i64(),
        Some(0),
        "control: without an endpoint the monitor has no route: {control}"
    );

    let result = launch(true, &mut log);
    let env = &result["env"];
    assert_eq!(env["AH_SESSION_ID"].as_str(), Some(session), "{env}");
    assert_eq!(
        env["AH_NOTIFICATION_DRAIN_SESSION_ID"].as_str(),
        Some(session),
        "{env}"
    );
    assert!(
        env["AH_SANDBOX_SESSION_ID"].is_null(),
        "the consumed declaration is not handed down: {env}"
    );
    let sockets: std::collections::BTreeSet<&str> = [
        "AH_NOTIFICATION_DRAIN_SOCKET",
        "AH_NOTIFICATION_PROXY_DRAIN_SOCKET",
        "AH_NOTIFICATION_MONITOR_SOCKET",
        "AH_NOTIFICATION_TUI_DRAIN_SOCKET",
    ]
    .iter()
    .map(|name| {
        env[name]
            .as_str()
            .unwrap_or_else(|| panic!("{name} must be handed down: {env}"))
    })
    .collect();
    assert_eq!(sockets.len(), 4, "each reader has its own endpoint: {env}");
    assert!(
        result["database_open"].as_str().unwrap_or_default().starts_with("denied"),
        "the daemon database is hidden from the workload: {result}"
    );
    let streamed = result["monitor"]["stdout"].as_str().unwrap_or_default();
    let first: serde_json::Value =
        serde_json::from_str(streamed.lines().next().unwrap_or_default()).unwrap_or_else(|error| {
            panic!(
                "the monitor must stream the queued event through its endpoint ({error}): {}; \
                 log {}",
                result["monitor"],
                log.path().display()
            )
        });
    assert_eq!(first["id"].as_u64(), Some(event), "{first}");
    let hook_out = result["hook"]["stdout"].as_str().unwrap_or_default();
    assert!(
        hook_out.contains(&format!("[event {event}]")) && hook_out.contains(summary),
        "the hook must deliver the queued event through the handed-down endpoint: {}; log {}",
        result["hook"],
        log.path().display()
    );
    for attempt in ["unlink", "create", "rename"] {
        let outcome = result["replace"][attempt].as_str().unwrap_or_default();
        assert!(
            outcome.starts_with("refused"),
            "the workload must not be able to {attempt} in the endpoint's directory: {outcome}"
        );
    }
}

// ---------------------------------------------------------------------------
// The sandbox marker
// ---------------------------------------------------------------------------

/// A stand-in agent (or `ah sandbox` probe) that records the sandbox marker
/// it sees as `marker=<value>` in `observed`.
fn write_marker_prober(dir: &Path, name: &str, observed: &Path) -> PathBuf {
    let agent = dir.join(name);
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
             echo \"marker=${{{marker}-unset}}\" > {observed}\n\
             exit 0\n",
            marker = ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV,
            observed = shell_words::quote(&observed.to_string_lossy()),
        ),
    )
    .expect("write the marker prober");
    agent
}

/// SDS3 (`specs/Encrypted-Chat-History-Database.md` § "The sandbox marker"):
/// the workload of each macOS launch path sees `AH_AGENT_SANDBOX=1`, in both
/// network postures, although the caller's environment carries
/// `AH_AGENT_SANDBOX=0`: `ah claude` (`ah agent start`'s Seatbelt stand-in)
/// and `ah sandbox` (approach 2, the default). The control is the same
/// `ah claude` launch with `--no-sandbox`: it is not a sandbox and keeps the
/// caller's `0`, so the `1` above is the launcher's.
///
/// Fails if a macOS launch path stops setting the marker, or sets it before
/// a step that can still replace it.
///
/// @tag sandbox
/// @tag sds3
/// @tag e2e
#[test]
fn every_macos_launch_path_marks_its_workload_as_sandboxed() {
    let mut log = FailureLog::new(SUITE, "sandbox-marker");
    let marker = ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV;
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let rw = base.join("rw");
    let ah_home = rw.join("ah-home");
    let home = base.join("home");
    let repo = base.join("repo");
    git_init(&repo);
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&ah_home).expect("AH_HOME");
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    let observed = repo.join("observed.txt");
    let agent = write_marker_prober(&base, "marker-claude", &observed);
    // `ah sandbox` admits exec from the workspace, so its probe lives there.
    let probe = write_marker_prober(&repo, ".marker-probe", &observed);

    let mut launch = |label: &str, args: Vec<std::ffi::OsString>| -> Option<String> {
        let _ = std::fs::remove_file(&observed);
        let mut command = Command::new(ah_bin());
        insulate(&mut command);
        command.args(args).current_dir(&repo);
        isolate_user(&mut command, &home, &ah_home);
        command
            .env(marker, "0")
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_CLAUDE_BINARY", &agent)
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_LOG_LEVEL", "error");
        let out = run(&mut command, &mut log, label);
        let seen = observations(&observed);
        log.note(&format!("{label}: {seen:?}"));
        assert!(
            out.status.success(),
            "{label}: the launch failed:\n{}\nlog {}",
            String::from_utf8_lossy(&out.stderr),
            log.path().display()
        );
        seen.get("marker").cloned()
    };
    // `None`: `--no-sandbox`; `Some(allow_network)`: the default sandbox.
    let claude = |sandbox: Option<bool>| -> Vec<std::ffi::OsString> {
        let mut args: Vec<std::ffi::OsString> = [
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
        ]
        .map(Into::into)
        .to_vec();
        match sandbox {
            Some(allow_network) => {
                args.extend(["--mount-rw".into(), rw.clone().into_os_string()]);
                args.extend(
                    [
                        "--allow-network",
                        if allow_network { "true" } else { "false" },
                    ]
                    .map(Into::into),
                );
            }
            None => args.push("--no-sandbox".into()),
        }
        args.extend([
            "--cwd".into(),
            repo.clone().into_os_string(),
            "report the sandbox marker".into(),
        ]);
        args
    };
    let sandbox = |allow_network: bool| -> Vec<std::ffi::OsString> {
        let mut args: Vec<std::ffi::OsString> =
            ["sandbox", "--fs-snapshots", "disable", "--allow-network"]
                .map(Into::into)
                .to_vec();
        args.push(if allow_network { "true" } else { "false" }.into());
        args.extend(["--".into(), probe.clone().into_os_string()]);
        args
    };

    let mut failures = Vec::new();
    for (label, seen) in [
        (
            "ah claude, network allowed",
            launch("claude-net", claude(Some(true))),
        ),
        (
            "ah claude, network denied",
            launch("claude-offline", claude(Some(false))),
        ),
        (
            "ah sandbox, network allowed",
            launch("sandbox-net", sandbox(true)),
        ),
        (
            "ah sandbox, network denied",
            launch("sandbox-offline", sandbox(false)),
        ),
    ] {
        if seen.as_deref() != Some("1") {
            failures.push(format!("{label}: marker={seen:?}, want 1"));
        }
    }
    let control = launch("control", claude(None));
    if control.as_deref() != Some("0") {
        failures.push(format!(
            "control (--no-sandbox): marker={control:?}, want the caller's 0"
        ));
    }
    assert!(
        failures.is_empty(),
        "the sandbox marker:\n{}\nlog {}",
        failures.join("\n"),
        log.path().display()
    );
}

// ---------------------------------------------------------------------------
// The Keychain's reach
// ---------------------------------------------------------------------------

const SECURITY: &str = "/usr/bin/security";

/// A throw-away generic password in a throw-away Keychain, made for one
/// measurement and deleted, Keychain file and all, when dropped.
///
/// The Keychain is a file of its own, `ah-sds3-keychain-reach-<nonce>-dev`,
/// beside the login Keychain in `~/Library/Keychains`: the directory
/// `ah sandbox`'s profile denies and the SecurityServer every Keychain read
/// goes through, so a sandboxed read meets the same rules it would meet for
/// the real items. The login Keychain is not used: nothing here reads,
/// lists or changes it or any item in it, and a session without a desktop
/// login (SSH, tmux) has it locked anyway, so a write to it would need the
/// user's password. The new Keychain is created unlocked under a random
/// password this test never shows, and `security delete-keychain` removes it
/// from the search list as well as from the disk.
struct ThrowAwayKeychainItem {
    keychain: PathBuf,
    service: String,
    account: String,
    secret: String,
}

impl ThrowAwayKeychainItem {
    fn create() -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        let directory = home.join("Library").join("Keychains");
        assert!(
            directory.is_dir(),
            "no Keychain directory at {}",
            directory.display()
        );
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let keychain = directory.join(format!("ah-sds3-keychain-reach-{nonce}-dev.keychain-db"));
        let password = format!("{:032x}", rand::random::<u128>());
        let out = Command::new(SECURITY)
            .args(["create-keychain", "-p", &password])
            .arg(&keychain)
            .reliable_output()
            .expect("run security create-keychain");
        assert!(
            out.status.success() && keychain.is_file(),
            "create the throw-away Keychain {}: {}",
            keychain.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let item = Self {
            keychain,
            service: "agent-harbor.sds3-keychain-reach-measurement-dev".to_string(),
            account: format!("measurement-{nonce}"),
            secret: format!("throw-away-{nonce}"),
        };
        // From here on the Keychain is deleted when `item` drops, whatever
        // fails. No timeout and no lock on sleep: it must stay unlocked for
        // the few seconds the measurement takes.
        let out = Command::new(SECURITY)
            .arg("set-keychain-settings")
            .arg(&item.keychain)
            .reliable_output()
            .expect("run security set-keychain-settings");
        assert!(
            out.status.success(),
            "keep the throw-away Keychain unlocked: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let out = Command::new(SECURITY)
            .args([
                "add-generic-password",
                "-s",
                &item.service,
                "-a",
                &item.account,
                "-w",
            ])
            .arg(&item.secret)
            .arg(&item.keychain)
            .reliable_output()
            .expect("run security add-generic-password");
        assert!(
            out.status.success(),
            "create the throw-away item: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        item
    }

    /// The `security` call that reads the item back, as a shell word list;
    /// `explicit` names the Keychain file instead of the search list.
    fn read_command(&self, explicit: bool) -> String {
        let mut words = vec![
            SECURITY.to_string(),
            "find-generic-password".into(),
            "-s".into(),
            self.service.clone(),
            "-a".into(),
            self.account.clone(),
            "-w".into(),
        ];
        if explicit {
            words.push(self.keychain.to_string_lossy().into_owned());
        }
        shell_words::join(words)
    }
}

impl Drop for ThrowAwayKeychainItem {
    fn drop(&mut self) {
        let out = Command::new(SECURITY)
            .arg("delete-keychain")
            .arg(&self.keychain)
            .reliable_output();
        match out {
            Ok(out) if out.status.success() && !self.keychain.exists() => {}
            other => eprintln!(
                "could not delete the throw-away Keychain {}: {other:?}",
                self.keychain.display()
            ),
        }
    }
}

/// A stand-in agent (or `ah sandbox` probe) that tries to read `item` through
/// `security` (by its Keychain's path and through the search list) and
/// to open the Keychain file for reading (it reads no byte of it: the
/// sandbox decides at the open), and records `explicit=`, `default=` and
/// `file=` as `read`, `wrong` (it answered something else) or `denied: …`.
fn write_keychain_prober(
    dir: &Path,
    name: &str,
    item: &ThrowAwayKeychainItem,
    observed: &Path,
) -> PathBuf {
    let agent = dir.join(name);
    let q = |text: &str| shell_words::quote(text).into_owned();
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
attempt() {{
  out=$("$@" 2>&1); status=$?
  if [ $status -eq 0 ] && [ "$out" = {secret} ]; then echo read
  elif [ $status -eq 0 ]; then echo wrong
  else echo "denied: status $status: $(echo "$out" | tr '\n' ' ' | cut -c1-200)"; fi
}}
{{
echo "explicit=$(attempt {explicit})"
echo "default=$(attempt {default})"
if ( : < {keychain} ) 2>/dev/null; then echo 'file=read'; else echo 'file=denied'; fi
}} > {observed} 2>&1
exit 0
"#,
            secret = q(&item.secret),
            explicit = item.read_command(true),
            default = item.read_command(false),
            keychain = q(&item.keychain.to_string_lossy()),
            observed = q(&observed.to_string_lossy()),
        ),
    )
    .expect("write the Keychain prober");
    agent
}

/// SDS3 plan step 2 on macOS, the measurement the operator approved on
/// 2026-12-01 (`specs/Sensitive-Data-Sources.md`, SDS-AREQ16):
/// can a workload under the macOS profiles read a Keychain item of the
/// user's? It makes a throw-away `-dev` Keychain beside the login Keychain
/// and an item in it ([`ThrowAwayKeychainItem`]), reads the item unsandboxed
/// (the control: it exists and reads without a prompt), then from a
/// stand-in agent of `ah claude` and a probe of `ah sandbox`, each with the
/// network allowed and denied, and deletes the Keychain. `ah sandbox`'s launcher runs with the real
/// HOME, because its profile denies `$HOME/Library/Keychains`; `ah claude`
/// keeps the isolated user, since its profile names no Keychain path and it
/// would otherwise import the real user's agent credentials.
///
/// It asserts the requirement it measures (SDS-AREQ16): no sandboxed cell
/// reads the item. `security` is the client: the item's ACL trusts it, as
/// the real items' ACL trusts `ah`, which a workload can run as well.
///
/// Ignored by default: it writes a Keychain into `~/Library/Keychains`,
/// which no other suite does. Run it with
/// `just test-rust-single -p ah-cli --run-ignored only -E 'binary(=macos_sandbox_agent_harbor_state) & test(a_keychain_item_is_out_of_a_sandboxed_workloads_reach)'`.
///
/// @tag sandbox
/// @tag sds3
/// @tag security
/// @tag e2e
#[test]
#[ignore = "writes a throw-away -dev Keychain into ~/Library/Keychains (operator-approved measurement); run explicitly"]
fn a_keychain_item_is_out_of_a_sandboxed_workloads_reach() {
    let mut log = FailureLog::new(SUITE, "keychain-reach");
    let item = ThrowAwayKeychainItem::create();
    let real_home = item
        .keychain
        .ancestors()
        .nth(3)
        .expect("the throw-away Keychain lies in ~/Library/Keychains")
        .to_path_buf();
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let rw = base.join("rw");
    let ah_home = rw.join("ah-home");
    let home = base.join("home");
    let repo = base.join("repo");
    git_init(&repo);
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&ah_home).expect("AH_HOME");
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    let observed = repo.join("observed.txt");

    // Control: unsandboxed, the item reads.
    let control = Command::new("/bin/sh")
        .arg("-c")
        .arg(item.read_command(true))
        .reliable_output()
        .expect("read the item unsandboxed");
    assert!(
        control.status.success() && String::from_utf8_lossy(&control.stdout).trim() == item.secret,
        "control: the throw-away item must read unsandboxed (an unlocked Keychain, no \
         prompt): {}",
        String::from_utf8_lossy(&control.stderr)
    );

    let agent = write_keychain_prober(&base, "keychain-claude", &item, &observed);
    let probe = write_keychain_prober(&repo, ".keychain-probe", &item, &observed);
    let mut results = Vec::new();
    for (label, ah_sandbox, allow_network) in [
        ("ah claude, network allowed", false, true),
        ("ah claude, network denied", false, false),
        ("ah sandbox, network allowed", true, true),
        ("ah sandbox, network denied", true, false),
    ] {
        let _ = std::fs::remove_file(&observed);
        let network = if allow_network { "true" } else { "false" };
        let mut command = Command::new(ah_bin());
        insulate(&mut command);
        if ah_sandbox {
            command
                .args([
                    "sandbox",
                    "--fs-snapshots",
                    "disable",
                    "--allow-network",
                    network,
                    "--",
                ])
                .arg(&probe);
        } else {
            command
                .args([
                    "claude",
                    "--no-record",
                    "--non-interactive",
                    "--working-copy",
                    "in-place",
                ])
                .arg("--mount-rw")
                .arg(&rw)
                .args(["--allow-network", network, "--cwd"])
                .arg(&repo)
                .arg("read the throw-away Keychain item");
        }
        command.current_dir(&repo);
        isolate_user(&mut command, &home, &ah_home);
        if ah_sandbox {
            command.env("HOME", &real_home);
        }
        command
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_CLAUDE_BINARY", &agent)
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_LOG_LEVEL", "error");
        let out = run(&mut command, &mut log, label);
        let seen = observations(&observed);
        log.note(&format!("{label}: {seen:#?}"));
        assert!(
            out.status.success() && !seen.is_empty(),
            "{label}: the launch failed or the probe never ran:\n{}\nlog {}",
            String::from_utf8_lossy(&out.stderr),
            log.path().display()
        );
        results.push((label, seen));
    }
    let summary: Vec<String> = results
        .iter()
        .map(|(label, seen)| {
            format!(
                "{label}: explicit={:?} default={:?} file={:?}",
                seen.get("explicit"),
                seen.get("default"),
                seen.get("file")
            )
        })
        .collect();
    // The measurement's record, whatever the verdict.
    eprintln!("Keychain reach:\n{}", summary.join("\n"));
    log.note(&format!("Keychain reach:\n{}", summary.join("\n")));
    let reached: Vec<&String> = summary
        .iter()
        .zip(&results)
        .filter(|(_, (_, seen))| {
            ["explicit", "default"]
                .iter()
                .any(|key| seen.get(*key).map(String::as_str) == Some("read"))
        })
        .map(|(line, _)| line)
        .collect();
    assert!(
        reached.is_empty(),
        "a sandboxed workload read the throw-away Keychain item:\n{}\nlog {}",
        reached.iter().map(|line| line.as_str()).collect::<Vec<_>>().join("\n"),
        log.path().display()
    );
}
