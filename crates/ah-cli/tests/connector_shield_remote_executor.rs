// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7f** (operator decision E): a launch on a
//! remote executor (`--sandbox-profile devcontainer` or `vm`) whose connectors
//! declare `shield_patterns` is refused before any side effect. So is (M7d,
//! operator decision F3) one under a third-party grant whose connectors
//! declare credentials, `[[executor_credentials]]` included (the platform's
//! Third-Party-Web-Integration.md § "Department SaaS connector hosts through
//! the out-of-uid broker", rule 9), which the built-in `quickbooks-accounting`
//! is checked for.
//!
//! The patterns run only in the session's `llm-api-proxy`, which only the
//! local launch hands them to. A remote executor receives the Extension set as
//! a pre-materialized bundle and nothing in it applies the patterns, so the
//! launch is refused right after the enablement gate, before argument
//! validation, the executor's boot or the bundle.
//!
//! The test runs the real `ah agent start` binary against a real Extension
//! store under its own `AH_HOME`, for both remote executor kinds. The fixture
//! launch has no prompt and `--non-interactive`, so a launch that passes the
//! refusal stops at argument validation, which is the control's proof that it
//! got past the check; no executor is ever booted.
//!
//! # Mocks
//!
//! None.
//!
//! Each test writes its full output under
//! `target/test-logs/connector-shield-remote-executor/` and prints the path
//! only on failure.

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/user_profile.rs"]
mod user_profile;

/// A per-test log file; its path and size are printed only when the test
/// panics.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/connector-shield-remote-executor");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The message argument validation refuses the fixture launch with: its
/// presence proves the launch passed the shield-pattern refusal.
const PAST_THE_CHECK: &str = "--non-interactive with no prompt";

/// What the refusal says, whichever executor kind.
const REFUSAL: &str = "declare shield_patterns";

/// Install a read-only connector `name` declaring `patterns` into `store`. It
/// declares a skill and no MCP server, so nothing needs the Connector Tool
/// Gateway.
fn install_connector(store: &Path, name: &str, patterns: &[&str]) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).expect("create the connector directory");
    let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
    fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} connector\"\n\
             categories = [\"saas-connector\"]\n\n[[skills]]\npath = \"SKILL.md\"\n\n\
             [connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.{name}.example\"]\n\
             read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\nforbidden_tools = [\"*\"]\n\
             shield_patterns = [{}]\n",
            list.join(", "),
            tool = name.replace('-', "_"),
        ),
    )
    .expect("write the manifest");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n"),
    )
    .expect("write the skill");
}

/// Run `ah agent start --non-interactive --sandbox-profile <kind>
/// --with <connector>` with no prompt, returning (success, stderr).
fn launch(
    log: &mut TestLog,
    home: &Path,
    repo: &Path,
    kind: &str,
    connector: &str,
) -> (bool, String) {
    launch_with_grant(log, home, repo, kind, connector, false)
}

/// [`launch`], under a third-party grant (`AH_THIRD_PARTY_GRANT=1`) when
/// `grant`.
fn launch_with_grant(
    log: &mut TestLog,
    home: &Path,
    repo: &Path,
    kind: &str,
    connector: &str,
    grant: bool,
) -> (bool, String) {
    let repo_arg = repo.to_string_lossy().to_string();
    let args = [
        "agent",
        "start",
        "--agent",
        "gemini",
        "--non-interactive",
        "--sandbox-profile",
        kind,
        "--with",
        connector,
        "--cwd",
        &repo_arg,
    ];
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(repo)
        .env("AH_HOME", home)
        .envs(user_profile::user_profile_env(&home.join("profile")))
        .args(args);
    for key in [
        "AH_API_BASE_URL",
        "AH_REMOTE_SERVER",
        "AH_DAEMON_DB_PATH",
        "AH_LIB_DIR",
        "AH_THIRD_PARTY_GRANT",
    ] {
        command.env_remove(key);
    }
    if grant {
        command.env("AH_THIRD_PARTY_GRANT", "1");
    }
    let output = command.reliable_output().expect("run the ah binary");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.record(format!(
        "$ {}ah {}\nstatus: {}\nstdout:\n{}\nstderr:\n{stderr}\n",
        if grant { "AH_THIRD_PARTY_GRANT=1 " } else { "" },
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout)
    ));
    (output.status.success(), stderr)
}

/// A connector declaring `shield_patterns` is refused on both remote executor
/// kinds before argument validation, naming the connector, its patterns and
/// the remote executor; the same launch of a connector declaring none passes
/// the check and stops at argument validation.
#[test]
fn a_remote_executor_launch_with_a_shield_pattern_connector_is_refused() {
    let mut log = TestLog::new("remote-executor-shield-patterns");
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".agents")).expect("create the repository");
    install_connector(
        &home.join("extensions"),
        "ledger-a",
        &["iban", "routing_number"],
    );
    install_connector(&home.join("extensions"), "ledger-plain", &[]);

    for kind in ["vm", "devcontainer"] {
        let (ok, stderr) = launch(&mut log, &home, &repo, kind, "ledger-a");
        assert!(!ok, "{kind}: the launch is refused");
        for needle in [
            "connector(s) [\"ledger-a\"] declare shield_patterns [\"iban\", \"routing_number\"]",
            &format!("the agent runs in a remote executor (--sandbox-profile {kind})"),
            "would reach the provider untokenized",
        ] {
            assert!(
                stderr.contains(needle),
                "{kind}: missing {needle:?} in:\n{stderr}"
            );
        }
        assert!(
            !stderr.contains(PAST_THE_CHECK),
            "{kind}: refused before argument validation:\n{stderr}"
        );

        // Control: no declared pattern, no refusal.
        let (ok, stderr) = launch(&mut log, &home, &repo, kind, "ledger-plain");
        assert!(!ok, "{kind}: the control stops at argument validation");
        assert!(!stderr.contains(REFUSAL), "{kind}: not refused:\n{stderr}");
        assert!(
            stderr.contains(PAST_THE_CHECK),
            "{kind}: past the check:\n{stderr}"
        );
    }
}

/// Operator decision F3 on the remote-executor route (Department SaaS
/// Connectors M7d): under a third-party grant a launch of a connector
/// declaring a credential (read-only, no shield patterns) on a remote executor
/// never starts.
///
/// Since Sandbox Profiles SBP-M3 every launch reduces its selection through
/// the policy floor first, and under a third-party grant the floor pins the
/// sandbox profile to `third_party_native_minimal_v1`: selecting `vm` or
/// `devcontainer` there is refused with `third_party_sandbox_profile_required`
/// before the connector check, which is therefore unreachable on this route
/// until SBP-M10 routes grant sessions (the check itself is unit-tested in
/// `agent::extensions_launch`). So the grant rows assert that refusal, for the
/// credentialed connector and for one without a credential alike; the control
/// without the grant still passes the connector check and stops at argument
/// validation.
#[test]
fn a_remote_executor_launch_of_a_credentialed_connector_is_refused_in_a_third_party_session() {
    let mut log = TestLog::new("remote-executor-third-party-credentials");
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".agents")).expect("create the repository");
    install_connector(&home.join("extensions"), "ledger-keyed", &[]);
    let manifest = home.join("extensions").join("ledger-keyed").join("extension.toml");
    let mut text = fs::read_to_string(&manifest).expect("read the manifest");
    text.push_str(
        "\n[[credentials]]\nname = \"ledger-key\"\nservice = \"ledger\"\nkind = \"api_key\"\n\
         inject_as = { env = \"LEDGER_API_KEY\" }\n",
    );
    fs::write(&manifest, text).expect("add the credential");
    install_connector(&home.join("extensions"), "ledger-plain", &[]);

    for kind in ["vm", "devcontainer"] {
        for connector in ["ledger-keyed", "ledger-plain"] {
            let (ok, stderr) = launch_with_grant(&mut log, &home, &repo, kind, connector, true);
            assert!(!ok, "{kind} {connector}: the launch is refused");
            assert!(
                stderr.contains("third_party_sandbox_profile_required"),
                "{kind} {connector}: the policy floor refuses the selection:\n{stderr}"
            );
            assert!(
                !stderr.contains(PAST_THE_CHECK),
                "{kind} {connector}: refused before argument validation:\n{stderr}"
            );
        }

        // Control: without the grant the credentialed connector passes the
        // check and stops at argument validation.
        {
            let (connector, grant) = ("ledger-keyed", false);
            let (ok, stderr) = launch_with_grant(&mut log, &home, &repo, kind, connector, grant);
            assert!(
                !ok,
                "{kind} {connector}: the control stops at argument validation"
            );
            assert!(
                !stderr.contains("third_party_no_store session"),
                "{kind} {connector} (grant {grant}): not refused:\n{stderr}"
            );
            assert!(
                stderr.contains(PAST_THE_CHECK),
                "{kind} {connector} (grant {grant}): past the check:\n{stderr}"
            );
        }
    }
}

/// The platform's Third-Party-Web-Integration.md § "Department SaaS connector
/// hosts through the out-of-uid broker", rule 9 (last bullet) and decision 5,
/// on the remote-executor route: under a third-party grant the built-in
/// `quickbooks-accounting`, which declares only `[[executor_credentials]]`,
/// never starts on either remote executor kind.
///
/// Since Sandbox Profiles SBP-M3 the policy floor refuses a `vm` or
/// `devcontainer` selection under a third-party grant
/// (`third_party_sandbox_profile_required`) before the connector checks, as
/// in `a_remote_executor_launch_of_a_credentialed_connector_is_refused_in_a_third_party_session`,
/// so the executor-only credential refusal is unreachable on this route until
/// SBP-M10 routes grant sessions; it is unit-tested in `agent::extensions_launch`
/// (`an_executor_only_connector_is_refused_in_a_third_party_no_store_session`).
/// The grant row asserts the floor's refusal and that neither connector check
/// fired. Control: without the grant the same launch is refused by the
/// shield-pattern check only, not as a third-party session, which shows the
/// built-in connector resolves and reaches the connector checks.
#[test]
fn a_remote_executor_launch_of_quickbooks_is_refused_in_a_third_party_session() {
    let mut log = TestLog::new("remote-executor-third-party-executor-only");
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".agents")).expect("create the repository");

    for kind in ["vm", "devcontainer"] {
        let (ok, stderr) =
            launch_with_grant(&mut log, &home, &repo, kind, "quickbooks-accounting", true);
        assert!(!ok, "{kind}: the launch is refused");
        assert!(
            stderr.contains("third_party_sandbox_profile_required"),
            "{kind}: the policy floor refuses the selection:\n{stderr}"
        );
        assert!(
            !stderr.contains(REFUSAL),
            "{kind}: the floor fires before the shield-pattern check:\n{stderr}"
        );
        assert!(
            !stderr.contains("third_party_no_store session"),
            "{kind}: the floor fires before the credential check:\n{stderr}"
        );
        assert!(
            !stderr.contains(PAST_THE_CHECK),
            "{kind}: refused before argument validation:\n{stderr}"
        );

        let (ok, stderr) = launch(&mut log, &home, &repo, kind, "quickbooks-accounting");
        assert!(
            !ok,
            "{kind}: the control is refused by the shield-pattern check"
        );
        assert!(
            !stderr.contains("third_party_no_store session"),
            "{kind}: not refused as a third-party session:\n{stderr}"
        );
        assert!(
            stderr.contains("connector(s) [\"quickbooks-accounting\"] declare shield_patterns"),
            "{kind}: refused by the shield-pattern check:\n{stderr}"
        );
    }
}
