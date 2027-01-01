// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
#[cfg(target_os = "linux")]
use crate::agent::necessary_services::assemble_base_egress_allowlist;
#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
use clap::Parser;
use std::collections::HashMap;

/// An isolated working-copy request must never silently run in place in the
/// operator's source tree: when no isolated (or handed-over) workspace was
/// prepared and the launch is not one of the legitimate run-here cases, the
/// launch is refused (`isolated_launch_lacks_its_workspace` returns true).
#[test]
fn isolated_launch_without_a_prepared_workspace_is_refused() {
    // Isolated request (worktree / cow-overlay / auto=Isolated), nothing
    // prepared, not remote, cwd neither isolated nor an entered branch view:
    // running here would fall back to in-place in the source tree -> refuse.
    for mode in [
        WorkingCopyMode::Worktree,
        WorkingCopyMode::CowOverlay,
        WorkingCopyMode::Isolated,
    ] {
        assert!(
            isolated_launch_lacks_its_workspace(false, false, mode, false, false, false),
            "an isolated {mode:?} launch with no prepared workspace must be refused"
        );
    }

    // Every legitimate run-here case must NOT be refused:
    // explicit in-place is the operator's choice,
    assert!(!isolated_launch_lacks_its_workspace(
        false,
        false,
        WorkingCopyMode::InPlace,
        false,
        false,
        false
    ));
    // an isolated workspace was prepared,
    assert!(!isolated_launch_lacks_its_workspace(
        true,
        false,
        WorkingCopyMode::Worktree,
        false,
        false,
        false
    ));
    // a handed-over workspace drives a re-run inside a view,
    assert!(!isolated_launch_lacks_its_workspace(
        false,
        true,
        WorkingCopyMode::Worktree,
        false,
        false,
        false
    ));
    // a remote sandbox prepares its own workspace,
    assert!(!isolated_launch_lacks_its_workspace(
        false,
        false,
        WorkingCopyMode::Worktree,
        true,
        false,
        false
    ));
    // the cwd is itself an isolated workspace (nested launch),
    assert!(!isolated_launch_lacks_its_workspace(
        false,
        false,
        WorkingCopyMode::Worktree,
        false,
        true,
        false
    ));
    // or the cwd is inside an entered branch view.
    assert!(!isolated_launch_lacks_its_workspace(
        false,
        false,
        WorkingCopyMode::Worktree,
        false,
        false,
        true
    ));
}

/// The agent-home credential-ownership check must not log the credential
/// registry's *source* when the registry fails to load.
///
/// `ah_credentials::Error::Toml` renders the TOML decoder diagnostic, and
/// that diagnostic quotes the offending line of `accounts.toml` verbatim —
/// a line that can itself be a secret. Commit `3d48bd312` established the
/// rule for `resolve_account`; this WARN is the same leak on the ordinary
/// `ah agent start` path, where it fires without any opt-in and lands in
/// whatever log sink the launch is wired to.
///
/// The WARN must stay useful rather than be blanked, so this also pins that
/// it still reports the account, the agent and a variant-derived
/// classification of the failure.
///
/// The leak assertion is made over the **whole** captured log rather than
/// line by line: `toml::de::Error` renders multi-line and puts the offending
/// source on a continuation line, so a per-line assertion passes while the
/// secret is being written.
#[tokio::test]
#[serial_test::parallel(env)]
async fn agent_home_ownership_check_does_not_log_the_registry_source() {
    use std::io::Write as _;
    use tracing::instrument::WithSubscriber as _;

    let log_path = std::env::temp_dir().join(format!(
        "ah-agent-home-ownership-registry-{}.log",
        uuid::Uuid::new_v4()
    ));
    std::fs::write(
        &log_path,
        "starting agent-home ownership WARN leak regression\n",
    )
    .unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .with_writer(std::sync::Mutex::new(
            std::fs::OpenOptions::new().append(true).open(&log_path).unwrap(),
        ))
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);

    let storage = tempfile::TempDir::new().expect("credentials storage");
    let credentials_config = ah_credentials::CredentialsConfig {
        storage_path: Some(storage.path().to_path_buf()),
        ..Default::default()
    };
    std::fs::write(
        credentials_config.accounts_file().unwrap(),
        "secret = start-ownership-secret-canary INVALID",
    )
    .unwrap();
    let account = ah_credentials::Account::new("pinned".to_string(), AgentSoftware::Codex);

    let multiple =
        AgentStartArgs::has_multiple_active_accounts_for_agent(&credentials_config, &account)
            .with_subscriber(dispatch.clone())
            .await;
    assert!(
        !multiple,
        "an unloadable registry cannot prove multiple active accounts; log: {}",
        log_path.display()
    );

    drop(dispatch);
    let captured = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        !captured.contains("canary"),
        "the credential registry source leaked into the ownership-check WARN; log: {}\n{captured}",
        log_path.display()
    );
    assert!(
        captured.contains(
            "Could not load credential registry while checking agent-home credential ownership"
        ),
        "the WARN must still be emitted; log: {}\n{captured}",
        log_path.display()
    );
    assert!(
        captured.contains("pinned") && captured.contains("malformed TOML"),
        "the WARN must still name the account and classify the failure; log: {}\n{captured}",
        log_path.display()
    );
    writeln!(
        std::fs::OpenOptions::new().append(true).open(&log_path).unwrap(),
        "ownership check warned with a classification and without the registry source"
    )
    .unwrap();
}

// ==================================================================
// Home isolation — an isolated caller must be able to redirect every
// location a launch writes to.
//
// nextest runs each test in its own process, so the `set_var` calls
// below cannot race a sibling test.
// ==================================================================

/// Launching an agent materializes an AH-managed HOME and fills it with
/// seeded agent configuration and projected credentials (`.claude.json`,
/// `.codex/auth.json`, …). A caller that isolated itself must get all of
/// that inside its own directory.
///
/// This is the regression for the `dirs::home_dir()` leak, and it fails on
/// the old code on **both** platform families — which is the whole point,
/// because the defect was invisible on Linux:
///
/// * Windows: `dirs::home_dir()` is `SHGetKnownFolderPath(FOLDERID_Profile)`
///   and ignores `HOME`/`USERPROFILE`, so the old body resolved the
///   developer's real `C:\Users\<user>\.agent-harbor` and wrote agent state
///   into it.
/// * unix: `dirs::home_dir()` reads `$HOME`, so the old body resolved the
///   *decoy* rather than the home the caller actually asked for.
#[test]
#[serial_test::serial(env)]
fn ah_managed_state_root_stays_inside_an_isolated_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    let isolated = tempfile::TempDir::new().expect("isolated home");
    let decoy = tempfile::TempDir::new().expect("decoy home");

    std::env::remove_var("AH_HOME");
    std::env::set_var("HOME", decoy.path());
    std::env::set_var("USERPROFILE", decoy.path());
    std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

    let root = ah_managed_state_root().expect("resolve AH state root");
    let agent_home = AgentStartArgs::managed_agent_home_path(&root, AgentSoftware::Claude);
    let seeded_config = agent_home.join(".claude.json");

    assert_eq!(
        root,
        isolated.path().join(".agent-harbor"),
        "AH state must live under the isolated home"
    );
    assert!(
        seeded_config.starts_with(isolated.path()),
        "a launch would seed {} — outside the isolated home {}",
        seeded_config.display(),
        isolated.path().display()
    );

    // Without this the expectation would be one the buggy code already met
    // on some platform, and the regression would not actually be pinned.
    assert_ne!(
        dirs::home_dir(),
        Some(isolated.path().to_path_buf()),
        "fixture is meaningless: dirs::home_dir() already agrees with the \
         isolated home, so this test would pass on the unfixed code"
    );
}

/// An explicit `AH_HOME` still outranks the home resolution — that is the
/// override most harnesses and the review path use, and collapsing it into
/// the home lookup would break session isolation.
#[test]
#[serial_test::serial(env)]
fn ah_managed_state_root_prefers_an_explicit_ah_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    let ah_home = tempfile::TempDir::new().expect("ah home");
    let other = tempfile::TempDir::new().expect("other home");

    std::env::set_var("AH_HOME", ah_home.path());
    std::env::set_var(ah_core::AH_TEST_HOME_ENV, other.path());

    assert_eq!(
        ah_managed_state_root().expect("resolve AH state root"),
        ah_home.path().to_path_buf()
    );
}

/// A relative `AH_HOME` is resolved against the current directory: the agent's
/// `HOME` and the sandbox's mounts are built from the root.
#[test]
#[serial_test::serial(env)]
fn ah_managed_state_root_makes_a_relative_ah_home_absolute() {
    let _env = crate::test_env::EnvSnapshot::take();
    std::env::set_var("AH_HOME", "relative-ah-home");
    assert_eq!(
        ah_managed_state_root().expect("resolve AH state root"),
        std::env::current_dir().expect("current directory").join("relative-ah-home")
    );
}

/// A `..` in `AH_HOME` is resolved, through the directory a link leads to:
/// the sandbox refuses to bind a path that contains one.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn ah_managed_state_root_resolves_parent_components() {
    let _env = crate::test_env::EnvSnapshot::take();
    let scratch = tempfile::tempdir().expect("scratch");
    let base = scratch.path().canonicalize().expect("canonical scratch");
    let inner = base.join("real").join("inner");
    std::fs::create_dir_all(&inner).expect("fixture dir");
    std::os::unix::fs::symlink(&inner, base.join("link")).expect("link");
    for (ah_home, want) in [
        ("real/../state", "state"),
        ("link/../state", "real/state"),
        ("missing/../state", "state"),
    ] {
        std::env::set_var("AH_HOME", base.join(ah_home));
        assert_eq!(
            ah_managed_state_root().expect("resolve AH state root"),
            base.join(want),
            "AH_HOME={ah_home}"
        );
    }
}

/// The directories the Linux sandbox hides in a state root it cannot hide
/// whole (`MANAGED_AGENT_DIR_NAMES`) are the ones launches write.
#[test]
fn managed_agent_dir_names_cover_what_launches_write() {
    let root = Path::new("/state-root");
    for written in [
        AgentStartArgs::managed_agent_home_path(root, AgentSoftware::Claude),
        crate::agent_config_launch::session_dir(root),
        root.join(super::host_home_projection::HOST_HOME_PROJECTIONS_DIR).join("one"),
    ] {
        assert!(
            ah_domain_types::agent_harbor_state::MANAGED_AGENT_DIR_NAMES
                .iter()
                .any(|name| written.parent() == Some(root.join(name).as_path())),
            "{} is in none of the hidden directories",
            written.display()
        );
    }
}

/// An empty `AH_HOME` is not a directory. Taking it literally would root
/// AH's state at the process cwd, which is how "my agent HOME appeared in
/// the middle of my repo" bugs happen.
#[test]
#[serial_test::serial(env)]
fn ah_managed_state_root_treats_empty_ah_home_as_unset() {
    let _env = crate::test_env::EnvSnapshot::take();
    let isolated = tempfile::TempDir::new().expect("isolated home");

    std::env::set_var("AH_HOME", "");
    std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

    assert_eq!(
        ah_managed_state_root().expect("resolve AH state root"),
        isolated.path().join(".agent-harbor")
    );
}

/// The `[telemetry.otel]` table a launcher hands on, as `AH_TELEMETRY_OTEL`,
/// naming credential variables of its own beside the presets' defaults.
fn telemetry_table_naming_its_own_credentials() -> String {
    let table: ah_config_types::telemetry::OtelConfig = serde_json::from_value(serde_json::json!({
        "enabled": false,
        "preset": "custom",
        "endpoint": "http://127.0.0.1:9",
        "api_key_env": "OUR_TABLE_API_KEY",
        "headers_env": { "x-our-team": "OUR_TABLE_HEADER" },
    }))
    .expect("a [telemetry.otel] table");
    serde_json::to_string(&table).expect("serialize the table")
}

/// The telemetry vendors' credentials stop at the processes that export
/// (OpenTelemetry export M8, specs/OpenTelemetry-Observability-Export.md
/// § "Exporter Lifecycle"). Two of `ah agent start`'s launch paths, each read
/// from what the agent really gets:
///
/// - every arm but the Linux sandbox's starts the agent with this process's
///   environment: after the launch's scrub (`scrub_internal_env_vars`) a real
///   child's `/proc/self/environ` holds none of them, and the exporting
///   wrapper still gets them (`withheld_vendor_credentials`);
/// - the Linux sandbox arm builds the agent's environment
///   (`build_sandbox_process_environment`): none gets in, from the parent or
///   from a command entry.
///
/// The `raw-tls-mitm-launch` child and the recorder's child have their own
/// tests (`llm-api-proxy`'s `telemetry_credentials_stop_at_the_wrapper`,
/// `ah-recorder`'s `a_recorded_agent_inherits_no_telemetry_vendor_credential`).
#[test]
#[serial_test::serial(env)]
fn test_an_agent_inherits_no_telemetry_vendor_credential() {
    let _env = crate::test_env::EnvSnapshot::take();
    let table = telemetry_table_naming_its_own_credentials();
    let credentials = [
        "LANGFUSE_PUBLIC_KEY",
        "LANGFUSE_SECRET_KEY",
        "DD_API_KEY",
        "HONEYCOMB_API_KEY",
        "OUR_TABLE_API_KEY",
        "OUR_TABLE_HEADER",
    ];
    const VALUE: &str = "telemetry-vendor-credential-value";

    // The arms that start the agent with this process's environment.
    std::env::set_var(ah_otel::TELEMETRY_OTEL_ENV, &table);
    for name in credentials {
        std::env::set_var(name, VALUE);
    }
    std::env::set_var("AH_M8_KEPT_MARKER", "kept-marker");
    scrub_internal_env_vars();
    let child = std::process::Command::new("cat")
        .arg("/proc/self/environ")
        .reliable_output()
        .expect("run a child");
    let seen = String::from_utf8_lossy(&child.stdout).replace('\0', "\n");
    assert!(
        seen.contains("AH_M8_KEPT_MARKER=kept-marker"),
        "vacuity guard: {seen}"
    );
    assert!(
        !seen.contains(VALUE),
        "the agent inherits a vendor credential:\n{seen}"
    );
    let withheld = crate::telemetry::withheld_vendor_credentials();
    for name in credentials {
        assert!(
            withheld.iter().any(|(held, value)| held == name && value == VALUE),
            "the exporting wrapper would not get {name}: {withheld:?}"
        );
    }

    // The Linux sandbox arm.
    #[cfg(target_os = "linux")]
    {
        let mut parent = vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            (ah_otel::TELEMETRY_OTEL_ENV.to_string(), table.clone()),
        ];
        parent.extend(credentials.iter().map(|name| (name.to_string(), VALUE.to_string())));
        let command: Vec<(String, Option<String>)> = credentials
            .iter()
            .map(|name| (name.to_string(), Some(VALUE.to_string())))
            .collect();
        let environment = build_sandbox_process_environment(parent, command);
        assert!(
            environment.iter().any(|(key, value)| key == "PATH" && value == "/usr/bin:/bin"),
            "vacuity guard: {environment:?}"
        );
        let leaked: Vec<_> = environment.iter().filter(|(_, value)| value == VALUE).collect();
        assert!(
            leaked.is_empty(),
            "the sandboxed agent would get {leaked:?}"
        );
    }
}

// ==================================================================
// EG3 — the base egress allowlist always includes the agent's LLM
// endpoint so a sandboxed agent can reach its model.
// (Gated to Linux because the callers `llm_endpoint_egress_hosts` and
// `assemble_base_egress_allowlist` are Linux-only: they only exist to
// seed the in-netns filtering resolver's allowlist.)
// ==================================================================

/// Observed 2026-10-07: an empty-start `--agent claude` runs through
/// `claude-code-acp` as `AgentSoftware::Acp`, whose generic default endpoint
/// is OpenRouter, so the restricted sandbox allowlisted `openrouter.ai` and
/// Claude could not resolve `api.anthropic.com` (ENOTFOUND). The egress
/// planner must use the agent behind the adapter.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_acp_launch_allowlists_the_adapters_own_provider() {
    let claude = egress_agent_software(AgentSoftware::Acp, Some("claude-code-acp"));
    assert_eq!(
        llm_endpoint_egress_hosts(None, &[], claude),
        vec!["api.anthropic.com".to_string()]
    );
    assert_eq!(
        egress_agent_software(
            AgentSoftware::Acp,
            Some("/nix/store/x/bin/claude-agent-acp")
        ),
        AgentSoftware::Claude
    );
    assert_eq!(
        egress_agent_software(AgentSoftware::Acp, Some("codex-acp --flag")),
        AgentSoftware::Codex
    );
    assert_eq!(
        egress_agent_software(AgentSoftware::Acp, Some("/nix/store/x/bin/agy acp --flag")),
        AgentSoftware::AntiGravity
    );
    assert_eq!(
        egress_agent_software(AgentSoftware::Acp, Some("/nix/store/x/bin/mcode acp")),
        AgentSoftware::MinimaxCode
    );
    // A native launch and an unknown adapter are unchanged.
    assert_eq!(
        egress_agent_software(AgentSoftware::Claude, Some("codex-acp")),
        AgentSoftware::Claude
    );
    assert_eq!(
        egress_agent_software(AgentSoftware::Acp, Some("my-custom-acp")),
        AgentSoftware::Acp
    );
}

/// An explicit `--llm-api` / proxy URL is authoritative: its host (and only
/// its host, no scheme/port/path) is the LLM egress host.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_llm_host_from_explicit_api_server() {
    let hosts =
        llm_endpoint_egress_hosts(Some("http://localhost:8080/v1"), &[], AgentSoftware::Codex);
    assert_eq!(hosts, vec!["localhost".to_string()]);

    let hosts = llm_endpoint_egress_hosts(
        Some("https://proxy.internal.example:9000"),
        // A base-URL env is present but the explicit override wins.
        &[(
            "OPENAI_BASE_URL".to_string(),
            "https://ignored.example".to_string(),
        )],
        AgentSoftware::Codex,
    );
    assert_eq!(hosts, vec!["proxy.internal.example".to_string()]);
}

/// With no explicit override, a base-URL env the launcher injected for a
/// non-default provider is honoured (accurate for e.g. OpenRouter accounts).
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_llm_host_from_base_url_env() {
    let hosts = llm_endpoint_egress_hosts(
        None,
        &[(
            "OPENAI_BASE_URL".to_string(),
            "https://openrouter.ai/api/v1".to_string(),
        )],
        AgentSoftware::Codex,
    );
    assert_eq!(hosts, vec!["openrouter.ai".to_string()]);
}

/// W1 host review round 3 of 397298971, item 3: a sandbox reaches the
/// host's loopback only at the port of the agent's own LLM endpoint, when
/// that endpoint is the slirp host address — never the REST server's port
/// or any other, and nothing for an endpoint elsewhere.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn host_loopback_ports_are_only_the_llm_endpoints_own() {
    assert_eq!(
        llm_endpoint_host_loopback_ports(Some("http://10.0.2.2:36127/v1"), &[]),
        vec![36127]
    );
    assert_eq!(
        llm_endpoint_host_loopback_ports(
            Some("https://api.openai.com/v1"),
            // The explicit override wins over the env, as for the hosts.
            &[(
                "OPENAI_BASE_URL".to_string(),
                "http://10.0.2.2:4000".to_string()
            )],
        ),
        Vec::<u16>::new()
    );
    assert_eq!(
        llm_endpoint_host_loopback_ports(
            None,
            &[
                (
                    "ANTHROPIC_BASE_URL".to_string(),
                    "http://10.0.2.2".to_string()
                ),
                // Not an LLM base URL: never a reason to open the host.
                (
                    "AH_SERVER_URL".to_string(),
                    "http://10.0.2.2:3001".to_string()
                ),
            ],
        ),
        vec![80]
    );
    assert!(llm_endpoint_host_loopback_ports(Some("http://127.0.0.1:8080"), &[]).is_empty());
    assert!(llm_endpoint_host_loopback_ports(None, &[]).is_empty());
}

/// With neither an explicit override nor a base-URL env, the agent's default
/// provider endpoint is used (Claude → api.anthropic.com, Codex →
/// api.openai.com). This is the common `ah claude --allow-dynamic-domains`
/// production shape.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_llm_host_falls_back_to_agent_default_provider() {
    assert_eq!(
        llm_endpoint_egress_hosts(None, &[], AgentSoftware::Claude),
        vec!["api.anthropic.com".to_string()]
    );
    assert_eq!(
        llm_endpoint_egress_hosts(None, &[], AgentSoftware::Codex),
        vec!["api.openai.com".to_string()]
    );
}

/// The base allowlist admits the LLM host ALONGSIDE Extra-declared hosts when
/// the firewall is active, and dedupes case-insensitively.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_base_allowlist_includes_llm_host_when_firewall_active() {
    let extras = vec!["mcp.vendor.example".to_string()];
    let llm = vec!["api.anthropic.com".to_string()];
    let assembled = assemble_base_egress_allowlist(&extras, &llm, true);
    assert_eq!(
        assembled,
        vec![
            "mcp.vendor.example".to_string(),
            "api.anthropic.com".to_string()
        ]
    );

    // Deduped case-insensitively when the LLM host already appears.
    let extras = vec!["API.Anthropic.com".to_string()];
    let assembled =
        assemble_base_egress_allowlist(&extras, &["api.anthropic.com".to_string()], true);
    assert_eq!(assembled, vec!["API.Anthropic.com".to_string()]);
}

/// When the firewall is INACTIVE (no resolver control channel, no Extra
/// hosts), the LLM host is NOT added — a plain open-network launch must never
/// be silently forced onto the deny-by-default dynamic path.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_base_allowlist_stays_empty_when_firewall_inactive() {
    let assembled = assemble_base_egress_allowlist(&[], &["api.anthropic.com".to_string()], false);
    assert!(
        assembled.is_empty(),
        "LLM host must not be added when the egress firewall is inactive: {assembled:?}"
    );
}

/// The `--allow-dynamic-domains` case: an empty Extra host list but an active
/// firewall (resolver control channel wired) still admits the LLM host, so a
/// real agent launched with only the domain knob can reach its model.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_dynamic_domains_only_still_admits_llm_host() {
    let assembled = assemble_base_egress_allowlist(&[], &["api.anthropic.com".to_string()], true);
    assert_eq!(assembled, vec!["api.anthropic.com".to_string()]);
}

/// A network-isolated launch gets an uplink only behind a concrete LLM
/// allowlist. DNS names use the dynamic resolver, while a hermetic proxy's
/// IP literal uses the static nftables list and cannot accidentally widen
/// general egress.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn eg3_network_isolated_launch_allows_only_its_llm_endpoint() {
    let _log = create_test_log("eg3-network-isolated-llm-uplink");

    let hostname_plan =
        sandbox_egress_plan(false, false, &[], &["proxy.internal.example".to_string()]);
    assert!(hostname_plan.allow_internet);
    assert_eq!(
        hostname_plan.allowlist_hosts,
        vec!["proxy.internal.example".to_string()]
    );
    assert!(hostname_plan.allowlist_ips.is_empty());

    let ip_plan = sandbox_egress_plan(false, false, &[], &["192.0.2.44".to_string()]);
    assert!(ip_plan.allow_internet);
    assert!(ip_plan.allowlist_hosts.is_empty());
    assert_eq!(
        ip_plan.allowlist_ips,
        vec!["192.0.2.44".parse::<std::net::IpAddr>().unwrap()]
    );

    let no_destination_plan = sandbox_egress_plan(false, false, &[], &[]);
    assert!(!no_destination_plan.allow_internet);
    assert!(no_destination_plan.allowlist_hosts.is_empty());
    assert!(no_destination_plan.allowlist_ips.is_empty());
}

/// The measured case from
/// issue `2026-10-07-sandbox-failures-are-all-blamed-on-disabled-network-egress`, closed in `2ef5b1a7f4`:
/// a default launch (no `--allow-network`) whose agent's LLM endpoint is
/// known. The planner gives that sandbox a restricted uplink, so a failure
/// in it — the one measured was a missing `slirp4netns` — must not be
/// headlined as "egress is disabled" with advice to enable it.
///
/// The plan is the one `sandbox_egress_plan` produces for those inputs, not
/// a hand-built struct, so the cell fails if the headline and the planner
/// stop agreeing about what a default launch gets.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn a_failure_in_a_restricted_egress_sandbox_is_not_blamed_on_egress() {
    let plan = sandbox_egress_plan(false, false, &[], &["api.anthropic.com".to_string()]);
    assert!(
        plan.allow_internet,
        "premise: a default launch with a known LLM host gets an uplink"
    );

    let context = sandbox_agent_execution_context(&plan);

    assert_eq!(context, "Failed to execute agent in sandbox");
    assert!(!context.contains("egress"), "{context}");
    assert!(!context.contains("--allow-network"), "{context}");
}

/// A sandbox that really had no egress — no LLM host could be determined
/// and nothing else armed the firewall — says so, because an agent that
/// needs its model cannot work there and the reader has to know. It says it
/// as a note about the sandbox, after the headline, not as the cause: the
/// cause is in the error chain the headline sits above.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn a_sandbox_with_no_egress_says_so_as_a_note_not_as_the_cause() {
    let plan = sandbox_egress_plan(false, false, &[], &[]);
    assert!(
        !plan.allow_internet,
        "premise: nothing gives this sandbox an uplink"
    );

    let context = sandbox_agent_execution_context(&plan);

    assert!(
        context.starts_with("Failed to execute agent in sandbox (note: "),
        "{context}"
    );
    assert!(context.contains("had no network egress"), "{context}");
    assert!(context.contains("--allow-network true"), "{context}");
    assert!(!context.contains("egress is disabled. Retry"), "{context}");
}

/// SSH-Remote-Sessions gap #1: the command-trace shim injection must merge
/// with the `LD_PRELOAD` ALREADY pending on the agent config (e.g. the
/// AgentHarborFS FS-interpose shim set by `remote::remote_agent_env`), NOT with
/// `ah`'s own (empty) process env. Both shims must end up colon-joined so the
/// agent's file ops AND its launched commands are interposed. The regression
/// this guards: reading `std::env::var("LD_PRELOAD")` and then
/// `config.env("LD_PRELOAD", ..)` OVERWROTE the FS shim, leaking the agent's
/// file edits to the local disk.
///
/// @tag ah-cli ssh-remote-sessions m12 gap1
/// @spec specs/SSH-Remote-Sessions.md
#[test]
#[serial_test::serial(env)]
fn prepend_path_var_in_config_merges_with_pending_fs_shim() {
    let _env = crate::test_env::EnvSnapshot::take();
    let fs_shim = "/lib/libagentharborfs_interpose_shim.so";
    let cmdtrace_shim = Path::new("/lib/libah_command_trace_shim.so");

    // The agent config already carries the FS-interpose shim (as
    // `remote_agent_env` sets it, flowing in via --agent-flags).
    let config = AgentLaunchConfig::new("/home/agent").env("LD_PRELOAD", fs_shim);

    let merged = prepend_path_var_in_config(&config, "LD_PRELOAD", cmdtrace_shim);

    // BOTH shims must be present, command-trace first (prepended).
    assert_eq!(
        merged,
        format!("{}:{}", cmdtrace_shim.display(), fs_shim),
        "the merge must combine the command-trace shim with the FS-interpose \
         shim already pending on the config"
    );

    // When the config has no pending LD_PRELOAD, fall back to the (here
    // empty) process env: just the command-trace shim.
    // SAFETY: single-threaded unit test; we explicitly clear the var.
    unsafe { std::env::remove_var("LD_PRELOAD") };
    let empty = AgentLaunchConfig::new("/home/agent");
    assert_eq!(
        prepend_path_var_in_config(&empty, "LD_PRELOAD", cmdtrace_shim),
        cmdtrace_shim.display().to_string(),
        "with no pending value and an empty process env, only the \
         command-trace shim is set (local passthrough non-regression)"
    );

    // The last pending entry wins (env_vars is applied last-wins by
    // `Command::envs`), and a duplicate shim is not doubled.
    let dup = AgentLaunchConfig::new("/home/agent")
        .env("LD_PRELOAD", fs_shim)
        .env("LD_PRELOAD", cmdtrace_shim.to_string_lossy().into_owned());
    assert_eq!(
        prepend_path_var_in_config(&dup, "LD_PRELOAD", cmdtrace_shim),
        cmdtrace_shim.display().to_string(),
        "merging a shim already present in the pending value must not duplicate it"
    );
}

#[test]
#[serial_test::parallel(env)]
fn daemon_endpoints_from_pid_file_uses_rest_and_fleet() {
    let pid = crate::daemon::DaemonPidFile {
        pid: std::process::id(),
        version: "test".to_string(),
        started_at: "2026-06-22T00:00:00Z".to_string(),
        control_sock: PathBuf::from("/tmp/ah.sock"),
        rest: Some(crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 3001,
        }),
        fleet: Some(crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 33749,
        }),
        ..Default::default()
    };

    let endpoints = daemon_endpoints_from_pid_file(Some(&pid), 3999);

    assert_eq!(endpoints.base_url, "http://127.0.0.1:3001");
    assert_eq!(
        endpoints.fleet_url.as_deref(),
        Some("https://127.0.0.1:33749")
    );
    assert!(endpoints.fleet_required);
}

#[test]
#[serial_test::parallel(env)]
fn daemon_endpoints_from_pid_file_falls_back_to_rest_port_and_brackets_ipv6() {
    let pid = crate::daemon::DaemonPidFile {
        pid: std::process::id(),
        version: "test".to_string(),
        started_at: "2026-06-22T00:00:00Z".to_string(),
        control_sock: PathBuf::from("/tmp/ah.sock"),
        fleet: Some(crate::daemon::RestEndpoint {
            host: "::1".to_string(),
            port: 4433,
        }),
        ..Default::default()
    };

    let endpoints = daemon_endpoints_from_pid_file(Some(&pid), 3999);

    assert_eq!(endpoints.base_url, "http://127.0.0.1:3999");
    assert_eq!(endpoints.fleet_url.as_deref(), Some("https://[::1]:4433"));
}

#[test]
#[serial_test::parallel(env)]
fn vm_session_daemon_options_start_fleet_enabled_daemon_with_payload_identity() {
    let opts = vm_session_daemon_options_for(
        PathBuf::from("/opt/agent-harbor/bin/ah"),
        PathBuf::from("/tmp/ah-daemon.log"),
        PathBuf::from("/tmp/server.pid"),
        PathBuf::from("/tmp/control.sock"),
        vec![
            (OsString::from("AH_TEST_ENV"), OsString::from("1")),
            (
                OsString::from("AH_DAEMON_PID_FILE"),
                OsString::from("/tmp/stale.pid"),
            ),
            (
                OsString::from("AH_DAEMON_CONTROL_SOCK"),
                OsString::from("/tmp/stale.sock"),
            ),
        ],
    );

    let expected_args: Vec<OsString> = [
        "/opt/agent-harbor/bin/ah",
        "--log-file",
        "/tmp/ah-daemon.log",
        "server",
        "start",
        "--no-access-point-loop",
        "--fleet-listen",
        "127.0.0.1:0",
        "--rest-port",
        "0",
        "--acp-uds",
        "/tmp/acp.sock",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();

    assert_eq!(opts.pid_file_path, PathBuf::from("/tmp/server.pid"));
    assert_eq!(opts.control_sock_path, PathBuf::from("/tmp/control.sock"));
    assert_eq!(opts.spawn_args, expected_args);
    assert_eq!(
        opts.overall_timeout,
        ah_server::client::daemon_discovery_timeout()
    );
    assert!(opts.spawn_env.contains(&(OsString::from("AH_TEST_ENV"), OsString::from("1"))));
    assert!(opts.spawn_env.contains(&(
        OsString::from("AH_DAEMON_PID_FILE"),
        OsString::from("/tmp/server.pid")
    )));
    assert!(opts.spawn_env.contains(&(
        OsString::from("AH_DAEMON_CONTROL_SOCK"),
        OsString::from("/tmp/control.sock")
    )));
    assert!(
        opts.spawn_env
            .contains(&(OsString::from("AH_SOCKET_DIR"), OsString::from("/tmp")))
    );
    assert!(!opts.spawn_env.iter().any(|(_, value)| value == OsStr::new("/tmp/stale.pid")));
    assert!(!opts.spawn_env.iter().any(|(_, value)| value == OsStr::new("/tmp/stale.sock")));
    assert!(opts.expected_version.is_some());
    assert!(opts.expected_version.as_deref().is_some_and(|version| {
        version.contains("|runtime-tools:") && version.contains("cloud-localds=")
    }));
    assert!(opts.spawn_env.iter().any(|(key, value)| {
        key == OsStr::new("AH_DAEMON_PAYLOAD_VERSION")
            && value == OsStr::new(opts.expected_version.as_deref().unwrap())
    }));
}

#[test]
#[serial_test::serial(env)]
fn vm_session_daemon_context_preserves_ah_home_paths_across_internal_env_scrub() {
    let _env = crate::test_env::EnvSnapshot::take();
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME");
    let _home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _pid = EnvVarGuard::remove("AH_DAEMON_PID_FILE");
    let _control = EnvVarGuard::remove("AH_DAEMON_CONTROL_SOCK");
    // `AH_SOCKET_DIR` outranks `AH_HOME` for the control socket, and the
    // test harness (scripts/run-test-suite.sh) exports it for every run.
    let _socket_dir = EnvVarGuard::remove("AH_SOCKET_DIR");
    let _task_socket = EnvVarGuard::set("AH_TASK_MANAGER_SOCKET", "/tmp/leaked-task.sock");

    let context = vm_session_daemon_context_from_current_env();
    scrub_internal_env_vars();

    assert_eq!(std::env::var_os("AH_HOME"), None);
    assert_eq!(context.pid_file_path, ah_home.path().join("server.pid"));
    assert_eq!(
        context.control_sock_path,
        ah_home.path().join("daemon.sock")
    );
    assert!(
        context.spawn_env.contains(&(
            OsString::from("AH_HOME"),
            ah_home.path().as_os_str().to_os_string()
        )),
        "daemon spawn env should retain AH_HOME for DB/state isolation"
    );
    assert!(
        !context
            .spawn_env
            .iter()
            .any(|(key, _)| key == OsStr::new("AH_TASK_MANAGER_SOCKET")),
        "daemon spawn env must not leak task-manager session env"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn wait_for_vm_session_daemon_endpoints_rejects_live_daemon_without_fleet() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("server.pid");
    crate::daemon::write_pid_file_atomic(
        &pid_file,
        &crate::daemon::DaemonPidFile {
            pid: std::process::id(),
            version: "test".to_string(),
            started_at: "2026-06-22T00:00:00Z".to_string(),
            control_sock: dir.path().join("daemon.sock"),
            rest: Some(crate::daemon::RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 3001,
            }),
            ..Default::default()
        },
    )
    .expect("write pid file");

    let err = wait_for_vm_session_daemon_endpoints_with_grace(
        &pid_file,
        std::time::Duration::from_secs(5),
        std::time::Duration::from_millis(1),
    )
    .await
    .expect_err("daemon without fleet must be incompatible");
    let message = format!("{err:#}");

    assert!(
        message.contains("remained incompatible with VM session launch"),
        "error should explain incompatible live daemon: {message}"
    );
    assert!(
        message.contains("fleet endpoint"),
        "error should name missing fleet endpoint: {message}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn qemu_guest_callback_rewrites_loopback_daemon_urls_to_host_gateway() {
    let args = vm_orch_test_args("vm", "qemu", "linux");

    assert_eq!(
        guest_callback_url_for_vm_session("http://127.0.0.1:46395", &args).unwrap(),
        "http://10.0.2.2:46395/"
    );
    assert_eq!(
        guest_callback_url_for_vm_session("https://localhost:59552", &args).unwrap(),
        "https://10.0.2.2:59552/"
    );
    assert_eq!(
        guest_callback_url_for_vm_session("https://[::1]:59552", &args).unwrap(),
        "https://10.0.2.2:59552/"
    );
}

#[test]
#[serial_test::parallel(env)]
fn qemu_guest_callback_preserves_non_loopback_daemon_urls() {
    let args = vm_orch_test_args("vm", "qemu", "linux");

    assert_eq!(
        guest_callback_url_for_vm_session("http://192.0.2.10:46395", &args).unwrap(),
        "http://192.0.2.10:46395/"
    );
}

#[test]
#[serial_test::parallel(env)]
fn non_qemu_guest_callback_preserves_loopback_daemon_urls() {
    let args = vm_orch_test_args("vm", "tart", "macos");

    assert_eq!(
        guest_callback_url_for_vm_session("http://127.0.0.1:46395", &args).unwrap(),
        "http://127.0.0.1:46395"
    );
}

#[test]
#[serial_test::serial(env, remote_session_task_label_env)]
fn remote_session_task_label_uses_recorder_task_prompt_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-session-task-label-env");
    let _guard = EnvVarGuard::set(RECORD_TASK_PROMPT_ENV, "  ah review security reviewer  ");

    assert_eq!(
        remote_session_task_label_from_env().as_deref(),
        Some("ah review security reviewer"),
        "remote VM/devcontainer session metadata should reuse the concise recorder task label"
    );
}

#[test]
#[serial_test::serial(env, remote_session_task_label_env)]
fn remote_session_task_label_omits_blank_recorder_task_prompt_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-session-task-label-blank-env");
    let _guard = EnvVarGuard::set(RECORD_TASK_PROMPT_ENV, "   \n\t  ");

    assert_eq!(
        remote_session_task_label_from_env(),
        None,
        "blank recorder task labels must not override the real execution prompt"
    );
}

#[test]
#[serial_test::parallel(env)]
fn vm_session_owner_ids_do_not_treat_foreground_review_session_as_task() {
    let log = create_test_log("vm-session-owner-ids-foreground-review");
    let _failure_log = FailureLog(log.clone());
    let foreground_session = "7d27c42a-0974-4b2f-86f4-fe28fe65af51";

    let foreground = vm_session_owner_ids(None, Some(foreground_session));
    assert_eq!(
        foreground,
        (None, Some(foreground_session)),
        "a recorder-created foreground review session must be sent only as parent_session_id; log={}",
        log.display()
    );

    let task_backed = vm_session_owner_ids(
        Some("  persisted-team-task  "),
        Some("  recorder-parent-session  "),
    );
    assert_eq!(
        task_backed,
        (Some("persisted-team-task"), Some("recorder-parent-session")),
        "an explicit AH_TASK_ID must remain a distinct, server-verified task link; log={}",
        log.display()
    );

    let blank_task = vm_session_owner_ids(Some(" \n\t "), Some(foreground_session));
    assert_eq!(
        blank_task,
        (None, Some(foreground_session)),
        "blank task input must not claim ownership or suppress the authorized parent; log={}",
        log.display()
    );
    append_test_log(
        &log,
        "foreground task_id=None parent_session_id=7d27c42a-0974-4b2f-86f4-fe28fe65af51; explicit task remains separate; blank task omitted",
    );
}

#[test]
#[serial_test::parallel(env)]
fn remote_session_prompt_uses_resolved_launch_config_prompt() {
    let _log = create_test_log("remote-session-prompt-config");
    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.prompt = None;
    let config = AgentLaunchConfig::new("/tmp/ah-remote-session-home").prompt("review prompt body");

    assert_eq!(
        remote_session_prompt(&config, &args),
        Some("review prompt body"),
        "VM/devcontainer REST launches must forward prompts resolved from --prompt-file"
    );
}

#[test]
#[serial_test::parallel(env)]
fn remote_session_prompt_falls_back_to_agent_args_prompt() {
    let _log = create_test_log("remote-session-prompt-args-fallback");
    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.prompt = Some("inline prompt body".to_string());
    let config = AgentLaunchConfig::new("/tmp/ah-remote-session-home");

    assert_eq!(
        remote_session_prompt(&config, &args),
        Some("inline prompt body"),
        "legacy callers that populate AgentStartArgs.prompt directly should keep working"
    );
}

struct EnvVarGuard {
    key: &'static str,
    original: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn preserve(key: &'static str) -> Self {
        Self {
            key,
            original: std::env::var_os(key),
        }
    }

    fn set(key: &'static str, value: &str) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }

    fn remove(key: &'static str) -> Self {
        let original = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, original }
    }

    fn set_path(key: &'static str, value: &Path) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.original {
            std::env::set_var(self.key, value);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

fn create_test_log(test_name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("ah-cli-{test_name}-{}.log", uuid::Uuid::new_v4()));
    std::fs::write(&path, format!("starting {test_name}\n")).expect("test log should be created");
    path
}

struct FailureLog(PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

struct ResultFailureLog {
    path: PathBuf,
    completed: bool,
}

impl ResultFailureLog {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for ResultFailureLog {
    fn drop(&mut self) {
        if !self.completed && !std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn append_test_log(path: &Path, message: &str) {
    use std::io::Write as _;

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("test log should remain writable");
    writeln!(file, "{message}").expect("test log entry should be written");
}

#[test]
#[serial_test::parallel(env)]
fn agent_completion_reports_retryable_workspace_cleanup_failure() {
    let log = create_test_log("agent-completion-reports-workspace-cleanup-failure");
    let _failure_log = FailureLog(log.clone());
    let error = combine_agent_execution_and_workspace_cleanup::<()>(
        Err(anyhow::anyhow!("agent exited unsuccessfully")),
        Err(anyhow::anyhow!("exact ZFS absence was not confirmed")),
    )
    .expect_err("both failures must remain visible");
    let rendered = format!("{error:#}");
    assert!(rendered.contains("agent exited unsuccessfully"));
    assert!(rendered.contains("workspace cleanup remains retryable"));
    assert!(rendered.contains("exact ZFS absence was not confirmed"));

    let cleanup_only = combine_agent_execution_and_workspace_cleanup(
        Ok(()),
        Err(anyhow::anyhow!("cleanup failed")),
    )
    .expect_err("successful execution must not hide cleanup failure");
    assert!(cleanup_only.to_string().contains("cleanup failed"));
    std::fs::write(
        &log,
        format!("combined_error={rendered}\ncleanup_only={cleanup_only:#}\n"),
    )
    .expect("write test log");
}

/// A launch that removed the clone it prepared exits with the agent's
/// status — an exit code verbatim, a signal death as that signal — even
/// when the clone could not be removed; the removal failure is handed
/// back for the user's warning instead. A re-run that produced no status
/// still fails the launch, with both failures visible.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn a_launch_ends_with_the_agents_status_even_when_its_workspace_stays() {
    use std::os::unix::process::ExitStatusExt;

    let log = create_test_log("launch-ends-with-agent-status-when-workspace-stays");
    let _failure_log = FailureLog(log.clone());
    let busy = || anyhow::anyhow!("cannot destroy 'pool/ws-ah_branch_x': dataset is busy");

    let exited = launch_status_after_workspace_cleanup(
        Ok(std::process::ExitStatus::from_raw(7 << 8)),
        Err(busy()),
    )
    .expect("the agent's status survives a failed removal");
    assert_eq!(exited.status.code(), Some(7));
    assert!(
        exited
            .unremoved_workspace
            .as_deref()
            .is_some_and(|why| why.contains("dataset is busy")),
        "{exited:?}"
    );

    let killed = launch_status_after_workspace_cleanup(
        Ok(std::process::ExitStatus::from_raw(libc::SIGTERM)),
        Err(busy()),
    )
    .expect("a signal death survives a failed removal");
    assert_eq!(killed.status.signal(), Some(libc::SIGTERM));
    assert!(killed.unremoved_workspace.is_some());

    let clean =
        launch_status_after_workspace_cleanup(Ok(std::process::ExitStatus::from_raw(0)), Ok(()))
            .expect("a clean launch");
    assert!(clean.status.success() && clean.unremoved_workspace.is_none());

    let failed = launch_status_after_workspace_cleanup(
        Err(anyhow::anyhow!("the view could not be entered")),
        Err(busy()),
    )
    .expect_err("a launch that produced no status fails");
    let rendered = format!("{failed:#}");
    assert!(rendered.contains("the view could not be entered") && rendered.contains("busy"));
    std::fs::write(
        &log,
        format!("exited={exited:?}\nkilled={killed:?}\nfailed={rendered}\n"),
    )
    .expect("write test log");
}

/// An operator-exported credential of the launched agent's own role reaches
/// the Linux local sandbox, while an unrelated one does not. The allowlist the
/// sandbox rebuilds the environment from holds no credential, so the agent's
/// credential must arrive as a command entry, which the adapter's credential
/// step (`apply_credential_role_to_command`) writes. Before, it wrote nothing
/// for an operator's own credential, so a default (`local`) launch of
/// `ah claude` with an exported `ANTHROPIC_API_KEY` ran Claude Code with no
/// credential ("Not logged in"), which every REST task naming no sandbox does
/// since SBP-M3 decision B (`specs/Credentials-Management.md` § "Credential
/// Precedence for Proxied Agent Sessions", item 2).
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn an_operators_exported_credential_of_the_agents_role_reaches_the_sandbox() {
    let parent = vec![
        ("PATH".to_string(), "/usr/bin".to_string()),
        (
            "ANTHROPIC_API_KEY".to_string(),
            "sk-ant-the-operators-own".to_string(),
        ),
        ("OPENAI_API_KEY".to_string(), "an-unrelated-key".to_string()),
    ];
    let exported =
        |name: &str| parent.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    for credential in [
        ah_agents::llm_credentials::AgentCredential::Inherit,
        ah_agents::llm_credentials::AgentCredential::Placeholder("ah-proxy-managed".to_string()),
    ] {
        let mut command = std::process::Command::new("claude");
        ah_agents::llm_credentials::apply_credential_role_to_command(
            &mut command,
            ah_agents::llm_credentials::CLAUDE_API_KEY_ROLE,
            &credential,
            &exported,
        );
        let command_entries: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let environment: BTreeMap<_, _> =
            build_sandbox_process_environment(parent.clone(), command_entries)
                .into_iter()
                .collect();
        assert_eq!(
            environment.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-ant-the-operators-own"),
            "{credential:?}: the agent's own credential must reach the sandbox"
        );
        assert!(
            !environment.contains_key("OPENAI_API_KEY"),
            "{credential:?}: another agent's credential stays out"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn sandbox_process_environment_drops_supervisor_state_and_keeps_explicit_entries() {
    let log_path = create_test_log("sandbox-process-environment-allowlist");
    let parent = vec![
        (
            "PATH".to_string(),
            "/nix/store/agent-tools/bin:/usr/bin".to_string(),
        ),
        ("LANG".to_string(), "en_US.UTF-8".to_string()),
        ("LC_TIME".to_string(), "C".to_string()),
        ("__NIXOS_SET_ENVIRONMENT_DONE".to_string(), "1".to_string()),
        (
            "AH_CMDTRACE_SESSION_SOCKET".to_string(),
            "/run/user/1000/trace.sock".to_string(),
        ),
        ("DIRENV_DIFF".to_string(), "x".repeat(256 * 1024)),
        (
            "NIX_CFLAGS_COMPILE".to_string(),
            "-I/nix/store/private-dependency/include".to_string(),
        ),
        ("IN_NIX_SHELL".to_string(), "impure".to_string()),
        (
            "CARGO_TARGET_DIR".to_string(),
            "/nix/store/supervisor-target".to_string(),
        ),
        (
            "buildInputs".to_string(),
            "/nix/store/a /nix/store/b".to_string(),
        ),
        ("OPENAI_API_KEY".to_string(), "ambient-secret".to_string()),
        (
            "AWS_SECRET_ACCESS_KEY".to_string(),
            "ambient-cloud-secret".to_string(),
        ),
        (
            "SSH_AUTH_SOCK".to_string(),
            "/run/user/1000/ssh-agent".to_string(),
        ),
        (
            "LD_PRELOAD".to_string(),
            "/tmp/ambient-preload.so".to_string(),
        ),
        (
            "DYLD_INSERT_LIBRARIES".to_string(),
            "/tmp/ambient-dyld.dylib".to_string(),
        ),
    ];
    let command = vec![
        ("LANG".to_string(), None),
        ("HOME".to_string(), Some("/tmp/task-home".to_string())),
        (
            "OPENAI_API_KEY".to_string(),
            Some("task-scoped-key".to_string()),
        ),
        (
            "LD_PRELOAD".to_string(),
            Some("/nix/store/ah-monitor.so".to_string()),
        ),
    ];

    let without_explicit_preload =
        build_sandbox_process_environment(parent.clone(), std::iter::empty());
    let environment = build_sandbox_process_environment(parent, command);
    let as_map: BTreeMap<_, _> = environment.iter().cloned().collect();
    let total_bytes: usize =
        environment.iter().map(|(key, value)| key.len() + value.len() + 2).sum();
    std::fs::write(
        &log_path,
        format!(
            "keys={:?}\ntotal_bytes={total_bytes}\n",
            as_map.keys().collect::<Vec<_>>()
        ),
    )
    .expect("write sandbox environment regression log");

    assert_eq!(
        as_map.get("PATH").map(String::as_str),
        Some("/nix/store/agent-tools/bin:/usr/bin"),
        "the Nix-provided tool path must remain available; log={}",
        log_path.display()
    );
    assert_eq!(as_map.get("LC_TIME").map(String::as_str), Some("C"));
    assert_eq!(
        as_map.get("__NIXOS_SET_ENVIRONMENT_DONE").map(String::as_str),
        Some("1"),
        "NixOS shells must not replace the inherited dev-shell PATH; log={}",
        log_path.display()
    );
    assert!(!as_map.contains_key("LANG"), "command removal must win");
    assert_eq!(as_map.get("TMPDIR").map(String::as_str), Some("/tmp"));
    assert_eq!(
        as_map.get("AH_CMDTRACE_SESSION_SOCKET").map(String::as_str),
        Some("/run/user/1000/trace.sock")
    );
    assert_eq!(
        as_map.get("OPENAI_API_KEY").map(String::as_str),
        Some("task-scoped-key"),
        "an adapter's deliberate credential must override a dropped ambient value"
    );
    assert_eq!(
        as_map.get("LD_PRELOAD").map(String::as_str),
        Some("/nix/store/ah-monitor.so"),
        "only the explicitly prepared monitor preload may enter the sandbox"
    );
    assert!(
        without_explicit_preload
            .iter()
            .all(|(key, _)| key != "LD_PRELOAD" && key != "DYLD_INSERT_LIBRARIES"),
        "ambient dynamic-loader injection leaked into the sandbox; log={}",
        log_path.display()
    );
    // `CARGO_TARGET_DIR` is NOT forbidden: FSS-REQ-WARM5 ("the session's build
    // environment is PRESERVED from the launcher, not re-derived") requires the
    // launch to preserve it unchanged, and `sandbox_parent_env_is_allowed` was
    // changed to do so in 5ae5294681 on 2026-11-05. This list predates that
    // (4be77410ce, 2026-10-14) and kept failing the Linux leg afterwards.
    for forbidden in [
        "DIRENV_DIFF",
        "NIX_CFLAGS_COMPILE",
        "IN_NIX_SHELL",
        "buildInputs",
        "AWS_SECRET_ACCESS_KEY",
        "SSH_AUTH_SOCK",
        "DYLD_INSERT_LIBRARIES",
    ] {
        assert!(
            !as_map.contains_key(forbidden),
            "{forbidden} leaked into the sandbox; log={}",
            log_path.display()
        );
    }
    assert!(
        total_bytes < 16 * 1024,
        "bulk parent state must not dominate the child environment; bytes={total_bytes}; log={}",
        log_path.display()
    );
}

/// The sandbox hands an untrusted agent a capability, not the supervisor's
/// ledger — and the substrate's own carrier of that ledger survives the
/// internal scrub so an endpoint can be built out of it.
///
/// Three claims the M6 socket design rests on, each of which was a measured
/// surprise rather than a guess:
///
///   1. `AH_NOTIFY_SESSION_ID` (with its deprecated alias
///      `AH_SUPERVISOR_SESSION_ID`) and `AH_SUPERVISOR_DAEMON_DB_PATH` are
///      dropped by the allowlist. That is the defect
///      `issues/2026-10-04-...-sandbox-env-allowlist.md` recorded, and it is
///      asserted as *intended* here: the fix narrowed the capability instead
///      of widening this list, so a later widening should fail this cell and
///      be argued rather than slipped in.
///   2. `AH_SUPERVISOR_NOTIFY_SOCKET` is dropped too. An inherited value
///      names an endpoint scoped to a different sub-session, so the Linux
///      arm re-adds the one it bound and nothing else may arrive.
///   3. the pair is **not** in `INTERNAL_ENV_VARS`, which is how
///      `bind_supervisor_notify_endpoint` can read the supervisor's
///      coordinates out of its own environment at the point the sandbox is
///      built. Adding either name there would silently unbind every
///      endpoint.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag unit
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn the_sandbox_env_carries_a_capability_and_not_the_supervisors_ledger() {
    let parent = vec![
        (
            crate::session_progress::ENV_NOTIFY_SESSION_ID.to_string(),
            "ses_super".to_string(),
        ),
        (
            crate::session_progress::ENV_SUPERVISOR_SESSION_ID.to_string(),
            "ses_super".to_string(),
        ),
        (
            crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH.to_string(),
            "/home/supervisor/.ah/daemon.sqlite".to_string(),
        ),
        (
            crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET.to_string(),
            "/run/user/1000/ah/sup-stale/events.sock".to_string(),
        ),
        ("PATH".to_string(), "/usr/bin".to_string()),
    ];
    let environment = build_sandbox_process_environment(parent, std::iter::empty());
    let as_map: BTreeMap<_, _> = environment.into_iter().collect();
    for dropped in [
        crate::session_progress::ENV_NOTIFY_SESSION_ID,
        crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
        crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
        crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
    ] {
        assert!(
            !as_map.contains_key(dropped),
            "{dropped} must not reach a sandboxed agent by inheritance: the supervisor's \
             ledger is not a capability, and a stale endpoint is somebody else's",
        );
    }

    for carried in [
        crate::session_progress::ENV_NOTIFY_SESSION_ID,
        crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
        crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
    ] {
        assert!(
            !INTERNAL_ENV_VARS.contains(&carried),
            "{carried} is how `ah agent start` learns which supervisor to bind an endpoint \
             for; scrubbing it would unbind every endpoint without failing anything else",
        );
    }

    // And the endpoint's own name **is** scrubbed, which the allowlist
    // cannot do for the arms that have no allowlist. Every non-Linux arm,
    // and every Linux arm that is not the local sandbox, hands the agent
    // this process's own environment — so without this an endpoint bound
    // for an enclosing launch reaches a nested one, where `ah agent issue`
    // prefers it and the endpoint refuses the confirmation for naming a
    // session it is not scoped to. That is a loud failure in a
    // configuration where the database route would have worked.
    assert!(
        INTERNAL_ENV_VARS.contains(&crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET),
        "an inherited endpoint is somebody else's capability and must not survive into a \
         launch that did not bind one of its own",
    );
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn project_just_launcher_enters_nix_before_justfile_evaluation() {
    let log_path = create_test_log("project-just-launcher-nix-reentry");
    let fixture = tempfile::TempDir::new().expect("create just launcher fixture");
    let fake_bin = fixture.path().join("bin");
    std::fs::create_dir(&fake_bin).expect("create fake binary directory");

    let write_executable = |name: &str, contents: &str| {
        let path = fake_bin.join(name);
        ah_test_process_tree::write_executable(&path, contents).expect("write fake executable");
        path
    };
    let fake_just = write_executable(
        "just",
        "#!/bin/sh\nprintf 'real-just' >> \"$AH_TEST_WRAPPER_LOG\"\nprintf ' <%s>' \"$@\" >> \"$AH_TEST_WRAPPER_LOG\"\nprintf '\\n' >> \"$AH_TEST_WRAPPER_LOG\"\n",
    );
    let fake_nix = write_executable(
        "nix",
        "#!/bin/sh\nprintf 'nix' >> \"$AH_TEST_WRAPPER_LOG\"\nprintf ' <%s>' \"$@\" >> \"$AH_TEST_WRAPPER_LOG\"\nprintf '\\n' >> \"$AH_TEST_WRAPPER_LOG\"\n",
    );

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root");
    let launcher = repo_root.join("dev-bin/just");
    let launcher_dir = launcher.parent().expect("just launcher parent");
    let mut path_entries = vec![launcher_dir.to_path_buf(), fake_bin.clone()];
    path_entries.extend(std::env::split_paths(
        &std::env::var_os("PATH").expect("test PATH must be defined"),
    ));
    let path = std::env::join_paths(path_entries).expect("compose fixture PATH");

    let outside = std::process::Command::new(&launcher)
        .args(["verify", "--flag"])
        .current_dir(&repo_root)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", fixture.path())
        .env("AH_TEST_WRAPPER_LOG", &log_path)
        .reliable_output()
        .expect("run just launcher outside Nix shell");
    assert!(
        outside.status.success(),
        "outside-shell launcher failed: status={:?}, stderr={}; log={}",
        outside.status,
        String::from_utf8_lossy(&outside.stderr),
        log_path.display()
    );

    let outside_log = std::fs::read_to_string(&log_path).expect("read reentry log");
    assert!(
        outside_log.starts_with("starting project-just-launcher-nix-reentry\nnix"),
        "the launcher must invoke Nix before the real Just binary: {outside_log:?}; log={}",
        log_path.display()
    );
    assert!(
        outside_log.contains(&format!(" <{}>", repo_root.display())),
        "Nix must enter the current worktree flake: {outside_log:?}; log={}",
        log_path.display()
    );
    assert!(
        outside_log.contains(&format!(" <{}> <verify> <--flag>", fake_just.display())),
        "Nix must receive the real Just binary and all arguments: {outside_log:?}; log={}",
        log_path.display()
    );

    // THIS checkout's dev shell is active: the hook exported AH_DEV_SHELL_ROOT
    // pointing at this worktree, so the launcher must run Just directly.
    std::fs::write(&log_path, "inside-shell\n").expect("reset wrapper regression log");
    let inside = std::process::Command::new(&launcher)
        .arg("verify")
        .current_dir(&repo_root)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", fixture.path())
        .env("IN_NIX_SHELL", "impure")
        .env("AH_DEV_SHELL_ROOT", &repo_root)
        .env("AH_TEST_WRAPPER_LOG", &log_path)
        .reliable_output()
        .expect("run just launcher inside Nix shell");
    assert!(
        inside.status.success(),
        "inside-shell launcher failed: status={:?}, stderr={}; log={}",
        inside.status,
        String::from_utf8_lossy(&inside.stderr),
        log_path.display()
    );
    let inside_log = std::fs::read_to_string(&log_path).expect("read direct-launch log");
    assert_eq!(
        inside_log,
        "inside-shell\nreal-just <verify>\n",
        "this checkout's dev shell (AH_DEV_SHELL_ROOT matches) must execute Just directly; fake nix={}; log={}",
        fake_nix.display(),
        log_path.display()
    );

    // A FOREIGN workspace's Nix shell leaked in: IN_NIX_SHELL is set but
    // AH_DEV_SHELL_ROOT names another checkout. The launcher must NOT trust the
    // bare marker -- it must re-enter THIS worktree's flake, otherwise Just
    // evaluates CARGO_TARGET_DIR against a repo-local, cold `target`. Regression
    // for issues/2026-10-29-dev-shell-launchers-trust-any-in-nix-shell-....
    std::fs::write(&log_path, "foreign-shell\n").expect("reset foreign-shell log");
    let foreign = std::process::Command::new(&launcher)
        .arg("verify")
        .current_dir(&repo_root)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", fixture.path())
        .env("IN_NIX_SHELL", "impure")
        .env("AH_DEV_SHELL_ROOT", "/nonexistent/other/workspace")
        .env("AH_TEST_WRAPPER_LOG", &log_path)
        .reliable_output()
        .expect("run just launcher under a foreign Nix shell");
    assert!(
        foreign.status.success(),
        "foreign-shell launcher failed: status={:?}, stderr={}; log={}",
        foreign.status,
        String::from_utf8_lossy(&foreign.stderr),
        log_path.display()
    );
    let foreign_log = std::fs::read_to_string(&log_path).expect("read foreign-shell log");
    assert!(
        foreign_log.starts_with("foreign-shell\nnix"),
        "a foreign Nix shell must still make the launcher re-enter this worktree's flake: {foreign_log:?}; log={}",
        log_path.display()
    );
    assert!(
        foreign_log.contains(&format!(" <{}>", repo_root.display())),
        "re-entry must target this worktree flake, not the foreign one: {foreign_log:?}; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::parallel(env)]
fn prepared_capture_output_dir_is_materialized_for_sandbox_mounts() {
    let log_path = create_test_log("prepared-capture-output-dir-sandbox-mounts");
    let temp = tempfile::TempDir::new().expect("create capture output fixture");
    let out_dir = temp.path().join("nested/capture-output");
    let mut command = tokio::process::Command::new("llm-api-proxy");
    command
        .arg("raw-tls-mitm-launch")
        .arg("--out-dir")
        .arg(&out_dir)
        .arg("--")
        .arg("agent");

    let resolved = prepared_request_capture_output_dir(&command, true)
        .expect("resolve prepared request-capture output directory");
    std::fs::write(
        &log_path,
        format!(
            "command={:?}\nresolved={resolved:?}\nexists={}\n",
            command.as_std(),
            out_dir.is_dir()
        ),
    )
    .expect("write request-capture sandbox regression log");
    assert_eq!(resolved.as_deref(), Some(out_dir.as_path()));
    assert!(
        out_dir.is_dir(),
        "capture output directory must exist before sandbox construction; log={}",
        log_path.display()
    );
    assert_eq!(
        prepared_request_capture_output_dir(&command, false)
            .expect("disabled capture should not inspect wrapper arguments"),
        None
    );

    let missing = tokio::process::Command::new("llm-api-proxy");
    let error = prepared_request_capture_output_dir(&missing, true)
        .expect_err("wrapped capture without --out-dir must fail closed");
    assert!(
        error.to_string().contains("no non-empty --out-dir"),
        "unexpected invariant error: {error:#}; log={}",
        log_path.display()
    );
}

fn unexpected_exact_starting_point_query(
    id: &str,
) -> impl std::future::Future<Output = anyhow::Result<String>> {
    let id = id.to_string();
    async move { anyhow::bail!("unexpected exact starting-point query for {id}") }
}

async fn unexpected_mode_starting_point_query(
    mode: StartingPointImageSelectionMode,
) -> anyhow::Result<Option<String>> {
    anyhow::bail!("unexpected {mode:?} starting-point image query")
}

async fn vm_starting_point_image_exists(_image: String) -> anyhow::Result<bool> {
    Ok(true)
}

async fn vm_starting_point_image_missing(_image: String) -> anyhow::Result<bool> {
    Ok(false)
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn remote_starting_point_lifecycle_log_uses_daemon_register_and_unsequenced_event() {
    let _log = create_test_log("remote-starting-point-lifecycle-log");
    let dir = tempfile::tempdir().expect("temp dir");
    let socket_path = dir.path().join("task-manager.sock");
    let mut listener = ah_ipc::IpcListener::bind(&socket_path).expect("bind IPC listener");

    let reader = tokio::spawn(async move {
        let mut stream = listener.accept().await.expect("accept lifecycle connection");
        let register = ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut stream)
            .await
            .expect("read register frame");
        let event = ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut stream)
            .await
            .expect("read event frame");
        (register, event)
    });

    emit_session_log_to_task_manager_socket(
        &socket_path,
        "session-123",
        "VM dirty starting-point materialization started".to_string(),
        Some(REMOTE_STARTING_POINT_TOOL_ID),
    )
    .await
    .expect("emit lifecycle log");

    let (register, event) = tokio::time::timeout(std::time::Duration::from_secs(3), reader)
        .await
        .expect("reader should finish")
        .expect("reader task should not panic");

    match register {
        ah_core::task_manager_wire::TaskManagerMessage::RegisterRunner(payload) => {
            assert_eq!(payload.session_id, b"session-123");
            assert_eq!(
                payload.runner_protocol_version,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
            );
            assert_eq!(payload.last_event_seq, 0);
        }
        other => panic!("expected RegisterRunner frame, got {other:?}"),
    }

    match event {
        ah_core::task_manager_wire::TaskManagerMessage::SessionEvent(
            ah_rest_api_contract::types::SessionEvent::Log(log),
        ) => {
            assert_eq!(
                log.message.as_slice(),
                b"VM dirty starting-point materialization started"
            );
            assert_eq!(
                log.tool_execution_id.as_deref(),
                Some(REMOTE_STARTING_POINT_TOOL_ID.as_bytes())
            );
        }
        other => panic!("expected unsequenced SessionEvent::Log frame, got {other:?}"),
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_acp_launcher_registers_a_dedicated_prompt_subscriber() {
    let log = create_test_log("direct-acp-prompt-subscriber-registration");
    let _failure_log = FailureLog(log.clone());
    let (mut client, mut server) = tokio::io::duplex(256);

    let writer = tokio::spawn(async move {
        write_prompt_subscriber_registration(&mut client, "acp-session-123").await
    });
    let registration = ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut server)
        .await
        .expect("read prompt registration");
    writer.await.expect("writer task").expect("write registration");
    append_test_log(&log, &format!("registration={registration:?}"));

    assert_eq!(
        registration,
        ah_core::task_manager_wire::TaskManagerMessage::RegisterPromptSubscriber(
            b"acp-session-123".to_vec()
        )
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_acp_launcher_keeps_prompt_subscriber_until_terminal_publication()
-> anyhow::Result<()> {
    struct RevocationSignal(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for RevocationSignal {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }

    let log = create_test_log("direct-acp-terminal-publication-before-prompt-revocation");
    let _failure_log = FailureLog(log.clone());
    let mut result_log = ResultFailureLog::new(log.clone());
    let (mut task_manager, mut launcher_reader) = tokio::io::duplex(256);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (revoked_tx, mut revoked_rx) = tokio::sync::oneshot::channel();
    let prompt_reader = tokio::spawn(async move {
        let _revocation_signal = RevocationSignal(Some(revoked_tx));
        let _ = started_tx.send(());
        std::future::pending::<()>().await;
    });
    started_rx.await.expect("prompt reader started");

    let mut shutdown = tokio::spawn(async move {
        revoke_prompt_subscriber_after_terminal_publication(&mut launcher_reader, prompt_reader)
            .await
    });
    tokio::task::yield_now().await;
    let retained_before_publication = !shutdown.is_finished()
        && matches!(
            revoked_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
    append_test_log(
        &log,
        &format!("retained_before_publication={retained_before_publication}"),
    );
    assert!(
        retained_before_publication,
        "prompt subscriber was revoked before terminal publication; log={}",
        log.display()
    );

    ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)
        .write_to(&mut task_manager)
        .await
        .expect("advertise terminal publication support");
    tokio::task::yield_now().await;
    assert!(
        !shutdown.is_finished()
            && matches!(
                revoked_rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
        "capability advertisement must not revoke the prompt subscriber"
    );
    ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(1)
        .write_to(&mut task_manager)
        .await
        .expect("publish terminal status acknowledgement");
    let shutdown_result = tokio::time::timeout(std::time::Duration::from_secs(1), &mut shutdown)
        .await
        .expect("launcher shutdown should finish after publication")
        .expect("launcher shutdown task should not panic");
    tokio::time::timeout(std::time::Duration::from_secs(1), revoked_rx)
        .await
        .expect("prompt reader should be revoked")
        .expect("prompt revocation signal should be delivered");
    append_test_log(&log, &format!("shutdown_result={shutdown_result:?}"));
    if shutdown_result.is_ok() {
        result_log.complete();
    }
    shutdown_result
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_acp_launcher_accepts_legacy_task_manager_eof() -> anyhow::Result<()> {
    let log = create_test_log("direct-acp-legacy-terminal-publication-fallback");
    let _failure_log = FailureLog(log.clone());
    let mut result_log = ResultFailureLog::new(log.clone());
    let (task_manager, mut launcher_reader) = tokio::io::duplex(64);
    drop(task_manager);

    let result = await_terminal_status_publication(&mut launcher_reader).await;
    append_test_log(&log, &format!("legacy_eof_result={result:?}"));
    if result.is_ok() {
        result_log.complete();
    }
    result.map_err(anyhow::Error::from)
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_acp_launcher_rejects_eof_after_publication_capability() -> anyhow::Result<()> {
    let log = create_test_log("direct-acp-terminal-publication-missing-ack");
    let _failure_log = FailureLog(log.clone());
    let mut result_log = ResultFailureLog::new(log.clone());
    let (mut task_manager, mut launcher_reader) = tokio::io::duplex(64);
    ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)
        .write_to(&mut task_manager)
        .await?;
    drop(task_manager);

    let error = await_terminal_status_publication(&mut launcher_reader)
        .await
        .expect_err("negotiated publication requires an acknowledgement");
    append_test_log(&log, &format!("missing_ack_error={error:?}"));
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    result_log.complete();
    Ok(())
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel(env)]
async fn direct_acp_launcher_bounds_terminal_publication_ack_wait() {
    let log = create_test_log("direct-acp-terminal-publication-ack-timeout");
    let _failure_log = FailureLog(log.clone());
    let (mut task_manager, mut launcher_reader) = tokio::io::duplex(64);
    ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)
        .write_to(&mut task_manager)
        .await
        .expect("advertise terminal publication support");

    let waiter =
        tokio::spawn(async move { await_terminal_status_publication(&mut launcher_reader).await });
    tokio::task::yield_now().await;
    tokio::time::advance(TERMINAL_STATUS_PUBLICATION_TIMEOUT + std::time::Duration::from_millis(1))
        .await;
    let result = waiter.await.expect("publication waiter task");
    append_test_log(&log, &format!("timeout_result={result:?}"));

    assert_eq!(
        result
            .expect_err("missing terminal publication acknowledgement must time out")
            .kind(),
        std::io::ErrorKind::TimedOut
    );
    drop(task_manager);
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel(env)]
async fn direct_acp_task_manager_write_is_bounded_when_peer_stalls() {
    let log = create_test_log("direct-acp-task-manager-write-timeout");
    let _failure_log = FailureLog(log.clone());
    let (mut writer, _non_reading_peer) = tokio::io::duplex(16);
    let message = ah_core::task_manager_wire::TaskManagerMessage::SendPrompt(vec![0; 1024]);
    let task =
        tokio::spawn(
            async move { write_task_manager_message_bounded(&mut writer, &message).await },
        );

    tokio::task::yield_now().await;
    tokio::time::advance(TASK_MANAGER_SOCKET_WRITE_TIMEOUT).await;
    let result = task.await.expect("bounded writer task");
    append_test_log(&log, &format!("result={result:?}"));

    assert_eq!(
        result.expect_err("stalled write must time out").kind(),
        std::io::ErrorKind::TimedOut
    );
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel(env)]
async fn direct_acp_prompt_dispatch_is_bounded_when_agent_stalls() {
    let log = create_test_log("direct-acp-prompt-dispatch-timeout");
    let _failure_log = FailureLog(log.clone());
    let task = tokio::spawn(async {
        await_acp_prompt_dispatch(std::future::pending::<anyhow::Result<()>>()).await
    });

    tokio::task::yield_now().await;
    tokio::time::advance(ACP_PROMPT_DISPATCH_TIMEOUT).await;
    let result = task.await.expect("bounded ACP dispatch task");
    append_test_log(&log, &format!("result={result:?}"));

    assert!(
        result
            .expect_err("stalled ACP dispatch must time out")
            .to_string()
            .contains("ACP prompt dispatch timed out")
    );
}

/// A one-turn non-interactive launch does not advertise the reverse prompt
/// channel; an **empty start** does.
///
/// The original two rows are unchanged: a `--non-interactive` launch *with
/// a prompt* is terminal after its turn and must not look like a live
/// consumer, and an interactive launch advertises. The third row is M8's:
/// `--non-interactive` with **no** prompt is a session whose only turns are
/// follow-ups, so refusing it the channel would make
/// `ah session prompt <id>` answer "no live prompt subscriber" for the one
/// session shape that exists in order to be prompted.
///
/// @tag ah-cli
/// @tag cli
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn direct_noninteractive_acp_launcher_does_not_advertise_prompt_subscriber() {
    let log = create_test_log("direct-noninteractive-acp-no-prompt-subscriber");
    let _failure_log = FailureLog(log.clone());
    let noninteractive = direct_acp_structured_prompt_enabled(true, true);
    let interactive = direct_acp_structured_prompt_enabled(false, true);
    let empty_start = direct_acp_structured_prompt_enabled(true, false);
    append_test_log(
        &log,
        &format!(
            "noninteractive={noninteractive} interactive={interactive} \
             empty_start={empty_start}"
        ),
    );

    assert!(!noninteractive);
    assert!(interactive);
    assert!(
        empty_start,
        "an empty start's only turns are follow-ups, so it must advertise the reverse \
         prompt channel"
    );
    // And an interactive launch with no prompt keeps advertising, so the
    // new clause widened the predicate rather than replacing a case.
    assert!(direct_acp_structured_prompt_enabled(false, false));
}

/// Whether `config`'s system prompt carries the sub-session reporting
/// fragment. Every launch has a system prompt now (the base prompt,
/// ANC-AREQ4), so "not a sub-session" is the fragment's absence.
fn carries_reporting_fragment(config: &AgentLaunchConfig) -> bool {
    config
        .system_prompt
        .as_ref()
        .is_some_and(|system| system.text.contains("Your final report is your deliverable"))
}

/// An empty start's role prompt is resolved for its **first follow-up**,
/// and is stated on that turn only.
///
/// The delivery an empty start actually gets. An empty start is an ACP
/// launch, and the ACP bridge has no system-prompt flag of its own, so the
/// role takes the specification's universal `assembly` route — and a
/// session that has run no turn has no initial turn to prepend to, so the
/// turn in question is the first `ah session prompt`.
///
/// Four rows for the decision and two for the take-once rule, because
/// mutating either in place killed nothing: no cell passes `--role` to the
/// harness that drives follow-ups, and the cell that does drive `--role`
/// end to end is a *prompted* launch on the agent's own channel.
///
/// @tag ah-cli
/// @tag cli
/// @tag unit
#[test]
#[serial_test::serial(env)]
fn test_an_empty_starts_role_prompt_rides_its_first_follow_up_once() {
    let _env = crate::test_env::EnvSnapshot::take();
    // Resolving a role writes the built-in Extensions' on-disk copies into
    // `$AH_HOME/cache/builtin-extensions`: this test's own.
    let _profile = crate::test_env::TestUserProfile::enter();
    let mut args = AgentStartArgs::default_for_vm_provisioning();
    args.role = Some("reviewer".to_string());
    args.prompt = None;
    // An ACP launch: the bridge carries no system prompt, so `assembly`.
    args.agent = AgentSoftware::Acp;
    let preamble = args
        .role_preamble_for_first_follow_up()
        .expect("the reviewer role resolves")
        .expect("an ACP empty start has nowhere else to put it");
    assert!(
        preamble.contains("Adversarial Code Reviewer"),
        "the reviewer role's own prompt: {}",
        &preamble[..preamble.len().min(120)]
    );

    // An agent whose CLI *can* carry a system prompt delivers at launch
    // instead, so there is nothing left for the follow-up.
    args.agent = AgentSoftware::Claude;
    assert!(
        args.role_preamble_for_first_follow_up().expect("resolves").is_none(),
        "a channel at launch means no preamble on the first turn"
    );

    // A prompted launch prepends to the prompt instead.
    args.agent = AgentSoftware::Acp;
    args.prompt = Some("work".to_string());
    assert!(args.role_preamble_for_first_follow_up().expect("resolves").is_none());

    // And no `--role` resolves to the base prompt alone (ANC-AREQ4), on the
    // same route.
    args.prompt = None;
    args.role = None;
    let base = args
        .role_preamble_for_first_follow_up()
        .expect("resolves")
        .expect("a launch without --role is delivered the base prompt");
    assert!(
        base.starts_with("# Agent Harbor Environment System Instructions (Lite)")
            && !base.contains("Adversarial Code Reviewer"),
        "the base prompt and no role prompt: {}",
        &base[..base.len().min(120)]
    );

    // Once, not on every turn.
    let mut pending = Some("ROLE PROMPT".to_string());
    assert_eq!(
        AgentStartArgs::prepend_role_preamble(&mut pending, "the first thing I say"),
        "ROLE PROMPT\n\nthe first thing I say"
    );
    assert_eq!(pending, None, "taken, so the next turn is an ordinary turn");
    assert_eq!(
        AgentStartArgs::prepend_role_preamble(&mut pending, "the next thing"),
        "the next thing",
        "a role restated on every turn would be a different defect"
    );
}

/// Tests parse_bool handles yes/no, true/false, 1/0, y/n values.
#[test]
#[serial_test::parallel(env)]
fn test_parse_bool() {
    assert!(parse_bool("true").unwrap());
    assert!(!parse_bool("false").unwrap());
    assert!(parse_bool("yes").unwrap());
    assert!(!parse_bool("no").unwrap());
    assert!(parse_bool("1").unwrap());
    assert!(!parse_bool("0").unwrap());
    assert!(parse_bool("y").unwrap());
    assert!(!parse_bool("n").unwrap());

    assert!(parse_bool("invalid").is_err());
}

#[test]
#[serial_test::parallel(env)]
fn monitoring_capabilities_json_documents_enabled_and_disabled_modes() {
    let captured: serde_json::Value =
        serde_json::from_str(&monitoring_capabilities_json(MonitoringProfile::Captured))
            .expect("captured capabilities JSON");
    assert_eq!(captured["enabled"], true);
    assert_eq!(captured["llm_request_capture"], true);
    assert_eq!(captured["event_fusion"], "full");

    // HL3: monitoring without a capture wrapper claims no request capture.
    let uncaptured: serde_json::Value =
        serde_json::from_str(&monitoring_capabilities_json(MonitoringProfile::Uncaptured))
            .expect("uncaptured capabilities JSON");
    assert_eq!(uncaptured["enabled"], true);
    assert_eq!(uncaptured["llm_request_capture"], false);
    assert_eq!(
        uncaptured["token_usage_source"],
        "session-file-if-available"
    );
    assert_eq!(uncaptured["event_fusion"], "degraded");

    let disabled: serde_json::Value =
        serde_json::from_str(&monitoring_capabilities_json(MonitoringProfile::Disabled))
            .expect("disabled capabilities JSON");
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["llm_request_capture"], false);
    assert_eq!(disabled["snapshot_indicators"], false);
    assert_eq!(disabled["event_fusion"], "session-files-only");
}

/// A `ah credentials mint --provider claude` account stores the setup-token
/// under its env-var name; launch must recognize it as a subscription token
/// (proxy path) and as a setup-token (env projection path).
#[test]
#[serial_test::parallel(env)]
fn minted_claude_setup_token_account_is_a_subscription_credential() {
    let log = create_test_log("minted-setup-token-proxy");
    let _failure = FailureLog(log.clone());
    let credentials = serde_json::json!({
        "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-minted",
        "token_kind": "setup-token",
        "expires_at": "2027-10-12T00:00:00Z",
    });
    let (provider_kind, credential) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::Claude,
            &credentials,
        )
        .expect("setup-token account should yield a proxy credential");
    assert_eq!(provider_kind, ProxyProviderKind::Anthropic);
    assert_eq!(credential.token, "sk-ant-oat01-minted");
    assert_eq!(credential.auth_mode, AgentAuthMode::OAuthSubscription);
    assert_eq!(
        ah_credentials::provider_headers::claude_setup_token(&credentials).as_deref(),
        Some("sk-ant-oat01-minted")
    );
    assert!(
        ah_credentials::provider_headers::claude_setup_token(
            &serde_json::json!({"claudeAiOauth": {"accessToken": "a"}})
        )
        .is_none()
    );
}

/// A stored Gemini OAuth account is written back out as the files the
/// Gemini CLI reads, and an existing per-home settings.json survives.
#[tokio::test]
#[serial_test::parallel(env)]
async fn gemini_oauth_account_projects_cli_files() {
    let log = create_test_log("gemini-oauth-projection");
    let _failure = FailureLog(log.clone());
    let home = tempfile::tempdir().expect("agent home");
    let credentials = serde_json::json!({
        "oauth_creds.json": {"refresh_token": "1//r", "access_token": "ya29.a"},
        "google_accounts.json": {"active": "me@example.com"},
        "settings.json": {"selectedAuthType": "oauth-personal"},
    });
    let gemini_dir = home.path().join(".gemini");
    std::fs::create_dir_all(&gemini_dir).expect("mkdir");
    std::fs::write(gemini_dir.join("settings.json"), r#"{"keep":"me"}"#).expect("settings");

    assert!(
        AgentStartArgs::project_gemini_oauth_files(home.path(), &credentials)
            .await
            .expect("project")
    );
    let read = |name: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(gemini_dir.join(name)).expect("read"))
            .expect("json")
    };
    assert_eq!(read("oauth_creds.json")["refresh_token"], "1//r");
    assert_eq!(read("google_accounts.json")["active"], "me@example.com");
    assert_eq!(
        read("settings.json")["keep"],
        "me",
        "existing settings kept"
    );

    // An API-key account is not an OAuth file map: nothing is projected.
    let other = tempfile::tempdir().expect("other home");
    assert!(
        !AgentStartArgs::project_gemini_oauth_files(
            other.path(),
            &serde_json::json!({"GEMINI_API_KEY": "k"})
        )
        .await
        .expect("no-op")
    );
    assert!(!other.path().join(".gemini").exists());
}

#[test]
#[serial_test::parallel(env)]
fn proxy_credential_info_extracts_codex_subscription_account() {
    let credentials = serde_json::json!({
        "auth_mode": "oauth_subscription",
        "chatgpt_account_id": "acct_123",
        "oauth": {
            "access_token": "codex-access-token"
        }
    });

    let (provider_kind, credential) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::Codex,
            &credentials,
        )
        .expect("codex credential should be extracted");

    assert_eq!(provider_kind, ProxyProviderKind::OpenAi);
    assert_eq!(credential.token, "codex-access-token");
    assert_eq!(credential.auth_mode, AgentAuthMode::OAuthSubscription);
    assert_eq!(credential.chatgpt_account_id.as_deref(), Some("acct_123"));

    let headers = ah_credentials::provider_headers::provider_headers("openai", &credential);
    assert_eq!(
        headers.get("authorization").map(String::as_str),
        Some("Bearer codex-access-token")
    );
    assert_eq!(
        headers.get("chatgpt-account-id").map(String::as_str),
        Some("acct_123")
    );

    let native_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "native-codex-access-token",
            "account_id": "acct_native"
        }
    });
    let (_provider_kind, native_credential) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::Codex,
            &native_credentials,
        )
        .expect("native codex chatgpt credential should be extracted");
    assert_eq!(native_credential.token, "native-codex-access-token");
    assert_eq!(
        native_credential.auth_mode,
        AgentAuthMode::OAuthSubscription
    );
    assert_eq!(
        native_credential.chatgpt_account_id.as_deref(),
        Some("acct_native")
    );
}

/// The proxy routes a request by the longest `source_pattern` contained in
/// its model (llm-api-proxy routing). Every requested model — a pinned
/// dated ID, an older generation, or a family alias — must reach its
/// provider unchanged: a mapping that names a target model would replace an
/// explicit choice (specs/Model-Selection.md).
#[test]
#[serial_test::parallel(env)]
fn proxy_model_mappings_pass_an_explicit_model_through() {
    for (provider_kind, requested_models) in [
        (
            ProxyProviderKind::Anthropic,
            &[
                "claude-sonnet-4-5-20250929",
                "claude-3-opus-20240229",
                "claude-3-5-sonnet-20241022",
                "claude-haiku-4-5-20251001",
                "sonnet",
                "opus",
                "fable",
            ][..],
        ),
        (
            ProxyProviderKind::OpenAi,
            &["gpt-5.1-codex", "gpt-4o", "qwen3-coder"][..],
        ),
        (ProxyProviderKind::Google, &["gemini-2.5-flash"][..]),
    ] {
        let mappings = AgentStartArgs::proxy_model_mappings(provider_kind);
        for requested in requested_models {
            let mapping = mappings
                .iter()
                .filter(|mapping| requested.contains(mapping["source_pattern"].as_str().unwrap()))
                .max_by_key(|mapping| mapping["source_pattern"].as_str().unwrap().len())
                .unwrap_or_else(|| panic!("{requested} is not routed: {mappings:?}"));
            assert_eq!(
                mapping["provider"].as_str(),
                Some(provider_kind.name()),
                "{requested}: {mapping}"
            );
            let served = mapping
                .get("model")
                .and_then(serde_json::Value::as_str)
                .filter(|model| !model.is_empty())
                .unwrap_or(requested);
            assert_eq!(served, *requested, "{requested}: {mapping}");
        }
    }
}

#[test]
#[serial_test::parallel(env)]
fn proxy_credential_info_extracts_claude_oauth_and_api_key_headers() {
    let oauth_credentials = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "sk-ant-oat01-test"
        }
    });
    let (oauth_provider, oauth) = ah_credentials::provider_headers::credential_info_from_stored(
        AgentSoftware::Claude,
        &oauth_credentials,
    )
    .expect("claude oauth credential should be extracted");
    assert_eq!(oauth_provider, ProxyProviderKind::Anthropic);
    assert_eq!(oauth.auth_mode, AgentAuthMode::OAuthSubscription);
    assert_eq!(
        ah_credentials::provider_headers::provider_headers("anthropic", &oauth)
            .get("authorization")
            .map(String::as_str),
        Some("Bearer sk-ant-oat01-test")
    );

    let api_key_credentials = serde_json::json!({
        "ANTHROPIC_API_KEY": "sk-ant-api03-test"
    });
    let (api_key_provider, api_key) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::Claude,
            &api_key_credentials,
        )
        .expect("claude api key should be extracted");
    assert_eq!(api_key_provider, ProxyProviderKind::Anthropic);
    assert_eq!(api_key.auth_mode, AgentAuthMode::ApiKey);
    assert_eq!(
        ah_credentials::provider_headers::provider_headers("anthropic", &api_key)
            .get("x-api-key")
            .map(String::as_str),
        Some("sk-ant-api03-test")
    );
}

#[test]
#[serial_test::parallel(env)]
fn proxy_credential_info_covers_open_source_agent_auth_schemes() {
    for (agent, credentials, expected_provider, expected_header) in [
        (
            AgentSoftware::Qwen,
            serde_json::json!({"security": {"auth": {"apiKey": "sk-qwen"}}}),
            ProxyProviderKind::OpenAi,
            ("authorization", "Bearer sk-qwen"),
        ),
        (
            AgentSoftware::Opencode,
            serde_json::json!({"openai": {"key": "sk-opencode"}}),
            ProxyProviderKind::OpenAi,
            ("authorization", "Bearer sk-opencode"),
        ),
        (
            AgentSoftware::Opencode,
            serde_json::json!({"anthropic": {"key": "sk-ant-opencode"}}),
            ProxyProviderKind::Anthropic,
            ("x-api-key", "sk-ant-opencode"),
        ),
        (
            AgentSoftware::Opencode,
            serde_json::json!({"google": {"key": "AIza-opencode"}}),
            ProxyProviderKind::Google,
            ("x-goog-api-key", "AIza-opencode"),
        ),
        (
            AgentSoftware::Goose,
            serde_json::json!({"OPENAI_API_KEY": "sk-goose"}),
            ProxyProviderKind::OpenAi,
            ("authorization", "Bearer sk-goose"),
        ),
        (
            AgentSoftware::Goose,
            serde_json::json!({
                "GOOSE_PROVIDER": "anthropic",
                "GOOSE_PROVIDER__API_KEY": "sk-ant-goose"
            }),
            ProxyProviderKind::Anthropic,
            ("x-api-key", "sk-ant-goose"),
        ),
        (
            AgentSoftware::Goose,
            serde_json::json!({
                "GOOSE_PROVIDER": "gemini",
                "GOOSE_PROVIDER__API_KEY": "AIza-goose"
            }),
            ProxyProviderKind::Google,
            ("x-goog-api-key", "AIza-goose"),
        ),
        (
            AgentSoftware::Gemini,
            serde_json::json!({"GEMINI_API_KEY": "AIza-gemini"}),
            ProxyProviderKind::Google,
            ("x-goog-api-key", "AIza-gemini"),
        ),
        (
            AgentSoftware::Grok,
            serde_json::json!({"XAI_API_KEY": "xai-grok-test-key"}),
            ProxyProviderKind::OpenAi,
            ("authorization", "Bearer xai-grok-test-key"),
        ),
        (
            AgentSoftware::Grok,
            serde_json::json!({"api_key": "xai-grok-oauth-token"}),
            ProxyProviderKind::OpenAi,
            ("authorization", "Bearer xai-grok-oauth-token"),
        ),
    ] {
        let (provider_kind, credential) =
            ah_credentials::provider_headers::credential_info_from_stored(agent, &credentials)
                .expect("credential should be extracted");
        assert_eq!(provider_kind, expected_provider);
        let headers =
            ah_credentials::provider_headers::provider_headers(provider_kind.name(), &credential);
        assert_eq!(
            headers.get(expected_header.0).map(String::as_str),
            Some(expected_header.1),
            "unexpected proxy auth header for {agent:?}"
        );
    }
}

#[test]
#[serial_test::parallel(env)]
fn proxy_credential_info_extracts_grok_api_keys_and_oauth_bearers() {
    let _log = create_test_log("grok-proxy-credential-auth-modes");

    let cases = [
        (
            serde_json::json!({"GROK_CODE_XAI_API_KEY": "xai-legacy-env-key"}),
            AgentAuthMode::ApiKey,
            "xai-legacy-env-key",
        ),
        (
            serde_json::json!({
                "https://auth.x.ai::client": {
                    "api_key": "xai-nested-api-key"
                }
            }),
            AgentAuthMode::ApiKey,
            "xai-nested-api-key",
        ),
        (
            serde_json::json!({
                "https://auth.x.ai::client": {
                    "key": "grok-oauth-bearer"
                }
            }),
            AgentAuthMode::OAuthSubscription,
            "grok-oauth-bearer",
        ),
    ];

    for (credentials, expected_mode, expected_token) in cases {
        let (provider_kind, credential) =
            ah_credentials::provider_headers::credential_info_from_stored(
                AgentSoftware::Grok,
                &credentials,
            )
            .expect("Grok credential should be extracted");
        assert_eq!(provider_kind, ProxyProviderKind::OpenAi);
        assert_eq!(credential.auth_mode, expected_mode);
        assert_eq!(credential.token, expected_token);
    }
}

#[test]
#[serial_test::parallel(env)]
fn proxy_credential_info_preserves_closed_source_subscription_bearers() {
    let cursor_credentials = serde_json::json!({
        "cursorAuth/accessToken": "cursor-access-token",
        "cursorAuth/refreshToken": "cursor-refresh-token",
        "cursorAuth/apiKey": "cursor-metered-api-key"
    });
    let (cursor_provider, cursor_credential) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::CursorCli,
            &cursor_credentials,
        )
        .expect("cursor subscription bearer should be extracted");
    assert_eq!(cursor_provider, ProxyProviderKind::Cursor);
    assert_eq!(cursor_credential.auth_mode, AgentAuthMode::BearerToken);
    assert_eq!(cursor_credential.token, "cursor-access-token");
    assert_eq!(
        ah_credentials::provider_headers::provider_headers("cursor", &cursor_credential)
            .get("authorization")
            .map(String::as_str),
        Some("Bearer cursor-access-token")
    );

    let cursor_api_key = serde_json::json!({"apiKey": "cursor-api-key"});
    let (_, cursor_api_key_credential) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::CursorCli,
            &cursor_api_key,
        )
        .expect("cursor api key should be extracted");
    assert_eq!(cursor_api_key_credential.auth_mode, AgentAuthMode::ApiKey);

    let copilot_credentials = serde_json::json!({
        "last_logged_in_user": {
            "host": "https://github.com",
            "login": "octo"
        },
        "copilot_tokens": {
            "https://github.com:octo": "github-copilot-token"
        }
    });
    let (copilot_provider, copilot_credential) =
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::Copilot,
            &copilot_credentials,
        )
        .expect("copilot config token should be extracted");
    assert_eq!(copilot_provider, ProxyProviderKind::GitHub);
    assert_eq!(copilot_credential.auth_mode, AgentAuthMode::BearerToken);
    assert_eq!(
        ah_credentials::provider_headers::provider_headers("github", &copilot_credential)
            .get("authorization")
            .map(String::as_str),
        Some("Bearer github-copilot-token")
    );
}

#[test]
#[serial_test::parallel(env)]
fn gemini_code_assist_oauth_credentials_fail_closed_for_proxy_switching() {
    let oauth_credentials = serde_json::json!({
        "security": {
            "auth": {
                "selectedType": "oauth-personal"
            }
        },
        "access_token": "google-code-assist-access-token",
        "refresh_token": "google-code-assist-refresh-token"
    });

    assert!(
        ah_credentials::provider_headers::credential_info_from_stored(
            AgentSoftware::Gemini,
            &oauth_credentials,
        )
        .is_none(),
        "Gemini OAuth/Code Assist credentials must not be treated as Gemini API keys until AH implements that protocol"
    );
}

#[test]
#[serial_test::parallel(env)]
fn proxy_alternate_compatibility_preserves_subscription_billing_mode() {
    assert!(AgentStartArgs::proxy_alternate_is_compatible(
        ProxyProviderKind::OpenAi,
        AgentAuthMode::OAuthSubscription,
        ProxyProviderKind::OpenAi,
        AgentAuthMode::OAuthSubscription,
    ));

    assert!(!AgentStartArgs::proxy_alternate_is_compatible(
        ProxyProviderKind::OpenAi,
        AgentAuthMode::OAuthSubscription,
        ProxyProviderKind::OpenAi,
        AgentAuthMode::ApiKey,
    ));

    assert!(!AgentStartArgs::proxy_alternate_is_compatible(
        ProxyProviderKind::Cursor,
        AgentAuthMode::BearerToken,
        ProxyProviderKind::Cursor,
        AgentAuthMode::ApiKey,
    ));

    assert!(!AgentStartArgs::proxy_alternate_is_compatible(
        ProxyProviderKind::Cursor,
        AgentAuthMode::BearerToken,
        ProxyProviderKind::Cursor,
        AgentAuthMode::OAuthSubscription,
    ));

    assert!(AgentStartArgs::proxy_alternate_is_compatible(
        ProxyProviderKind::GitHub,
        AgentAuthMode::BearerToken,
        ProxyProviderKind::GitHub,
        AgentAuthMode::BearerToken,
    ));

    assert!(!AgentStartArgs::proxy_alternate_is_compatible(
        ProxyProviderKind::OpenAi,
        AgentAuthMode::ApiKey,
        ProxyProviderKind::Anthropic,
        AgentAuthMode::ApiKey,
    ));
}

/// `AgentStartArgs` as `ah agent start --agent <agent> ... [extra]` parses it.
fn capture_test_args(agent: &str, extra: &[&str]) -> AgentStartArgs {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut argv = vec![
        "cmd",
        "--agent",
        agent,
        "--prompt",
        "say hi",
        "--non-interactive",
    ];
    argv.extend_from_slice(extra);
    Wrapper::parse_from(argv).args
}

/// The launch tells `ah branch create` whether the session will run in a
/// sandbox, by the spec it resolved: the branch is made before that sandbox is.
#[test]
#[serial_test::serial(env)]
fn a_launch_tells_branch_create_whether_its_session_is_sandboxed() {
    let _mode = EnvVarGuard::remove("AH_SANDBOX_MODE");
    let _profile = EnvVarGuard::remove("AH_SANDBOX_PROFILE");
    for (flags, sandboxed) in [
        (&[][..], true),
        // A fork makes its branch from a snapshot.
        (&["--from-snapshot", "s1"][..], true),
        (&["--no-sandbox"][..], false),
    ] {
        let mut args = capture_test_args("claude", flags);
        let said = ah_core::branch_ops::FOR_SANDBOX_OPTION;
        assert_eq!(
            args.branch_sandbox_arg(),
            Some(said),
            "{flags:?}: an unresolved spec counts as a sandbox"
        );
        args.sandbox_config = Some(std::sync::Arc::default());
        let resolved = args.resolve_sandbox_spec(&[]).expect("the spec resolves");
        args.adopt_sandbox(resolved).expect("the spec is adopted");
        assert_eq!(
            args.branch_sandbox_arg(),
            sandboxed.then_some(said),
            "{flags:?}"
        );
    }
}

/// The `--agent` spelling of `agent`.
fn agent_cli_name(agent: AgentSoftware) -> String {
    clap::ValueEnum::to_possible_value(&agent)
        .unwrap_or_else(|| panic!("{agent:?} has no --agent spelling"))
        .get_name()
        .to_string()
}

/// Clear every variable the capture decision reads, so the launch sees the
/// default: no `AH_REQUEST_CAPTURE`, no nesting marker, and no agent's
/// base-URL variable.
fn clear_request_capture_env() -> Vec<EnvVarGuard> {
    let mut guards = vec![
        EnvVarGuard::remove("AH_REQUEST_CAPTURE"),
        EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE"),
    ];
    let mut base_url_vars: Vec<&'static str> = AgentSoftware::all()
        .iter()
        .flat_map(|agent| ah_agents::request_capture::provider_endpoint_env_vars(*agent))
        .copied()
        .collect();
    base_url_vars.sort_unstable();
    base_url_vars.dedup();
    guards.extend(base_url_vars.into_iter().map(EnvVarGuard::remove));
    guards
}

/// HL4 (G1): with `AH_REQUEST_CAPTURE` unset and monitoring on, every agent
/// is wrapped with transparent request capture. Before HL4 the gate wrapped
/// only when the variable was set to an enabling value.
#[test]
#[serial_test::serial(env)]
fn request_capture_enabled_by_default_without_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("request-capture-enabled-by-default");
    let _env = clear_request_capture_env();
    // A notification socket is what a recorded launch has; it does not
    // change the decision either way.
    let _socket = EnvVarGuard::set("AH_NOTIFICATION_SOCKET", "/tmp/ah-monitoring.sock");

    for agent in AgentSoftware::all() {
        let args = capture_test_args(&agent_cli_name(*agent), &[]);
        assert!(
            args.request_capture_should_wrap_agent(*agent),
            "{agent:?}: request capture must be on by default for a monitored launch"
        );
    }

    // `required` keeps wrapping, as before HL4.
    let _required = EnvVarGuard::set("AH_REQUEST_CAPTURE", "required");
    assert!(
        capture_test_args("codex", &[]).request_capture_should_wrap_agent(AgentSoftware::Codex)
    );
}

/// HL4 (G1): the two existing opt-outs each turn the default off:
/// `AH_REQUEST_CAPTURE` set to 0/false/off (or no, in any case) and
/// `--no-monitoring`. Neither is overridden by the other switches, and a
/// launch inside a captured session is never wrapped again.
#[test]
#[serial_test::serial(env)]
fn request_capture_env_zero_disables_default_capture() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("request-capture-env-zero-disables-default");
    let _env = clear_request_capture_env();

    // Control: the same launch is wrapped while nothing opts out.
    assert!(
        capture_test_args("claude", &[]).request_capture_should_wrap_agent(AgentSoftware::Claude)
    );

    for value in ["0", "false", "off", "no", " OFF ", "False"] {
        let _off = EnvVarGuard::set("AH_REQUEST_CAPTURE", value);
        for agent in AgentSoftware::all() {
            assert!(
                !capture_test_args(&agent_cli_name(*agent), &[])
                    .request_capture_should_wrap_agent(*agent),
                "{agent:?}: AH_REQUEST_CAPTURE={value:?} must disable the default"
            );
        }
    }

    // `--no-monitoring` with the variable unset, and even with capture
    // required, or with AntiGravity's capture-routed `--llm-api` backend.
    for agent in AgentSoftware::all() {
        assert!(
            !capture_test_args(&agent_cli_name(*agent), &["--no-monitoring"])
                .request_capture_should_wrap_agent(*agent),
            "{agent:?}: --no-monitoring must disable the default"
        );
    }
    {
        let _required = EnvVarGuard::set("AH_REQUEST_CAPTURE", "required");
        assert!(
            !capture_test_args("claude", &["--no-monitoring"])
                .request_capture_should_wrap_agent(AgentSoftware::Claude)
        );
    }
    assert!(
        !capture_test_args(
            "anti-gravity",
            &["--no-monitoring", "--llm-api", "http://127.0.0.1:18081/v1"]
        )
        .request_capture_should_wrap_agent(AgentSoftware::AntiGravity)
    );

    // Inside a captured session (the wrapper's marker), nothing nests.
    let _nested = EnvVarGuard::set("AH_REQUEST_CAPTURE_ACTIVE", "1");
    assert!(
        !capture_test_args("claude", &[]).request_capture_should_wrap_agent(AgentSoftware::Claude)
    );
}

/// A launch that points the agent at an endpoint of its own is captured by
/// default, and its traffic goes to that endpoint (HL24,
/// specs/LLM-Request-Capture.md § "When capture runs"); a launch given an
/// Agent Harbor proxy (`--llm-api-proxy-url`) is not wrapped, since that proxy
/// captures itself, and requiring capture does not change either.
#[test]
#[serial_test::serial(env)]
fn request_capture_default_wraps_a_launch_with_its_own_endpoint() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("request-capture-default-own-endpoint");
    let _env = clear_request_capture_env();

    let llm_api = capture_test_args("claude", &["--llm-api", "http://127.0.0.1:18081"]);
    let proxy_url = capture_test_args("claude", &["--llm-api-proxy-url", "http://127.0.0.1:18082"]);
    let plain = capture_test_args("claude", &[]);
    assert!(llm_api.request_capture_should_wrap_agent(AgentSoftware::Claude));
    assert!(!proxy_url.request_capture_should_wrap_agent(AgentSoftware::Claude));
    {
        let _base = EnvVarGuard::set("ANTHROPIC_BASE_URL", "http://127.0.0.1:18083");
        assert!(plain.request_capture_should_wrap_agent(AgentSoftware::Claude));
    }

    let _required = EnvVarGuard::set("AH_REQUEST_CAPTURE", "1");
    assert!(llm_api.request_capture_should_wrap_agent(AgentSoftware::Claude));
    assert!(!proxy_url.request_capture_should_wrap_agent(AgentSoftware::Claude));
}

/// AntiGravity has no base-URL override, so its `--llm-api` backend is
/// reached only through the capture wrapper: the launch is wrapped even when
/// `AH_REQUEST_CAPTURE` turns capture off for the process. An agent with an
/// override of its own, such as Codex, is captured by default like any launch
/// with its own endpoint (`specs/LLM-Request-Capture.md` § "When capture
/// runs"), and the opt-out leaves it unwrapped.
#[test]
#[serial_test::serial(env)]
fn antigravity_custom_llm_api_enables_capture_without_global_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("antigravity-custom-api-request-capture");
    let _capture = EnvVarGuard::remove("AH_REQUEST_CAPTURE");
    let _active = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let antigravity = Wrapper::parse_from([
        "cmd",
        "--agent",
        "anti-gravity",
        "--llm-api",
        "http://127.0.0.1:18081/v1",
        "--prompt",
        "say hi",
        "--non-interactive",
    ]);
    assert_eq!(
        antigravity.args.custom_llm_api_capture_backend(AgentSoftware::AntiGravity),
        Some("http://127.0.0.1:18081/v1")
    );
    assert!(
        antigravity.args.request_capture_should_wrap_agent(AgentSoftware::AntiGravity),
        "AntiGravity has no native API endpoint override, so its custom backend must use transparent routing"
    );

    let codex = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--llm-api",
        "http://127.0.0.1:18081/v1",
        "--prompt",
        "say hi",
        "--non-interactive",
    ]);
    assert_eq!(
        codex.args.custom_llm_api_capture_backend(AgentSoftware::Codex),
        None,
        "an agent with its own endpoint override does not need the wrapper to reach it"
    );
    assert!(
        codex.args.request_capture_should_wrap_agent(AgentSoftware::Codex),
        "a launch with its own endpoint is captured by default"
    );

    let _off = EnvVarGuard::set("AH_REQUEST_CAPTURE", "0");
    assert!(
        antigravity.args.request_capture_should_wrap_agent(AgentSoftware::AntiGravity),
        "turning capture off does not cut AntiGravity off from its custom backend"
    );
    assert!(
        !codex.args.request_capture_should_wrap_agent(AgentSoftware::Codex),
        "turning capture off leaves a launch with its own endpoint override unwrapped"
    );
}

/// An `agy` launch with `--llm-api` reaches its backend only through the
/// capture proxy, so one that `--no-monitoring` would leave unwrapped is
/// refused before the agent starts, naming the flag and the backend
/// (`specs/LLM-Request-Capture.md` LRC-REQ10). Without `--llm-api`,
/// `--no-monitoring` launches `agy` unwrapped as before.
#[test]
#[serial_test::serial(env)]
fn antigravity_custom_llm_api_is_refused_with_monitoring_off() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _capture = EnvVarGuard::remove("AH_REQUEST_CAPTURE");
    let _active = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let custom = Wrapper::parse_from([
        "cmd",
        "--agent",
        "agy",
        "--llm-api",
        "http://127.0.0.1:18081/v1",
        "--no-monitoring",
        "--prompt",
        "say hi",
        "--non-interactive",
    ]);
    let refusal = custom
        .args
        .capture_route_launch_check(AgentSoftware::AntiGravity)
        .expect_err("an agy backend reached only through the proxy must not launch unmonitored");
    let text = format!("{refusal:#}");
    assert!(
        text.contains("`--no-monitoring`") && text.contains("http://127.0.0.1:18081/v1"),
        "the refusal names the flag and the backend: {text}"
    );

    let plain = Wrapper::parse_from([
        "cmd",
        "--agent",
        "agy",
        "--no-monitoring",
        "--prompt",
        "say hi",
        "--non-interactive",
    ]);
    plain
        .args
        .capture_route_launch_check(AgentSoftware::AntiGravity)
        .expect("agy without --llm-api launches unmonitored as before");
}

/// When no capture wrapper can be built on the host, a monitored launch fails
/// open and runs unwrapped, except an `agy` launch with `--llm-api`, whose
/// backend only the wrapper reaches: it is refused (LRC-REQ10). The
/// `llm-api-proxy` named here does not exist, so no wrapper can be built; the
/// agent binary is a stand-in that only answers `--version`, and nothing is
/// started.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn antigravity_custom_llm_api_is_refused_without_a_capture_wrapper() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let root = tempfile::tempdir().expect("temp root");
    let home = root.path().join("home");
    let ah_home = root.path().join("ah-home");
    let workspace = root.path().join("workspace");
    let bin = root.path().join("bin");
    for dir in [&home, &ah_home, &workspace, &bin] {
        std::fs::create_dir_all(dir).expect("create directory");
    }
    let stand_in = bin.join("agy");
    ah_test_process_tree::write_executable(&stand_in, "#!/bin/sh\necho 'agy 1.0.0'\n")
        .expect("write stand-in");
    let shim_placeholder = bin.join("shim");
    std::fs::write(&shim_placeholder, "").expect("write shim placeholder");

    let _home = EnvVarGuard::set_path("HOME", &home);
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", &home);
    let _ah_home = EnvVarGuard::set_path("AH_HOME", &ah_home);
    let _binary = EnvVarGuard::set_path("AH_ANTIGRAVITY_BINARY", &stand_in);
    let _proxy = EnvVarGuard::set_path("AH_LLM_API_PROXY_BIN", &bin.join("missing-llm-api-proxy"));
    let _legacy_proxy = EnvVarGuard::remove("LLM_API_PROXY");
    let _shim = EnvVarGuard::set_path("AH_CMDTRACE_SHIM_PATH", &shim_placeholder);
    let _capture = EnvVarGuard::remove("AH_REQUEST_CAPTURE");
    let _active = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE");
    let _routes = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ROUTES");
    let _out_dir = EnvVarGuard::set_path("AH_REQUEST_CAPTURE_OUT_DIR", &root.path().join("out"));
    let _socket = EnvVarGuard::set_path("AH_NOTIFICATION_SOCKET", &root.path().join("n.sock"));
    let _keyring = EnvVarGuard::set("AH_DISABLE_KEYCHAIN_FALLBACK", "1");
    let _session = EnvVarGuard::remove("AH_SESSION_ID");
    let _route = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ROUTE");
    let _backend = EnvVarGuard::remove("AH_REQUEST_CAPTURE_BACKEND");
    let _patterns = EnvVarGuard::remove("AH_SHIELD_DEPARTMENT_PATTERNS");
    let _agy_base = EnvVarGuard::remove("AGY_API_BASE_URL");
    // No lookups of the provider's hosts: the only thing missing for a
    // wrapper is then the proxy program.
    let _origins = EnvVarGuard::set("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9");

    // Interactive on purpose: a one-shot launch is checked for a login first,
    // which the empty HOME does not have.
    let launch = |llm_api: Option<&str>| {
        let mut argv = vec![
            "cmd",
            "--agent",
            "agy",
            "--home-isolation",
            "host",
            "--working-copy",
            "in-place",
            "--cwd",
            workspace.to_str().expect("utf-8 workspace"),
            "--prompt",
            "hello",
        ];
        if let Some(backend) = llm_api {
            argv.extend(["--llm-api", backend]);
        }
        Wrapper::parse_from(argv)
    };
    let agent = local_agent_executor(AgentSoftware::AntiGravity).expect("agy executor");

    // Without `--llm-api` the launch fails open: it is prepared unwrapped,
    // which also shows that no wrapper could be built here.
    let plain = launch(None);
    let config = plain
        .args
        .build_agent_config(
            AgentSoftware::AntiGravity,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("agy launch configuration");
    let (_cmd, wrapped, _shield) = plain
        .args
        .prepare_agent_command_with_optional_request_capture(
            agent.as_ref(),
            AgentSoftware::AntiGravity,
            config,
        )
        .await
        .expect("a launch with no backend of its own fails open");
    assert!(
        !wrapped,
        "no capture wrapper can be built with a missing llm-api-proxy"
    );

    let custom = launch(Some("http://127.0.0.1:9/v1"));
    let config = custom
        .args
        .build_agent_config(
            AgentSoftware::AntiGravity,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("agy launch configuration");
    let refusal = custom
        .args
        .prepare_agent_command_with_optional_request_capture(
            agent.as_ref(),
            AgentSoftware::AntiGravity,
            config,
        )
        .await
        .err()
        .unwrap_or_else(|| {
            panic!("an agy backend reached only through the proxy must not fail open")
        });
    let text = format!("{refusal:#}");
    assert!(
        text.contains("no capture proxy") && text.contains("http://127.0.0.1:9/v1"),
        "the refusal names the missing proxy and the backend: {text}"
    );
}

#[test]
#[serial_test::serial(env)]
fn agent_start_request_capture_codex_home_avoids_temp_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    let temp_home = tempfile::TempDir::new().expect("temp home");
    let _home = EnvVarGuard::set_path("HOME", temp_home.path());
    let _xdg_cache_home = EnvVarGuard::remove("XDG_CACHE_HOME");

    let codex_home = AgentStartArgs::request_capture_codex_home("session/with spaces")
        .expect("request-capture Codex home should be created");
    let temp_dir = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
    let canonical = codex_home.canonicalize().expect("created Codex home should canonicalize");

    assert!(
        !canonical.starts_with(&temp_dir),
        "Codex 0.128 refuses helper setup when CODEX_HOME is under std::env::temp_dir(): {canonical:?}"
    );
    assert!(
        canonical.ends_with("session_with_spaces"),
        "session ids should be path-safe: {canonical:?}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn agent_start_default_agent_is_parseable() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from(["cmd", "--prompt", "say hi", "--non-interactive"]);

    assert_eq!(wrapper.args.agent, AgentSoftware::Codex);
}

/// Verifies --acp-agent-cmd flag parses binary path and arguments.
#[tokio::test]
#[serial_test::parallel(env)]
async fn parse_acp_agent_cmd_flag() {
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "acp",
        "--acp-agent-cmd",
        "/tmp/acp-agent --flag-a foo",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Acp,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("config builds");

    let launch = config.acp_stdio_command.expect("command parsed");
    assert_eq!(launch.binary, PathBuf::from("/tmp/acp-agent"));
    assert_eq!(launch.args, vec!["--flag-a", "foo"]);
}

/// Direct `ah grok --non-interactive` goes through `AgentStartArgs`, then
/// `GrokAgent::prepare_launch()`, before transparent capture wraps the
/// child command. Keep the memory-disabling flag on that direct path so
/// Grok does not perform background memory work between title generation
/// and the main inference request.
#[tokio::test]
#[serial_test::serial(env)]
async fn direct_grok_launcher_prepares_headless_command_without_mode_forced_settings() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let home = tempfile::tempdir().expect("temp HOME");
    let work = tempfile::tempdir().expect("temp cwd");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", home.path());
    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "grok",
        "--home-isolation",
        "isolated",
        "--working-copy",
        "in-place",
        "--cwd",
        work.path().to_str().expect("utf-8 cwd"),
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Grok,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("direct grok config builds");

    let cmd = ah_agents::grok()
        .prepare_launch(config)
        .await
        .expect("direct grok launch prepares");
    let args: Vec<String> =
        cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

    // Grok has no system-prompt channel Agent Harbor delivers on, so the
    // base prompt every launch receives (ANC-AREQ4) rides in front of the
    // task in the headless prompt.
    let prompt = args
        .windows(2)
        .find(|pair| pair[0] == "-p")
        .map(|pair| pair[1].as_str())
        .unwrap_or_else(|| {
            panic!("direct Grok launcher must pass the prompt in headless mode: {args:?}")
        });
    assert!(
        prompt.starts_with("# Agent Harbor Environment System Instructions (Lite)")
            && prompt.ends_with("\n\nhello"),
        "direct Grok launcher must pass the base prompt, then the task, in headless mode: \
         {args:?}"
    );
    // The launch mode never changes a setting's value (Session-Settings.md
    // § Delivery of session settings): memory and subagents follow
    // `agent-config.auto-memory` and `subagent-delegation` alone, and this
    // launch sets neither, so Grok keeps its own defaults.
    assert!(
        !args.iter().any(|arg| arg == "--no-memory"),
        "a headless launch forces no memory setting: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg == "--no-subagents"),
        "a headless launch forces no subagent setting: {args:?}"
    );
}

/// Exercises the real config builder and embedded fragment loader without
/// contacting a provider. The isolated homes prevent credential projection.
#[tokio::test]
#[serial_test::serial(env)]
async fn sub_session_reporting_launch_contract() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let home = tempfile::tempdir().unwrap();
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join(format!("launch-contract-{}.log", uuid::Uuid::new_v4()));
    let _failure_log = FailureLog(log.clone());
    std::fs::write(
        &log,
        "Testing native prompt, durable artifacts, and stored parentage\n",
    )
    .unwrap();
    let _home = EnvVarGuard::set_path("AH_HOME", home.path());
    let _real_home = EnvVarGuard::set_path("_AH_TEST_HOME", home.path());
    let _db = EnvVarGuard::set_path("AH_DAEMON_DB_PATH", &home.path().join("daemon.db"));
    let _recordings = EnvVarGuard::set_path("AH_RECORDINGS_DIR", &home.path().join("recordings"));
    // The deprecated alias as the only recipient input: it must still name
    // the waiting parent.
    let _parent = EnvVarGuard::set("AH_SUPERVISOR_SESSION_ID", "waiting-parent");
    let _notify = EnvVarGuard::remove("AH_NOTIFY_SESSION_ID");
    let _enclosing = EnvVarGuard::remove("AH_SESSION_ID");
    let _runner = EnvVarGuard::remove("AH_TASK_MANAGER_SOCKET");
    let _launch_context = EnvVarGuard::remove("AH_LAUNCH_REPORTING_CONTEXT");
    for software in [AgentSoftware::Claude, AgentSoftware::Codex] {
        let id = format!("child-{}", software.cli_arg());
        let mut args = Wrapper::parse_from([
            "cmd",
            "--agent",
            software.cli_arg(),
            "--session-id",
            &id,
            "--home-isolation",
            "host",
            "--prompt",
            "do the task",
        ])
        .args;
        let config = args
            .build_agent_config(software, &ResolvedCredentials::EnvironmentFallback)
            .await
            .unwrap();
        let system = config.system_prompt.as_ref().expect("native instruction channel");
        assert_eq!(
            system.text.matches("Your final report is your deliverable").count(),
            1
        );
        // Claude Code carries the system text on its own channel; Codex has
        // none Agent Harbor delivers on, so the base prompt every launch
        // receives (ANC-AREQ4) rides in front of the task.
        let prompt = config.prompt.as_deref().expect("the task");
        match software {
            AgentSoftware::Claude => assert_eq!(prompt, "do the task"),
            _ => {
                assert!(
                    prompt.starts_with("# Agent Harbor Environment System Instructions (Lite)")
                        && prompt.ends_with("\n\ndo the task"),
                    "{software:?}: the base prompt, then the task: {prompt}"
                );
                assert_eq!(
                    prompt.matches("Your final report is your deliverable").count(),
                    0
                );
            }
        }
        let env: BTreeMap<_, _> = config.env_vars.iter().cloned().collect();
        let artifacts = PathBuf::from(&env["AH_SESSION_ARTIFACTS_DIR"]);
        let report = PathBuf::from(&env["AH_SESSION_REPORT_FILE"]);
        assert_eq!(report, artifacts.join("report.md"));
        assert!(report.exists());
        args.apply_reporting_launch_config(&config);
        #[cfg(target_os = "linux")]
        {
            // Real private-/tmp, read-only-root sandbox. The production
            // mount list and environment builder are the inputs; no agent
            // or provider needs to run to prove this filesystem boundary.
            let sandbox_env = build_sandbox_process_environment(
                Vec::<(String, String)>::new(),
                env.iter().map(|(key, value)| (key.clone(), Some(value.clone()))),
            );
            let mut command = std::process::Command::new("bwrap");
            command.args([
                "--unshare-user",
                "--ro-bind",
                "/",
                "/",
                "--tmpfs",
                "/tmp",
                "--clearenv",
            ]);
            for path in &args.sandbox_rw_paths() {
                command.arg("--bind").arg(path).arg(path);
            }
            for (key, value) in sandbox_env {
                command.args(["--setenv", &key, &value]);
            }
            command.args(["--", "/bin/sh", "-c",
                "printf 'outcome: done\\nverified' > \"$AH_SESSION_REPORT_FILE\" && printf evidence > \"$AH_SESSION_ARTIFACTS_DIR/evidence\""]);
            let output = command.reliable_output().unwrap();
            assert!(
                output.status.success(),
                "sandbox output: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                std::fs::read_to_string(artifacts.join("evidence")).unwrap(),
                "evidence"
            );
        }
        #[cfg(not(target_os = "linux"))]
        std::fs::write(&report, "outcome: done\nverified").unwrap();
        let db = ah_local_db::Database::open_daemon_default().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::SessionStore::new(db.pool(), &tenant);
        let mut row = store.get(&id).await.unwrap().unwrap();
        assert_eq!(
            ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref()).ids(),
            &["waiting-parent"]
        );
        assert_eq!(
            report,
            ah_core::session_report_file::session_report_file(&id)
                .unwrap()
                .canonicalize()
                .unwrap()
        );
        assert!(matches!(
            crate::session_settle::read_report_file(&report),
            crate::session_settle::ReportFile::Written { ref text, .. }
                if text == "outcome: done\nverified"
        ));
        row.forked_from_session_id = Some("fork-source".into());
        store.update(&row).await.unwrap();
        let fork = args
            .build_agent_config(software, &ResolvedCredentials::EnvironmentFallback)
            .await
            .unwrap();
        assert!(
            !carries_reporting_fragment(&fork),
            "fork must inherit its prompt unchanged"
        );
        assert!(crate::sub_session_reporting::artifacts_dir(&fork).is_none());
        drop(config);
        assert_eq!(
            std::fs::read_to_string(report).unwrap(),
            "outcome: done\nverified"
        );
    }
    let _no_parent = EnvVarGuard::remove("AH_SUPERVISOR_SESSION_ID");
    let _no_notify = EnvVarGuard::remove("AH_NOTIFY_SESSION_ID");
    for &software in AgentSoftware::all() {
        for id in [None, Some("child-claude")] {
            let mut config = AgentLaunchConfig::new(home.path()).prompt("unchanged");
            crate::sub_session_reporting::configure(
                id,
                software,
                false,
                true,
                &ah_lib_loader::AhLib::default(),
                &mut config,
            )
            .await
            .unwrap();
            assert_eq!(config.prompt.as_deref(), Some("unchanged"));
            assert!(
                config.system_prompt.is_none(),
                "{software:?}: top-level/fork"
            );
            assert!(crate::sub_session_reporting::artifacts_dir(&config).is_none());
        }
    }

    // The SDK row may live on another host. Its executor supplies the
    // resolved fact, scoped to the child's id, without an ambient parent.
    let _context = EnvVarGuard::set(
        "AH_LAUNCH_REPORTING_CONTEXT",
        r#"{"session_id":"sdk-child","parent_session_ids":["sdk-parent"],"reuse_prompt":false}"#,
    );
    let sdk = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--session-id",
        "sdk-child",
        "--home-isolation",
        "host",
        "--prompt",
        "sdk task",
    ])
    .args;
    let config = sdk
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    assert!(config.system_prompt.is_some());
    let mut empty = AgentLaunchConfig::new(home.path());
    crate::sub_session_reporting::configure(
        Some("sdk-child"),
        AgentSoftware::Acp,
        true,
        true,
        &ah_lib_loader::AhLib::default(),
        &mut empty,
    )
    .await
    .unwrap();
    let mut preamble =
        crate::sub_session_reporting::pending_preamble(&empty, &ah_lib_loader::AhLib::default())
            .unwrap();
    let first = AgentStartArgs::prepend_role_preamble(&mut preamble, "first task");
    assert_eq!(
        first.matches("Your final report is your deliverable").count(),
        1
    );
    assert_eq!(
        AgentStartArgs::prepend_role_preamble(&mut preamble, "second task"),
        "second task"
    );

    let args = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--home-isolation",
        "host",
        "--prompt",
        "top level",
    ])
    .args;
    let config = args
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    assert!(!carries_reporting_fragment(&config));
    assert!(crate::sub_session_reporting::artifacts_dir(&config).is_none());
    {
        let _context = EnvVarGuard::remove("AH_LAUNCH_REPORTING_CONTEXT");
        let _inside = EnvVarGuard::set("AH_SESSION_ID", "sdk-child");
        let nested = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--home-isolation",
            "host",
            "--prompt",
            "nested task",
        ])
        .args;
        let config = nested
            .build_agent_config(
                AgentSoftware::Claude,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .unwrap();
        let id = &config.env_vars.iter().find(|(key, _)| key == "AH_SESSION_ID").unwrap().1;
        assert_ne!(
            id, "sdk-child",
            "bare starts must not reuse their parent's identity"
        );
        let db = ah_local_db::Database::open_daemon_default().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        let row = ah_local_db::SessionStore::new(db.pool(), &tenant)
            .get(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref()).ids(),
            &["sdk-child"]
        );
    }
    {
        let _own = EnvVarGuard::set("AH_SESSION_ID", "recorded-top");
        let _context = EnvVarGuard::set(
            "AH_LAUNCH_REPORTING_CONTEXT",
            r#"{"session_id":"recorded-top","parent_session_ids":[],"reuse_prompt":false}"#,
        );
        let top = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--home-isolation",
            "host",
            "--prompt",
            "recorded top",
        ])
        .args;
        let config = top
            .build_agent_config(
                AgentSoftware::Claude,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .unwrap();
        assert!(
            !carries_reporting_fragment(&config),
            "recording a top-level launch cannot make it its own child"
        );
    }
    std::fs::write(
        log,
        "PASS: native prompt, artifact persistence, parentage, fork and top-level exclusion\n",
    )
    .unwrap();
}

/// Verifies host home-isolation preserves the real HOME and disables
/// fallback credential copying.
///
/// The fixture is fully controlled: `_AH_TEST_HOME` stands in for the OS
/// passwd home that `ah_core::resolve_real_user_home()` would otherwise
/// read, and `HOME` points at a *different* tempdir. Two reasons this is
/// not `dirs::home_dir()`:
///
///   1. Correctness. Production deliberately resolves host-home launches
///      through `resolve_real_user_home()`, not `dirs::home_dir()`, so that
///      a wrapper which overrides `HOME` (an agent sandbox, CI, Claude
///      Code's own sandbox) cannot redirect the launch away from the real
///      user home the agent CLIs expect. Asserting against
///      `dirs::home_dir()` asserts the behaviour production rejects, and on
///      Windows `dirs::home_dir()` is a registry read that no env var can
///      move. The `assert_ne!` below keeps the fixture honest by proving
///      the resolver ignored the ambient `HOME`.
///   2. Safety. `dirs::home_dir()` is the developer's actual home. A
///      host-home launch writes there — that is the 2026-07-17 pollution
///      incident recorded on `build_agent_config`, where tests overwrote a
///      real `~/.codex/config.toml`. Tests must never name it.
#[tokio::test]
#[serial_test::serial(env)]
async fn home_isolation_host_uses_real_home_without_copying_credentials() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let real_home = tempfile::tempdir().expect("temp real HOME");
    let sandbox_home = tempfile::tempdir().expect("temp sandbox HOME");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", real_home.path());
    let _sandbox_home = EnvVarGuard::set_path("HOME", sandbox_home.path());

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--home-isolation",
        "host",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("host-home config builds");

    assert_eq!(
        config.home_dir,
        real_home.path(),
        "host-home mode must launch against the real user home, not an \
         isolated per-agent home"
    );
    assert_ne!(
        config.home_dir,
        sandbox_home.path(),
        "host-home mode must resolve the real user home rather than the \
         ambient HOME a sandbox wrapper exported"
    );
    assert!(
        !config.copy_credentials,
        "host-home mode must not copy credentials into the real HOME"
    );
}

/// A fake ChatGPT-login `auth.json` (no real token anywhere in it).
#[cfg(unix)]
const FAKE_CODEX_CHATGPT_AUTH: &str = r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"access_token":"fake-access-token-for-tests","id_token":"fake-id-token-for-tests","refresh_token":"fake-refresh-token-for-tests","account_id":"fake-account-for-tests"}}"#;
/// A fake API-key `auth.json`.
#[cfg(unix)]
const FAKE_CODEX_API_KEY_AUTH: &str =
    r#"{"auth_mode":"apikey","OPENAI_API_KEY":"fake-openai-key-for-tests"}"#;
/// An `auth.json` holding only a known placeholder, which is no credential.
#[cfg(unix)]
const PLACEHOLDER_ONLY_CODEX_AUTH: &str = r#"{"OPENAI_API_KEY":"ah-mock-api-key"}"#;

/// How a captured Codex launch must authenticate in one
/// `codex_capture_preserves_native_auth_and_codex_home` case.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedCodexCaptureAuth {
    /// The caller's credential and Codex home are kept.
    Native,
    /// Nothing to keep (HL11): a one-shot launch is refused before it starts
    /// with the no-login message, and an interactive one is wrapped exactly as
    /// [`Self::Native`], with no key, no base URL and no `CODEX_HOME`.
    NothingToKeep,
    /// The hermetic scenario-key route (fresh home, the test's key).
    ScenarioKey,
}

/// One case of `codex_capture_preserves_native_auth_and_codex_home`.
#[cfg(unix)]
struct CodexCaptureCase {
    name: &'static str,
    home_isolation: &'static str,
    /// `auth.json` written to `$HOME/.codex`.
    home_auth: Option<&'static str>,
    /// `auth.json` written to a directory exported as `CODEX_HOME`.
    explicit_codex_home_auth: Option<&'static str>,
    exported_api_key: Option<&'static str>,
    scenario_api_key: Option<&'static str>,
    expected: ExpectedCodexCaptureAuth,
}

/// HL3 (G3): transparent request capture keeps Codex's own authentication.
///
/// Each case runs the real `build_agent_config` and the real
/// `prepare_agent_command_with_optional_request_capture` with the real Codex
/// adapter, and inspects the capture wrapper command they build. Stand-ins:
/// the Codex binary is a shell script that only answers `--version` (the
/// command is built, never run, so no real Codex is needed), and the proxy
/// and redirect shim are existing placeholder files, because the wrapper
/// command only names them. Homes are temporary directories and every
/// credential is fake.
///
/// With a native credential (a ChatGPT login or a key in `auth.json`, in
/// `$HOME/.codex` or an exported `CODEX_HOME`, or an exported key), the agent's
/// effective `CODEX_HOME` and key are the caller's, the wrapper routes Codex
/// only through `HTTPS_PROXY`, and `auth.json` is untouched. Before the fix
/// every case got a fresh, empty `CODEX_HOME` and the `ah-mock-api-key`
/// placeholder, which is what made a real captured Codex run fail with
/// `401 Unauthorized`. A test's scenario key keeps the pinned-key route.
///
/// HL11 (the first fleet matrix): with nothing to keep, capture used to pin
/// Codex to `api.openai.com` with `ah-mock-api-key`, which a real launch sent
/// to OpenAI (401). Now a one-shot launch with nothing to keep is refused
/// with the no-login message, and an interactive one gets no key and no base
/// URL; this fails with the mock fallback restored in `codex_capture_auth`.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn codex_capture_preserves_native_auth_and_codex_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    use ExpectedCodexCaptureAuth::{Native, NothingToKeep, ScenarioKey};

    let log_path = create_test_log("codex-capture-preserves-native-auth");
    let _failure_log = FailureLog(log_path.clone());
    let cases = [
        CodexCaptureCase {
            name: "host-home ChatGPT login",
            home_isolation: "host",
            home_auth: Some(FAKE_CODEX_CHATGPT_AUTH),
            explicit_codex_home_auth: None,
            exported_api_key: None,
            scenario_api_key: None,
            expected: Native,
        },
        CodexCaptureCase {
            name: "host-home API key in auth.json",
            home_isolation: "host",
            home_auth: Some(FAKE_CODEX_API_KEY_AUTH),
            explicit_codex_home_auth: None,
            exported_api_key: None,
            scenario_api_key: None,
            expected: Native,
        },
        CodexCaptureCase {
            name: "explicit CODEX_HOME with a ChatGPT login",
            home_isolation: "host",
            home_auth: None,
            explicit_codex_home_auth: Some(FAKE_CODEX_CHATGPT_AUTH),
            exported_api_key: None,
            scenario_api_key: None,
            expected: Native,
        },
        CodexCaptureCase {
            name: "exported API key, no auth.json",
            home_isolation: "host",
            home_auth: None,
            explicit_codex_home_auth: None,
            exported_api_key: Some("fake-exported-openai-key-for-tests"),
            scenario_api_key: None,
            expected: Native,
        },
        CodexCaptureCase {
            name: "isolated home seeded from the host login",
            home_isolation: "isolated",
            home_auth: Some(FAKE_CODEX_CHATGPT_AUTH),
            explicit_codex_home_auth: None,
            exported_api_key: None,
            scenario_api_key: None,
            expected: Native,
        },
        CodexCaptureCase {
            name: "no credential at all",
            home_isolation: "host",
            home_auth: None,
            explicit_codex_home_auth: None,
            exported_api_key: None,
            scenario_api_key: None,
            expected: NothingToKeep,
        },
        CodexCaptureCase {
            name: "placeholder-only auth.json",
            home_isolation: "host",
            home_auth: Some(PLACEHOLDER_ONLY_CODEX_AUTH),
            explicit_codex_home_auth: None,
            exported_api_key: Some("ah-mock-api-key"),
            scenario_api_key: None,
            expected: NothingToKeep,
        },
        CodexCaptureCase {
            name: "negative control: a test chose a scenario key",
            home_isolation: "host",
            home_auth: Some(FAKE_CODEX_CHATGPT_AUTH),
            explicit_codex_home_auth: None,
            exported_api_key: None,
            scenario_api_key: Some("test-key-main_agent"),
            expected: ScenarioKey,
        },
    ];
    for case in &cases {
        run_codex_capture_case(case, &log_path).await;
    }
}

#[cfg(unix)]
async fn run_codex_capture_case(case: &CodexCaptureCase, log_path: &Path) {
    use super::super::account_resolution::ResolvedCredentials;
    use crate::agent_launchers::request_capture_codex_api_key;
    use std::io::Write as _;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let name = case.name;
    let root = tempfile::tempdir().expect("temp root");
    let home = root.path().join("home");
    let ah_home = root.path().join("ah-home");
    let workspace = root.path().join("workspace");
    let explicit_codex_home = root.path().join("explicit-codex-home");
    let bin = root.path().join("bin");
    for dir in [&home, &ah_home, &workspace, &bin] {
        std::fs::create_dir_all(dir).expect("create case directory");
    }
    let codex = bin.join("codex");
    ah_test_process_tree::write_executable(&codex, "#!/bin/sh\necho 'codex-cli 0.0.0'\n")
        .expect("write codex stand-in");
    let placeholder_file = bin.join("named-only");
    std::fs::write(&placeholder_file, "").expect("write proxy/shim placeholder");

    let auth_files: Vec<PathBuf> = [
        (case.home_auth, home.join(".codex")),
        (case.explicit_codex_home_auth, explicit_codex_home.clone()),
    ]
    .into_iter()
    .filter_map(|(contents, dir)| {
        let contents = contents?;
        std::fs::create_dir_all(&dir).expect("create Codex home");
        let path = dir.join("auth.json");
        std::fs::write(&path, contents).expect("write fake auth.json");
        Some(path)
    })
    .collect();

    let _home = EnvVarGuard::set_path("HOME", &home);
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", &home);
    let _ah_home = EnvVarGuard::set_path("AH_HOME", &ah_home);
    let _codex_bin = EnvVarGuard::set_path("AH_CODEX_BINARY", &codex);
    let _proxy = EnvVarGuard::set_path("AH_LLM_API_PROXY_BIN", &placeholder_file);
    let _legacy_proxy = EnvVarGuard::remove("LLM_API_PROXY");
    let _shim = EnvVarGuard::set_path("AH_CMDTRACE_SHIM_PATH", &placeholder_file);
    let _capture = EnvVarGuard::set("AH_REQUEST_CAPTURE", "1");
    let _active = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE");
    let _origins = EnvVarGuard::set("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9");
    let _routes = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ROUTES");
    let _route = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ROUTE");
    let _backend = EnvVarGuard::remove("AH_REQUEST_CAPTURE_BACKEND");
    let _out_dir = EnvVarGuard::set_path("AH_REQUEST_CAPTURE_OUT_DIR", &root.path().join("out"));
    let _socket = EnvVarGuard::set_path("AH_NOTIFICATION_SOCKET", &root.path().join("n.sock"));
    let _session = EnvVarGuard::remove("AH_SESSION_ID");
    let _scenario = match case.scenario_api_key {
        Some(key) => EnvVarGuard::set("AH_REQUEST_CAPTURE_CODEX_API_KEY", key),
        None => EnvVarGuard::remove("AH_REQUEST_CAPTURE_CODEX_API_KEY"),
    };
    let _explicit_codex_home = match case.explicit_codex_home_auth {
        Some(_) => EnvVarGuard::set_path("CODEX_HOME", &explicit_codex_home),
        None => EnvVarGuard::remove("CODEX_HOME"),
    };
    let _openai_key = match case.exported_api_key {
        Some(key) => EnvVarGuard::set("OPENAI_API_KEY", key),
        None => EnvVarGuard::remove("OPENAI_API_KEY"),
    };
    // Restored after the case: the scenario-key route still exports these into
    // this process, which must not leak into the next case.
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
    let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
    let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");

    let auth_before: Vec<Vec<u8>> = auth_files
        .iter()
        .map(|path| std::fs::read(path).expect("read auth.json"))
        .collect();
    let session_id = format!("hl3-codex-capture-{}", uuid::Uuid::new_v4());
    let parse = |one_shot: bool| {
        let mut argv = vec![
            "cmd",
            "--agent",
            "codex",
            "--home-isolation",
            case.home_isolation,
            "--working-copy",
            "in-place",
            "--cwd",
            workspace.to_str().expect("utf-8 workspace"),
            "--session-id",
            &session_id,
            "--prompt",
            "hello",
        ];
        if one_shot {
            argv.push("--non-interactive");
        }
        Wrapper::parse_from(argv)
    };
    let agent = ah_agents::codex();
    let agent = &agent;
    let prepare = |wrapper: Wrapper| async move {
        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .unwrap_or_else(|error| panic!("{name}: config builds: {error:#}"));
        wrapper
            .args
            .prepare_agent_command_with_optional_request_capture(
                agent,
                AgentSoftware::Codex,
                config,
            )
            .await
    };
    if case.expected == ExpectedCodexCaptureAuth::NothingToKeep {
        let refusal = prepare(parse(true))
            .await
            .err()
            .unwrap_or_else(|| panic!("{name}: a one-shot launch with nothing to keep is refused"));
        assert_eq!(
            refusal.to_string(),
            ah_agents::codex::NO_LOGIN_REFUSAL,
            "{name}: the refusal names what was checked and how to log in"
        );
    }
    // A launch with nothing to keep is otherwise checked interactively, where
    // Codex shows its own login.
    let one_shot = case.expected != ExpectedCodexCaptureAuth::NothingToKeep;
    let (cmd, wrapped, _shield_secrets_file) = prepare(parse(one_shot))
        .await
        .unwrap_or_else(|error| panic!("{name}: captured launch prepares: {error:#}"));

    let args: Vec<String> =
        cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let templates: Vec<&str> = args
        .windows(2)
        .filter(|pair| pair[0] == "--child-env-template")
        .map(|pair| pair[1].as_str())
        .collect();
    // The agent's environment: the wrapper's own setting, else this process's.
    let effective = |key: &str| -> Option<String> {
        match cmd.as_std().get_envs().find(|(env_key, _)| *env_key == key) {
            Some((_, value)) => value.map(|value| value.to_string_lossy().into_owned()),
            None => std::env::var(key).ok(),
        }
    };
    let effective_codex_home = effective("CODEX_HOME").map(PathBuf::from);
    let effective_key = effective("OPENAI_API_KEY");
    let capabilities: serde_json::Value = serde_json::from_str(
        &effective("AH_MONITORING_CAPABILITIES").expect("monitoring capabilities exported"),
    )
    .expect("monitoring capabilities JSON");
    writeln!(
        std::fs::OpenOptions::new().append(true).open(log_path).expect("open test log"),
        "case={name}\nwrapped={wrapped}\nprogram={:?}\ntemplates={templates:?}\n\
         CODEX_HOME={effective_codex_home:?}\ncapabilities={capabilities}\n",
        cmd.as_std().get_program(),
    )
    .expect("append test log");

    assert!(wrapped, "{name}: the capture wrapper is built");
    assert_eq!(cmd.as_std().get_program(), placeholder_file.as_os_str());
    assert_eq!(
        capabilities["llm_request_capture"], true,
        "{name}: a wrapped agent is told that its requests are captured"
    );
    assert!(
        templates.contains(&"HTTPS_PROXY=http://{mitm_addr}"),
        "{name}: Codex always reaches its provider through the MITM proxy interface"
    );
    let capture_home_marker = std::path::Component::Normal("request-capture-codex-homes".as_ref());
    let in_capture_home = effective_codex_home
        .as_deref()
        .is_some_and(|path| path.components().any(|part| part == capture_home_marker));
    let overriding_templates: Vec<&str> = templates
        .iter()
        .copied()
        .filter(|template| {
            [
                "OPENAI_API_KEY=",
                "CODEX_API_KEY=",
                "OPENAI_BASE_URL=",
                "OPENAI_API_BASE=",
                "CODEX_API_BASE=",
            ]
            .iter()
            .any(|prefix| template.starts_with(prefix))
        })
        .collect();

    match case.expected {
        ExpectedCodexCaptureAuth::Native | ExpectedCodexCaptureAuth::NothingToKeep => {
            assert!(
                overriding_templates.is_empty(),
                "{name}: the wrapper must not replace Codex's key or provider origin: \
                 {overriding_templates:?}"
            );
            assert!(
                !in_capture_home,
                "{name}: capture must not move Codex to an empty CODEX_HOME: \
                 {effective_codex_home:?}"
            );
            assert_eq!(
                effective_key.as_deref(),
                case.exported_api_key,
                "{name}: the agent's key is exactly the caller's (none, or the exported one)"
            );
            assert_eq!(
                std::env::var("OPENAI_BASE_URL").ok(),
                None,
                "{name}: capture must not export a provider origin into this process"
            );
            match (case.home_isolation, case.explicit_codex_home_auth) {
                ("isolated", _) => {
                    let session_codex_home =
                        effective_codex_home.as_ref().expect("isolated launch sets CODEX_HOME");
                    assert!(
                        session_codex_home.starts_with(&ah_home),
                        "{name}: an isolated launch reads its AH-owned home: \
                         {session_codex_home:?}"
                    );
                    assert_eq!(
                        std::fs::read(session_codex_home.join("auth.json"))
                            .expect("session auth.json"),
                        auth_before[0],
                        "{name}: the AH-owned home holds the caller's own login"
                    );
                }
                (_, Some(_)) => assert_eq!(
                    effective_codex_home.as_deref(),
                    Some(explicit_codex_home.as_path()),
                    "{name}: the caller's CODEX_HOME is kept"
                ),
                // Unset: Codex reads `$HOME/.codex`, the caller's home.
                (_, None) => assert_eq!(
                    effective_codex_home, None,
                    "{name}: Codex keeps reading the caller's $HOME/.codex"
                ),
            }
        }
        ExpectedCodexCaptureAuth::ScenarioKey => {
            let key = request_capture_codex_api_key().expect("the case sets a scenario key");
            assert!(
                overriding_templates.contains(&format!("OPENAI_API_KEY={key}").as_str()),
                "{name}: the scenario-key route pins the scenario key: \
                 {overriding_templates:?}"
            );
            assert!(
                in_capture_home,
                "{name}: the scenario-key route reads a fresh AH-owned Codex home: \
                 {effective_codex_home:?}"
            );
        }
    }
    for (path, before) in auth_files.iter().zip(&auth_before) {
        assert_eq!(
            &std::fs::read(path).expect("re-read auth.json"),
            before,
            "{name}: {} must be left byte-identical",
            path.display()
        );
    }
    if in_capture_home {
        if let Some(path) = effective_codex_home {
            // The fresh home may fall back to this crate's `target/`.
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// HL11 invariant: no launch Agent Harbor builds hands a known placeholder
/// key ([`ah_agents::llm_credentials::KNOWN_PLACEHOLDER_API_KEYS`]) to a real
/// provider. A placeholder may appear in the agent's environment, the capture
/// wrapper's child-environment templates or the argv only together with a base
/// URL, and only when every base URL there is loopback or the capture MITM
/// (`{mitm_addr}`).
///
/// Each agent with a host-home launcher runs with an empty temporary HOME (no
/// credential anywhere, nothing exported), capture on, interactively and
/// one-shot, through the real `build_agent_config` and
/// `prepare_agent_command_with_optional_request_capture`; the agent binaries
/// are stand-ins that only answer `--version`, and the proxy and shim are
/// named placeholder files, as in `codex_capture_preserves_native_auth_and_codex_home`.
/// A refused launch carries nothing and passes. The first fleet matrix's Codex
/// launch broke this (`api.openai.com` with `ah-mock-api-key`), and the test
/// fails with the mock fallback restored in `codex_capture_auth`.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn no_launch_hands_a_placeholder_key_to_a_real_provider() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;
    use std::io::Write as _;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    const BASE_URL_VARS: &[&str] = &[
        "OPENAI_BASE_URL",
        "OPENAI_API_BASE",
        "CODEX_API_BASE",
        "ANTHROPIC_BASE_URL",
        "XAI_BASE_URL",
        "GROK_BASE_URL",
        "AMP_URL",
        "GOOGLE_GEMINI_BASE_URL",
    ];
    fn local(url: &str) -> bool {
        if url.contains("{mitm_addr}") {
            return true;
        }
        url::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]"))
    }

    let log_path = create_test_log("no-launch-hands-a-placeholder-to-a-real-provider");
    let _failure_log = FailureLog(log_path.clone());
    let root = tempfile::tempdir().expect("temp root");
    let home = root.path().join("home");
    let ah_home = root.path().join("ah-home");
    let workspace = root.path().join("workspace");
    let bin = root.path().join("bin");
    for dir in [&home, &ah_home, &workspace, &bin] {
        std::fs::create_dir_all(dir).expect("create directory");
    }
    let stand_in = bin.join("agent");
    ah_test_process_tree::write_executable(&stand_in, "#!/bin/sh\necho 'agent 1.0.0'\n")
        .expect("write stand-in");
    let placeholder_file = bin.join("named-only");
    std::fs::write(&placeholder_file, "").expect("write proxy/shim placeholder");

    let _home = EnvVarGuard::set_path("HOME", &home);
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", &home);
    let _ah_home = EnvVarGuard::set_path("AH_HOME", &ah_home);
    let _proxy = EnvVarGuard::set_path("AH_LLM_API_PROXY_BIN", &placeholder_file);
    let _legacy_proxy = EnvVarGuard::remove("LLM_API_PROXY");
    let _shim = EnvVarGuard::set_path("AH_CMDTRACE_SHIM_PATH", &placeholder_file);
    let _capture = EnvVarGuard::set("AH_REQUEST_CAPTURE", "1");
    let _active = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE");
    let _origins = EnvVarGuard::set("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9");
    let _out_dir = EnvVarGuard::set_path("AH_REQUEST_CAPTURE_OUT_DIR", &root.path().join("out"));
    let _socket = EnvVarGuard::set_path("AH_NOTIFICATION_SOCKET", &root.path().join("n.sock"));
    let _keyring = EnvVarGuard::set("AH_DISABLE_KEYCHAIN_FALLBACK", "1");
    let mut removed = Vec::new();
    for key in [
        "AH_REQUEST_CAPTURE_ROUTES",
        "AH_REQUEST_CAPTURE_ROUTE",
        "AH_REQUEST_CAPTURE_BACKEND",
        "AH_REQUEST_CAPTURE_CODEX_API_KEY",
        "AH_SESSION_ID",
        "CODEX_HOME",
        "GROK_HOME",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "XAI_API_KEY",
        "AMP_API_KEY",
        "OPENCODE_API_KEY",
        "OPENCODE_AUTH_CONTENT",
        "OPENCODE_CONFIG_CONTENT",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
    ]
    .into_iter()
    .chain(BASE_URL_VARS.iter().copied())
    {
        removed.push(EnvVarGuard::remove(key));
    }

    let agents = [
        (AgentSoftware::Codex, "codex", "AH_CODEX_BINARY"),
        (AgentSoftware::Claude, "claude", "AH_CLAUDE_BINARY"),
        (AgentSoftware::Grok, "grok", "AH_GROK_BINARY"),
        (AgentSoftware::Opencode, "opencode", "AH_OPENCODE_BINARY"),
        (AgentSoftware::Amp, "amp", "AH_AMP_BINARY"),
        (AgentSoftware::AntiGravity, "agy", "AH_ANTIGRAVITY_BINARY"),
    ];
    let mut checked = 0;
    for (software, name, binary_env) in agents {
        let _binary = EnvVarGuard::set_path(binary_env, &stand_in);
        for one_shot in [false, true] {
            let case = format!("{name} one_shot={one_shot}");
            let mut argv = vec![
                "cmd",
                "--agent",
                name,
                "--home-isolation",
                "host",
                "--working-copy",
                "in-place",
                "--cwd",
                workspace.to_str().expect("utf-8 workspace"),
                "--prompt",
                "hello",
            ];
            if one_shot {
                argv.push("--non-interactive");
            }
            let wrapper = Wrapper::parse_from(argv);
            let config = match wrapper
                .args
                .build_agent_config(software, &ResolvedCredentials::EnvironmentFallback)
                .await
            {
                Ok(config) => config,
                Err(error) => {
                    writeln!(
                        std::fs::OpenOptions::new().append(true).open(&log_path).expect("log"),
                        "{case}: config refused: {error:#}"
                    )
                    .expect("append log");
                    continue;
                }
            };
            let agent =
                local_agent_executor(software).unwrap_or_else(|| panic!("{case}: no executor"));
            let (cmd, _wrapped, _shield_secrets_file) = match wrapper
                .args
                .prepare_agent_command_with_optional_request_capture(
                    agent.as_ref(),
                    software,
                    config,
                )
                .await
            {
                Ok(prepared) => prepared,
                Err(error) => {
                    writeln!(
                        std::fs::OpenOptions::new().append(true).open(&log_path).expect("log"),
                        "{case}: launch refused: {error:#}"
                    )
                    .expect("append log");
                    continue;
                }
            };
            checked += 1;
            let std_cmd = cmd.as_std();
            // Every assignment the agent can see that Agent Harbor made: the
            // command's own environment (it inherits nothing placeholder-like,
            // since nothing was exported), the wrapper's templates, and argv.
            let mut assignments: Vec<(String, String)> = std_cmd
                .get_envs()
                .filter_map(|(key, value)| {
                    Some((
                        key.to_string_lossy().into_owned(),
                        value?.to_string_lossy().into_owned(),
                    ))
                })
                .collect();
            let args: Vec<String> =
                std_cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            for pair in args.windows(2) {
                if pair[0] == "--child-env-template" {
                    if let Some((key, value)) = pair[1].split_once('=') {
                        assignments.push((key.to_string(), value.to_string()));
                    }
                }
            }
            let placeholders: Vec<String> = assignments
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .chain(args.iter().cloned())
                .filter(|text| {
                    ah_agents::llm_credentials::KNOWN_PLACEHOLDER_API_KEYS
                        .iter()
                        .any(|placeholder| text.contains(placeholder))
                })
                .collect();
            let base_urls: Vec<&String> = assignments
                .iter()
                .filter(|(key, _)| BASE_URL_VARS.contains(&key.as_str()))
                .map(|(_, value)| value)
                .collect();
            writeln!(
                std::fs::OpenOptions::new().append(true).open(&log_path).expect("log"),
                "{case}: program={:?}\nplaceholders={placeholders:?}\nbase_urls={base_urls:?}\n",
                std_cmd.get_program()
            )
            .expect("append log");
            if !placeholders.is_empty() {
                assert!(
                    !base_urls.is_empty() && base_urls.iter().all(|url| local(url)),
                    "{case}: a placeholder ({placeholders:?}) reaches the agent with base URLs \
                     {base_urls:?}, so it would be presented to a real provider"
                );
            }
        }
    }
    assert!(
        checked >= 6,
        "most launches must actually be built for the invariant to mean anything (built \
         {checked}); see the log"
    );
}

/// An agent launched into its AH-managed home gets the launcher's cache
/// locations (`specs/Credentials-Management.md` § "Developer Caches In An
/// AH-Managed Home"): the launcher exports them into its own environment,
/// and each adapter's command inherits them — including OpenCode's and
/// Goose's, whose adapters used to point `XDG_CACHE_HOME` into the managed
/// home.
///
/// The environment asserted is the *effective* one: the command's own
/// setting, else what it inherits from this process. Before the fix Claude's
/// was unset, so the repository dev shell built into
/// `$AH_HOME/agents/claude/.cache`.
#[tokio::test]
#[serial_test::serial(env)]
async fn isolated_agent_command_keeps_the_launchers_cache_dirs() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let developer_home = tempfile::tempdir().expect("temp developer HOME");
    let ah_home = tempfile::tempdir().expect("temp AH_HOME");
    let work = tempfile::tempdir().expect("temp cwd");
    let cargo_home = developer_home.path().join(".cache/ah/cargo-home");
    let _home = EnvVarGuard::set_path("HOME", developer_home.path());
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", developer_home.path());
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _xdg_cache_home = EnvVarGuard::remove("XDG_CACHE_HOME");
    let _cargo_home = EnvVarGuard::set_path("CARGO_HOME", &cargo_home);
    let _rustup_home = EnvVarGuard::remove("RUSTUP_HOME");
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key");

    for (agent_software, agent) in [
        (
            AgentSoftware::Claude,
            Box::new(ah_agents::claude()) as Box<dyn AgentExecutor>,
        ),
        (AgentSoftware::Opencode, Box::new(ah_agents::opencode())),
        (AgentSoftware::Goose, Box::new(ah_agents::goose())),
    ] {
        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            agent_software.cli_arg(),
            "--home-isolation",
            "isolated",
            "--working-copy",
            "in-place",
            "--cwd",
            work.path().to_str().expect("utf-8 cwd"),
            "--prompt",
            "hello",
            "--non-interactive",
        ]);
        // What `run()` does before any launch path prepares the agent.
        wrapper.args.export_developer_cache_env();
        let config = wrapper
            .args
            .build_agent_config(agent_software, &ResolvedCredentials::EnvironmentFallback)
            .await
            .expect("isolated config builds");
        let managed_home = AgentStartArgs::managed_agent_home_path(ah_home.path(), agent_software);
        assert_eq!(
            config.home_dir, managed_home,
            "precondition: an isolated launch"
        );

        let cmd = agent.prepare_launch(config).await.expect("isolated launch prepares");
        let effective = |key: &str| -> Option<String> {
            match cmd.as_std().get_envs().find(|(name, _)| *name == key) {
                Some((_, value)) => value.map(|value| value.to_string_lossy().into_owned()),
                None => std::env::var(key).ok(),
            }
        };

        assert_eq!(
            effective("HOME").map(PathBuf::from),
            Some(managed_home.clone()),
            "{agent_software:?}: precondition: the agent's HOME is its managed home"
        );
        assert_eq!(
            effective("XDG_CACHE_HOME").map(PathBuf::from),
            Some(developer_home.path().join(".cache")),
            "{agent_software:?}: the agent's cache is the launcher's $HOME/.cache, not \
             {}",
            managed_home.join(".cache").display()
        );
        assert_eq!(
            effective("CARGO_HOME").map(PathBuf::from),
            Some(cargo_home.clone()),
            "{agent_software:?}: the launcher's explicit CARGO_HOME reaches the agent"
        );
        assert_eq!(
            effective("RUSTUP_HOME"),
            None,
            "{agent_software:?}: a location the launcher left unset is not invented"
        );
    }
}

/// The Linux sandbox builds its agent's environment from an allowlist; the
/// developer's tool-cache locations are on it, so a sandboxed agent in a
/// managed home keeps them as an unsandboxed one does.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn sandbox_environment_keeps_the_developers_tool_cache_locations() {
    let parent = [
        ("XDG_CACHE_HOME", "/home/dev/.cache"),
        ("CARGO_HOME", "/home/dev/.cache/ah/cargo-home"),
        ("RUSTUP_HOME", "/home/dev/.rustup"),
        ("GOPATH", "/home/dev/go"),
        ("CARGO_TARGET_DIR", "/home/dev/.cache/ah/cargo-target/0123"),
    ]
    .map(|(key, value)| (key.to_string(), value.to_string()));
    let environment: HashMap<String, String> =
        build_sandbox_process_environment(parent, std::iter::empty())
            .into_iter()
            .collect();
    for key in ["XDG_CACHE_HOME", "CARGO_HOME", "RUSTUP_HOME", "GOPATH"] {
        assert!(
            environment.contains_key(key),
            "{key} must reach the sandboxed agent"
        );
    }
    // Preserved, not re-derived: FSS-REQ-WARM5 names `CARGO_TARGET_DIR`
    // explicitly among the build-cache locations the launch "MUST preserve
    // ... into the session unchanged", so that a path-preserving branch build
    // reuses the CoW-inherited warm target instead of a cold per-directory
    // default. `sandbox_parent_env_is_allowed` lists it for that reason
    // (5ae5294681, 2026-11-05); this assertion was written against the earlier
    // contract (4be77410ce, 2026-10-14) and inverted ever since.
    assert_eq!(
        environment.get("CARGO_TARGET_DIR").map(String::as_str),
        Some("/home/dev/.cache/ah/cargo-target/0123"),
        "FSS-REQ-WARM5: the launcher's build-output location is preserved unchanged"
    );
}

/// HD-AREQ7: the recorder's cap on one turn's total overload hold reaches
/// the capture proxy inside the Linux sandbox, beside its declaration that
/// it reads the overload notices.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn sandbox_environment_keeps_the_recorders_overload_declarations() {
    let parent = [
        (
            ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV,
            "3600000",
        ),
        ("AH_NOTIFICATION_OVERLOAD_HOLD", "/run/notify/events.sock"),
        ("AH_NOTIFICATION_LOGIN_REJECTED", "/run/notify/events.sock"),
    ]
    .map(|(key, value)| (key.to_string(), value.to_string()));
    let environment: HashMap<String, String> =
        build_sandbox_process_environment(parent, std::iter::empty())
            .into_iter()
            .collect();
    assert_eq!(
        environment
            .get(ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV)
            .map(String::as_str),
        Some("3600000")
    );
    assert!(environment.contains_key("AH_NOTIFICATION_OVERLOAD_HOLD"));
    assert!(environment.contains_key("AH_NOTIFICATION_LOGIN_REJECTED"));
}

/// Exercise launch resolution, not just the native-policy helper.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn native_codex_configuration_wins_unless_ah_model_is_explicit() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("native-codex-launch-precedence");
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let home = tempfile::tempdir().unwrap();
    let _codex_home = EnvVarGuard::set_path("CODEX_HOME", home.path());
    std::fs::write(
        home.path().join("config.toml"),
        "model_provider = 'ollama'\nmodel = 'user-selected'\n",
    )
    .unwrap();
    for explicit in [false, true] {
        let mut args = vec!["cmd", "--agent", "codex", "--non-interactive"];
        if explicit {
            args.extend(["--model", "explicit-choice"]);
        }
        let config = Wrapper::parse_from(args)
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .unwrap();
        assert_eq!(
            config.model.as_deref(),
            explicit.then_some("explicit-choice")
        );
    }
}

/// A native launch without an explicit model adds no model: the agent keeps
/// its own default (specs/Model-Selection.md).
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn agent_start_without_a_requested_model_selects_none() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("agent-start-no-default-model");
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set_path("HOME", home.path());
    let _codex_home = EnvVarGuard::set_path("CODEX_HOME", home.path());
    let _codex_model = EnvVarGuard::remove("CODEX_MODEL");
    let _claude_model = EnvVarGuard::remove("ANTHROPIC_MODEL");
    let _gemini_model = EnvVarGuard::remove("GEMINI_MODEL");
    let _copilot_model = EnvVarGuard::remove("COPILOT_MODEL");
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    for (agent_arg, software) in [
        ("codex", AgentSoftware::Codex),
        ("claude", AgentSoftware::Claude),
        ("copilot", AgentSoftware::Copilot),
        ("gemini", AgentSoftware::Gemini),
    ] {
        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            agent_arg,
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(software, &ResolvedCredentials::EnvironmentFallback)
            .await
            .expect("config builds");

        assert!(
            config.model.is_none(),
            "AH must not choose a model for {agent_arg}: {:?}",
            config.model
        );
    }
}

/// Verifies custom LLM API launches do not depend on ambient stored credentials.
#[tokio::test]
#[serial_test::parallel(env)]
async fn custom_llm_api_uses_placeholder_credentials_without_copying() {
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("custom-llm-api-placeholder");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--llm-api",
        "http://127.0.0.1:52795/v1",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("config builds");

    assert_eq!(
        config.api_server.as_deref(),
        Some("http://127.0.0.1:52795/v1")
    );
    assert_eq!(
        config.api_key.as_deref(),
        Some(CUSTOM_LLM_API_PLACEHOLDER_KEY)
    );
    assert!(
        !config.copy_credentials,
        "custom LLM API launches should not copy ambient credentials"
    );
}

/// Verifies explicit stored accounts are copied for custom endpoints without
/// exporting the hermetic placeholder API key.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn custom_llm_api_with_account_copies_credentials_without_placeholder() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("custom-llm-api-account");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
    let stored_credentials = serde_json::json!({
        "OPENAI_API_KEY": "stored-account-secret"
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &stored_credentials,
        None,
        None,
    )
    .await
    .expect("stored account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "work",
        "--llm-api",
        "http://127.0.0.1:52795/v1",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account)),
        )
        .await
        .expect("config builds and stored credentials are copied");

    assert_eq!(
        config.api_server.as_deref(),
        Some("http://127.0.0.1:52795/v1")
    );
    assert_eq!(
        config.api_key.as_deref(),
        Some("stored-account-secret"),
        "stored-account launches must carry the selected API key, not a placeholder"
    );
    assert!(!config.api_key_is_placeholder);
    assert!(
        !config.copy_credentials,
        "stored account credentials are copied explicitly, not via ambient fallback"
    );

    let copied_credentials_path = config.home_dir.join(".codex").join("auth.json");
    let copied_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&copied_credentials_path)
            .await
            .expect("copied Codex credentials should exist"),
    )
    .expect("copied credentials should be valid JSON");
    assert_eq!(copied_credentials, stored_credentials);
}

/// Verifies an implicit stored account with a corrupted key file does not
/// abort launches that can fall back to environment credentials.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn implicit_stored_account_with_corrupt_key_falls_back_to_environment() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("implicit-corrupt-account-fallback");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

    let config = ah_credentials::CredentialsConfig::default();
    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
    let registry = ah_credentials::AccountRegistry::new(config.clone());
    registry.load().await.expect("registry should load");
    registry
        .add_account(account.clone())
        .await
        .expect("implicit account should be registered");
    registry.save().await.expect("registry should be saved");

    let credential_path = ah_credentials::storage::credential_file_path(
        &config,
        &account.name,
        &account.agent,
        account.encrypted,
    )
    .expect("credential path should resolve");
    tokio::fs::create_dir_all(credential_path.parent().unwrap())
        .await
        .expect("credential parent should be created");
    tokio::fs::write(&credential_path, b"{not valid json")
        .await
        .expect("corrupt credential should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account)),
        )
        .await
        .expect("implicit corrupt account should fall back to environment credentials");

    assert!(
        config.copy_credentials,
        "implicit corrupt stored accounts should use the normal environment fallback"
    );
    assert!(
        !config.home_dir.join(".codex/auth.json").exists(),
        "the corrupt registry credential must not be projected into the agent home"
    );
    assert!(
        !AgentStartArgs::agent_home_projection_marker_path(&config.home_dir).exists(),
        "environment fallback must not leave a stored-account projection marker"
    );
}

/// Verifies explicit `--account` remains strict when the selected key file
/// is corrupted.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn explicit_stored_account_with_corrupt_key_still_errors() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("explicit-corrupt-account-error");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

    let config = ah_credentials::CredentialsConfig::default();
    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
    let registry = ah_credentials::AccountRegistry::new(config.clone());
    registry.load().await.expect("registry should load");
    registry
        .add_account(account.clone())
        .await
        .expect("explicit account should be registered");
    registry.save().await.expect("registry should be saved");

    let credential_path = ah_credentials::storage::credential_file_path(
        &config,
        &account.name,
        &account.agent,
        account.encrypted,
    )
    .expect("credential path should resolve");
    tokio::fs::create_dir_all(credential_path.parent().unwrap())
        .await
        .expect("credential parent should be created");
    tokio::fs::write(&credential_path, b"{not valid json")
        .await
        .expect("corrupt credential should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let error = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account)),
        )
        .await
        .expect_err("explicit corrupt account should remain a hard error");

    let message = format!("{error:#}");
    assert!(
        message.contains("Failed to read credentials from registry"),
        "explicit account error should preserve registry context: {message}"
    );
    assert!(
        message.contains("JSON parsing error") || message.contains("File corruption detected"),
        "explicit account error should expose the corrupt credential cause: {message}"
    );
}

#[tokio::test]
#[serial_test::serial(env, grok_credentials_env)]
async fn test_grok_managed_home_projection() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("grok-managed-home-projection");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    let _grok_home = EnvVarGuard::remove("GROK_HOME");
    let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
    let _legacy_xai_key = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");

    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Grok);
    let stored_credentials = serde_json::json!({
        "https://auth.x.ai::agent-harbor": {
            "key": "grok-oauth-stored-token",
            "auth_mode": "oidc",
            "refresh_token": "grok-oauth-refresh-token",
            "expires_at": "2099-01-01T00:00:00.000Z"
        }
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &stored_credentials,
        None,
        None,
    )
    .await
    .expect("stored Grok account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "grok",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Grok,
            &ResolvedCredentials::Account(Box::new(account)),
        )
        .await
        .expect("config builds and stored Grok credentials are projected");

    let env_map: std::collections::HashMap<String, String> =
        config.env_vars.iter().cloned().collect();
    assert!(
        !env_map.contains_key("XAI_API_KEY"),
        "OAuth/session Grok credentials should project through auth.json, not API-key env"
    );

    let projected_path = config.home_dir.join(".grok/auth.json");
    let projected_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&projected_path)
            .await
            .expect("projected Grok credentials should exist"),
    )
    .expect("projected Grok credentials should be valid JSON");
    assert_eq!(projected_credentials, stored_credentials);
    assert!(
        !config.home_dir.join(".credentials/grok.json").exists(),
        "Grok stored accounts must project to the native ~/.grok/auth.json path"
    );

    let marker_path = AgentStartArgs::agent_home_projection_marker_path(&config.home_dir);
    let marker: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&marker_path).await.expect("projection marker should exist"),
    )
    .expect("projection marker should be valid JSON");
    assert_eq!(
        marker.get("credential_path").and_then(serde_json::Value::as_str),
        Some(".grok/auth.json")
    );
}

#[tokio::test]
#[serial_test::serial(env, grok_credentials_env)]
async fn test_grok_api_key_managed_home_sets_xai_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("grok-api-key-managed-home-env");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    let _grok_home = EnvVarGuard::remove("GROK_HOME");
    let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
    let _legacy_xai_key = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");

    let account =
        ah_credentials::Account::new("api-key".to_string(), ah_credentials::AgentSoftware::Grok);
    let stored_credentials = serde_json::json!({
        "api_key": "xai-stored-grok-key"
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &stored_credentials,
        None,
        None,
    )
    .await
    .expect("stored Grok API-key account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "grok",
        "--account",
        "api-key",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Grok,
            &ResolvedCredentials::Account(Box::new(account)),
        )
        .await
        .expect("config builds and stored Grok API key is projected");

    let env_map: std::collections::HashMap<String, String> =
        config.env_vars.iter().cloned().collect();
    assert_eq!(
        env_map.get("XAI_API_KEY").map(String::as_str),
        Some("xai-stored-grok-key")
    );

    let projected_path = config.home_dir.join(".grok/auth.json");
    let projected_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&projected_path)
            .await
            .expect("projected Grok auth file should exist"),
    )
    .expect("projected Grok auth file should be valid JSON");
    assert_eq!(
        projected_credentials,
        serde_json::json!({}),
        "Grok API-key accounts launch via XAI_API_KEY; flat api_key auth.json is not native Grok syntax"
    );
}

/// Verifies remote VM/devcontainer launches serialize only scoped
/// credential material for the selected agent.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn remote_credentials_for_config_uses_agent_home_file_and_allowlisted_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-scoped-payload");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
    let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");

    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let auth_path = home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(auth_path.parent().unwrap())
        .await
        .expect("codex auth parent should be created");
    tokio::fs::write(
        &auth_path,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"secret-access-token"}}"#,
    )
    .await
    .expect("codex auth should be written");

    let config = AgentLaunchConfig::new(home.path())
        .api_key("sk-config-key")
        .env("UNRELATED_SECRET", "must-not-cross")
        .env("OPENAI_BASE_URL", "https://example.invalid/v1");

    let (files, env) = AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote credentials should build");

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, ".codex/auth.json");
    assert!(files[0].contents_utf8.contains("secret-access-token"));
    assert!(
        !format!("{:?}", files[0]).contains("secret-access-token"),
        "Debug output must redact credential contents"
    );

    assert!(
        env.iter()
            .any(|entry| entry.name == "OPENAI_API_KEY" && entry.value == "sk-config-key")
    );
    assert!(env.iter().any(|entry| {
        entry.name == "OPENAI_BASE_URL" && entry.value == "https://example.invalid/v1"
    }));
    assert!(
        env.iter().all(|entry| entry.name != "UNRELATED_SECRET"),
        "remote credential env must not include arbitrary launch env"
    );
    assert!(
        !format!("{:?}", env).contains("sk-config-key"),
        "Debug output must redact credential env values"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_skips_placeholder_codex_host_auth_file() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-placeholder-codex-auth");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_auth = host_home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(host_auth.parent().unwrap())
        .await
        .expect("host Codex auth parent should be created");
    tokio::fs::write(
        &host_auth,
        r#"{"auth_mode":"api_key","OPENAI_API_KEY":"test-api-key"}"#,
    )
    .await
    .expect("placeholder host Codex auth should be written");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);
    let (files, env) = AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote credentials should build");

    assert!(
        files.is_empty(),
        "placeholder-only Codex auth.json must not be sent to a remote executor"
    );
    assert!(
        !AgentStartArgs::remote_credential_env_has_agent_auth(AgentSoftware::Codex, &config, &env,),
        "test must prove the placeholder file is not masked by env auth"
    );
    let err = AgentStartArgs::ensure_remote_noninteractive_credentials(
        AgentSoftware::Codex,
        &config,
        &files,
        &env,
    )
    .expect_err("remote non-interactive Codex launch should fail before VM boot");
    assert!(
        err.to_string().contains("No usable scoped credentials"),
        "expected actionable preflight error, got {err:#}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_keeps_non_placeholder_codex_host_auth_file() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-real-codex-auth");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_auth = host_home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(host_auth.parent().unwrap())
        .await
        .expect("host Codex auth parent should be created");
    tokio::fs::write(
        &host_auth,
        r#"{"auth_mode":"api_key","OPENAI_API_KEY":"sk-live-testable-remote-key"}"#,
    )
    .await
    .expect("host Codex auth should be written");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);
    let (files, env) = AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote credentials should build");

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, ".codex/auth.json");
    assert!(files[0].contents_utf8.contains("sk-live-testable-remote-key"));
    AgentStartArgs::ensure_remote_noninteractive_credentials(
        AgentSoftware::Codex,
        &config,
        &files,
        &env,
    )
    .expect("non-placeholder Codex auth file should satisfy remote preflight");
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_keeps_codex_oauth_when_api_key_placeholder() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-codex-placeholder-plus-oauth");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_auth = host_home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(host_auth.parent().unwrap())
        .await
        .expect("host Codex auth parent should be created");
    tokio::fs::write(
        &host_auth,
        r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"test-api-key","tokens":{"access_token":"oauth-access-token"}}"#,
    )
    .await
    .expect("host Codex OAuth auth should be written");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);
    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
            .await
            .expect("OAuth material should satisfy remote credential preflight");

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, ".codex/auth.json");
    assert!(files[0].contents_utf8.contains("oauth-access-token"));
    assert!(
        !AgentStartArgs::remote_credential_env_has_agent_auth(AgentSoftware::Codex, &config, &env,),
        "test should prove the file, not env fallback, satisfies preflight"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_codex_rejects_a_host_only_api_key_file_path() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("remote-codex-host-api-key-file");
    let _failure_log = FailureLog(log.clone());
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let agent_home = tempfile::TempDir::new().expect("remote Codex home should be created");
    let host_key_dir = tempfile::TempDir::new().expect("host key directory should be created");
    let host_key_path = host_key_dir.path().join("openai.key");
    tokio::fs::write(&host_key_path, "sk-host-file-key")
        .await
        .expect("host API key file should be written");
    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(false)
        .interactive(false)
        .env("OPENAI_API_KEY_FILE", host_key_path.to_string_lossy());

    let (files, env) = AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote credential collection should classify the host path");
    assert!(files.is_empty());
    assert!(
        env.iter().all(|entry| entry.name != "OPENAI_API_KEY_FILE"),
        "the host path must never be serialized into the guest environment: {env:?}"
    );
    let error = AgentStartArgs::ensure_remote_noninteractive_credentials(
        AgentSoftware::Codex,
        &config,
        &files,
        &env,
    )
    .expect_err("a host-only API key path cannot satisfy remote preflight");
    assert!(error.to_string().contains("No usable scoped credentials"));
    append_test_log(
        &log,
        "host OPENAI_API_KEY_FILE was suppressed and remote preflight failed closed",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_drops_placeholder_env_when_file_is_usable() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-drop-placeholder-env-with-file");
    let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "test-api-key");
    let _codex_key = EnvVarGuard::set("CODEX_API_KEY", "test-api-key");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_auth = host_home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(host_auth.parent().unwrap())
        .await
        .expect("host Codex auth parent should be created");
    tokio::fs::write(
        &host_auth,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"usable-oauth-token"}}"#,
    )
    .await
    .expect("host Codex OAuth auth should be written");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);
    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
            .await
            .expect("usable file credentials should satisfy preflight");

    assert_eq!(files.len(), 1);
    assert!(files[0].contents_utf8.contains("usable-oauth-token"));
    assert!(
        env.iter()
            .all(|entry| entry.name != "OPENAI_API_KEY" && entry.name != "CODEX_API_KEY"),
        "placeholder Codex env must not override copied auth files in the remote payload: {env:?}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_rejects_codex_placeholder_env_without_custom_api() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-codex-placeholder-env");
    let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "test-api-key");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(false)
        .interactive(false);
    let err = AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
        .await
        .expect_err("placeholder Codex env must not satisfy real-provider remote preflight");

    assert!(
        err.to_string().contains("No usable scoped credentials"),
        "expected actionable preflight error, got {err:#}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_rejects_claude_placeholder_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-claude-placeholder-env");
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-api-key");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(false)
        .interactive(false);
    let err = AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Claude, &config)
        .await
        .expect_err("placeholder Claude env must not satisfy remote credential preflight");

    assert!(
        err.to_string().contains("No usable scoped credentials"),
        "expected actionable preflight error, got {err:#}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_rejects_gemini_placeholder_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-gemini-placeholder-env");
    let _gemini_key = EnvVarGuard::set("GEMINI_API_KEY", "ah-mock-api-key");
    let _google_key = EnvVarGuard::remove("GOOGLE_API_KEY");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(false)
        .interactive(false);
    let err = AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Gemini, &config)
        .await
        .expect_err("placeholder Gemini env must not satisfy remote credential preflight");

    assert!(
        err.to_string().contains("No usable scoped credentials"),
        "expected actionable preflight error, got {err:#}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_allows_codex_placeholder_for_custom_api() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-codex-placeholder-custom-api");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

    let config = AgentLaunchConfig::new(agent_home.path())
        .api_server("http://127.0.0.1:52795/v1")
        .api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY)
        .copy_credentials(false)
        .interactive(false);
    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
            .await
            .expect("custom LLM API placeholder should satisfy remote preflight");

    assert!(files.is_empty());
    assert!(env.iter().any(|entry| {
        entry.name == "OPENAI_API_KEY" && entry.value == CUSTOM_LLM_API_PLACEHOLDER_KEY
    }));
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_allows_qwen_custom_api_placeholder() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-qwen-placeholder-custom-api");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _qwen_key = EnvVarGuard::remove("QWEN_API_KEY");
    let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
    let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

    let config = AgentLaunchConfig::new(agent_home.path())
        .api_server("http://127.0.0.1:52795/v1")
        .api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY)
        .copy_credentials(false)
        .interactive(false);
    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Qwen, &config)
            .await
            .expect("custom LLM API placeholder should satisfy Qwen remote preflight");

    assert!(files.is_empty());
    assert!(env.iter().any(|entry| {
        entry.name == "OPENAI_API_KEY" && entry.value == CUSTOM_LLM_API_PLACEHOLDER_KEY
    }));
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_rejects_qwen_generic_placeholder_with_custom_api() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-qwen-generic-placeholder-custom-api");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _qwen_key = EnvVarGuard::remove("QWEN_API_KEY");
    let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
    let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

    let config = AgentLaunchConfig::new(agent_home.path())
        .api_server("http://127.0.0.1:52795/v1")
        .api_key("test-api-key")
        .copy_credentials(false)
        .interactive(false);
    let err = AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Qwen, &config)
        .await
        .expect_err("generic placeholder must not satisfy Qwen remote preflight with custom API");

    assert!(
        err.to_string().contains("No usable scoped credentials"),
        "expected actionable preflight error, got {err:#}"
    );
}

async fn write_placeholder_codex_auth(home: &Path) -> PathBuf {
    let auth = home.join(".codex/auth.json");
    tokio::fs::create_dir_all(auth.parent().unwrap())
        .await
        .expect("host Codex auth parent should be created");
    tokio::fs::write(
        &auth,
        r#"{"auth_mode":"api_key","OPENAI_API_KEY":"test-api-key"}"#,
    )
    .await
    .expect("placeholder host Codex auth should be written");
    auth
}

async fn write_projected_claude_credentials(home: &Path, credentials: serde_json::Value) {
    let credential_path = home.join(".claude/.credentials.json");
    tokio::fs::create_dir_all(credential_path.parent().unwrap())
        .await
        .expect("Claude credential parent should be created");
    tokio::fs::write(credential_path, credentials.to_string())
        .await
        .expect("Claude credentials should be written");
}

async fn write_projected_claude_oauth(home: &Path, access_token: &str, expires_at: u64) {
    write_projected_claude_credentials(
        home,
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": access_token,
                "refreshToken": "test-refresh-token",
                "expiresAt": expires_at,
                "scopes": ["user:inference"],
                "subscriptionType": null
            }
        }),
    )
    .await;
}

async fn write_projected_claude_access_only(home: &Path, access_token: &str, expires_at: u64) {
    write_projected_claude_credentials(
        home,
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": access_token,
                "expiresAt": expires_at
            }
        }),
    )
    .await;
}

async fn write_minimal_refreshable_claude_oauth(home: &Path, expires_at: Option<u64>) {
    let mut oauth = serde_json::json!({
        "accessToken": "minimal-access-token",
        "refreshToken": "minimal-refresh-token"
    });
    if let Some(expires_at) = expires_at {
        oauth["expiresAt"] = serde_json::json!(expires_at);
    }
    write_projected_claude_credentials(home, serde_json::json!({ "claudeAiOauth": oauth })).await;
}

fn selected_projected_claude_config(home: &Path) -> AgentLaunchConfig {
    AgentLaunchConfig::new(home).copy_credentials(false).interactive(false).env(
        CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV,
        home.join(".claude/.credentials.json").to_string_lossy(),
    )
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn managed_proxy_claude_key_suppresses_ambient_aliases_in_remote_payload() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("managed-proxy-claude-remote-credential-precedence");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key");
    let _anthropic_auth = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "ambient-auth-token");
    let _claude_oauth = EnvVarGuard::set("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token");
    let _anthropic_file = EnvVarGuard::set("ANTHROPIC_API_KEY_FILE", "/host-only/anthropic-key");
    let fallback_home = tempfile::TempDir::new().expect("fallback home should be created");
    let selected_home = tempfile::TempDir::new().expect("selected home should be created");
    write_projected_claude_oauth(
        selected_home.path(),
        "selected-provider-token",
        4_102_444_800_000,
    )
    .await;

    let proxy_url = "http://managed-proxy.invalid";
    let session_key = "proxy-session-key";
    let cases = [
        (
            "managed proxy with environment fallback",
            AgentLaunchConfig::new(fallback_home.path())
                .copy_credentials(false)
                .interactive(false)
                .api_server(proxy_url)
                .api_key(session_key),
            0,
            Some(proxy_url),
        ),
        (
            "managed proxy with selected account",
            selected_projected_claude_config(selected_home.path())
                .api_server(proxy_url)
                .api_key(session_key),
            1,
            Some(proxy_url),
        ),
        (
            "direct configured API key",
            AgentLaunchConfig::new(fallback_home.path())
                .copy_credentials(false)
                .interactive(false)
                .api_key(session_key),
            0,
            None,
        ),
    ];

    for (case, config, expected_file_count, expected_base_url) in cases {
        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Claude, &config)
                .await
                .expect("configured proxy credential should satisfy remote preflight");
        assert_eq!(files.len(), expected_file_count, "{case}");
        if case == "managed proxy with selected account" {
            assert!(files[0].contents_utf8.contains("selected-provider-token"));
        }

        let env_by_name: HashMap<&str, &str> =
            env.iter().map(|entry| (entry.name.as_str(), entry.value.as_str())).collect();
        let mut expected_env = HashMap::from([("ANTHROPIC_API_KEY", session_key)]);
        if let Some(base_url) = expected_base_url {
            expected_env.insert("ANTHROPIC_BASE_URL", base_url);
        }
        assert_eq!(
            env_by_name, expected_env,
            "{case}: a proxy-issued configured key must be the guest's only Claude credential"
        );
        assert!(env.iter().all(|entry| {
            entry.name == "ANTHROPIC_API_KEY"
                || !ah_agents::llm_credentials::is_credential_alias(
                    AgentSoftware::Claude.cli_arg(),
                    &entry.name,
                )
        }));
        append_test_log(
            &log,
            &format!("{case}: only proxy session credential emitted"),
        );
    }
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_claude_environment_fallback_preserves_transportable_aliases_exactly() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("remote-claude-environment-fallback-aliases");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key");
    let _anthropic_auth = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "ambient-auth-token");
    let _claude_oauth = EnvVarGuard::set("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token");
    let _anthropic_file = EnvVarGuard::set("ANTHROPIC_API_KEY_FILE", "/host-only/anthropic-key");
    let home = tempfile::TempDir::new().expect("fallback home should be created");
    let config = AgentLaunchConfig::new(home.path())
        .copy_credentials(false)
        .interactive(false)
        .env("ANTHROPIC_AUTH_TOKEN", "stale-launch-auth-token")
        .env("ANTHROPIC_AUTH_TOKEN", "effective-launch-auth-token");

    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Claude, &config)
            .await
            .expect("ambient Claude credentials should satisfy remote preflight");
    assert!(files.is_empty());
    let env_by_name: HashMap<&str, &str> =
        env.iter().map(|entry| (entry.name.as_str(), entry.value.as_str())).collect();
    assert_eq!(
        env_by_name,
        HashMap::from([
            ("ANTHROPIC_API_KEY", "ambient-api-key"),
            ("ANTHROPIC_AUTH_TOKEN", "effective-launch-auth-token"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token"),
        ]),
        "environment fallback must preserve aliases and launch-local last-value-wins semantics"
    );
    assert!(
        !env_by_name.contains_key("ANTHROPIC_API_KEY_FILE"),
        "a host-only file path must not be presented as a guest credential path"
    );

    let placeholder_config = AgentLaunchConfig::new(home.path())
        .copy_credentials(false)
        .interactive(false)
        .api_server("http://custom-endpoint.invalid")
        .placeholder_api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY);
    let (_, placeholder_env) = AgentStartArgs::checked_remote_credentials_for_config(
        AgentSoftware::Claude,
        &placeholder_config,
    )
    .await
    .expect("a startup placeholder must defer to transportable ambient credentials");
    let placeholder_env_by_name: HashMap<&str, &str> = placeholder_env
        .iter()
        .map(|entry| (entry.name.as_str(), entry.value.as_str()))
        .collect();
    assert_eq!(
        placeholder_env_by_name,
        HashMap::from([
            ("ANTHROPIC_API_KEY", "ambient-api-key"),
            ("ANTHROPIC_AUTH_TOKEN", "ambient-auth-token"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token"),
            ("ANTHROPIC_BASE_URL", "http://custom-endpoint.invalid"),
        ]),
        "a placeholder must not occupy the primary alias before environment fallback runs"
    );

    {
        let _without_api_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
        let _without_auth_token = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let _without_setup_token = EnvVarGuard::remove("CLAUDE_CODE_OAUTH_TOKEN");
        let file_only = AgentLaunchConfig::new(home.path())
            .copy_credentials(false)
            .interactive(false)
            .env("ANTHROPIC_API_KEY_FILE", "/host-only/anthropic-key");
        let error = AgentStartArgs::checked_remote_credentials_for_config(
            AgentSoftware::Claude,
            &file_only,
        )
        .await
        .expect_err("a host-only Claude key-file path cannot authenticate the guest");
        assert!(error.to_string().contains("No usable scoped credentials"));
    }
    append_test_log(
        &log,
        "API key, auth token, and setup token preserved under their original aliases for inherit and placeholder launches",
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn configured_remote_copilot_identity_preserves_the_provider_credential_role() {
    let log = create_test_log("remote-copilot-independent-credential-roles");
    let _failure_log = FailureLog(log.clone());
    let home = tempfile::TempDir::new().expect("remote Copilot home should be created");
    let config = AgentLaunchConfig::new(home.path())
        .copy_credentials(false)
        .interactive(false)
        .api_key("configured-github-identity")
        .env("GH_TOKEN", "ambient-gh-token")
        .env("GITHUB_TOKEN", "ambient-github-token")
        .env("COPILOT_GITHUB_TOKEN", "ambient-copilot-github-token")
        .env("GITHUB_COPILOT_TOKEN", "ambient-legacy-copilot-token")
        .env("COPILOT_PROVIDER_API_KEY", "ambient-provider-key");

    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Copilot, &config)
            .await
            .expect("configured Copilot identity should satisfy remote preflight");
    assert!(files.is_empty());
    let env_by_name: HashMap<&str, &str> =
        env.iter().map(|entry| (entry.name.as_str(), entry.value.as_str())).collect();
    assert_eq!(
        env_by_name,
        HashMap::from([
            ("GITHUB_TOKEN", "configured-github-identity"),
            ("COPILOT_PROVIDER_API_KEY", "ambient-provider-key"),
        ]),
        "configured identity aliases must be suppressed without suppressing Copilot's independent BYOK role"
    );
    append_test_log(
        &log,
        "configured GitHub identity suppressed only its own aliases and preserved BYOK",
    );
}

#[test]
#[serial_test::parallel(env)]
fn configured_remote_credentials_are_suppressed_by_role_for_every_supported_agent() {
    struct Case {
        agent: AgentSoftware,
        primary: &'static str,
        expected_ambient: &'static [&'static str],
    }

    let log = create_test_log("remote-configured-credential-role-boundaries");
    let _failure_log = FailureLog(log.clone());
    let home = tempfile::TempDir::new().expect("remote agent home should be created");
    let cases = [
        Case {
            agent: AgentSoftware::Claude,
            primary: "ANTHROPIC_API_KEY",
            expected_ambient: &["ANTHROPIC_BASE_URL"],
        },
        Case {
            agent: AgentSoftware::Codex,
            primary: "OPENAI_API_KEY",
            expected_ambient: &["OPENAI_BASE_URL", "OPENAI_API_BASE"],
        },
        Case {
            agent: AgentSoftware::Gemini,
            primary: "GEMINI_API_KEY",
            expected_ambient: &[],
        },
        Case {
            agent: AgentSoftware::Qwen,
            primary: "OPENAI_API_KEY",
            expected_ambient: &["QWEN_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE"],
        },
        Case {
            agent: AgentSoftware::Goose,
            primary: "OPENAI_API_KEY",
            expected_ambient: &[
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
                "OPENAI_HOST",
                "OPENAI_BASE_URL",
            ],
        },
        Case {
            agent: AgentSoftware::Opencode,
            primary: "OPENAI_API_KEY",
            expected_ambient: &["GOOGLE_API_KEY", "GEMINI_API_KEY", "OPENAI_BASE_URL"],
        },
        Case {
            agent: AgentSoftware::Grok,
            primary: "XAI_API_KEY",
            expected_ambient: &[
                "GROK_CLI_CHAT_PROXY_BASE_URL",
                "GROK_API_BASE_URL",
                "GROK_MODELS_BASE_URL",
            ],
        },
        Case {
            agent: AgentSoftware::Copilot,
            primary: "GITHUB_TOKEN",
            expected_ambient: &["COPILOT_PROVIDER_API_KEY"],
        },
        Case {
            agent: AgentSoftware::CursorCli,
            primary: "CURSOR_API_KEY",
            expected_ambient: &[],
        },
        Case {
            agent: AgentSoftware::Cursor,
            primary: "CURSOR_API_KEY",
            expected_ambient: &[],
        },
    ];

    for case in cases {
        let mut config = AgentLaunchConfig::new(home.path())
            .copy_credentials(false)
            .interactive(false)
            .api_key("configured-credential");
        for name in AgentStartArgs::credential_env_allowlist(case.agent) {
            config.env_vars.push(((*name).to_string(), format!("ambient-{name}")));
        }

        let env = AgentStartArgs::remote_credential_env_for_config(case.agent, &config);
        let env_by_name: HashMap<String, String> =
            env.into_iter().map(|entry| (entry.name, entry.value)).collect();
        let mut expected = HashMap::from([(
            case.primary.to_string(),
            "configured-credential".to_string(),
        )]);
        for name in case.expected_ambient {
            expected.insert((*name).to_string(), format!("ambient-{name}"));
        }
        assert_eq!(
            env_by_name,
            expected,
            "{} remote credentials crossed a central role boundary",
            case.agent.cli_arg()
        );
    }
    append_test_log(
        &log,
        "configured credentials suppressed only central same-role aliases for ten remote agent paths",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn host_only_claude_key_file_does_not_bypass_selected_account_preflight() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("selected-claude-host-key-file-preflight");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth =
        EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "ambient-auth-that-must-not-win");
    let _claude_oauth = EnvVarGuard::set(
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ambient-setup-token-that-must-not-win",
    );
    let _anthropic_file = EnvVarGuard::remove("ANTHROPIC_API_KEY_FILE");
    let home = tempfile::TempDir::new().expect("selected Claude home should be created");
    write_projected_claude_oauth(home.path(), "stale-selected-token", 1_000_000_000_000).await;
    let config = selected_projected_claude_config(home.path()).env(
        "ANTHROPIC_API_KEY_FILE",
        "/host-only/selected-anthropic-key",
    );

    let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &config,
        |path| async move {
            let refreshed = serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "refreshed-selected-token",
                    "refreshToken": "refreshed-selected-refresh-token",
                    "expiresAt": 4_102_444_800_000_u64
                }
            });
            tokio::fs::write(path, refreshed.to_string())
                .await
                .map_err(|error| error.to_string())?;
            Ok(true)
        },
        || async { Ok("starting-point") },
    )
    .await
    .expect("the selected account should refresh despite the unusable host key-file path");

    assert_eq!(next, "starting-point");
    assert_eq!(files.len(), 1);
    assert!(files[0].contents_utf8.contains("refreshed-selected-token"));
    assert!(!files[0].contents_utf8.contains("stale-selected-token"));
    assert!(env.iter().all(|entry| {
        !ah_agents::llm_credentials::is_credential_alias(
            AgentSoftware::Claude.cli_arg(),
            &entry.name,
        )
    }));
    append_test_log(
        &log,
        "host key-file path was rejected as remote auth; selected account refreshed and remained authoritative",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn selected_claude_oauth_refresh_precedes_starting_point_and_updates_payload() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::Mutex;

    let log = create_test_log("selected-claude-refresh-before-starting-point");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    write_projected_claude_oauth(home.path(), "stale-access-token", 1_000_000_000_000).await;
    let config = selected_projected_claude_config(home.path());
    let expected_path = home.path().join(".claude/.credentials.json");
    let events = Arc::new(Mutex::new(Vec::new()));
    let refresh_events = Arc::clone(&events);
    let next_events = Arc::clone(&events);
    let refresh_home = home.path().to_path_buf();

    let ((files, env), selected_starting_point) = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &config,
        move |path| async move {
            assert_eq!(
                path, expected_path,
                "refresh must target the projected credential"
            );
            refresh_events.lock().unwrap().push("refresh");
            write_projected_claude_oauth(&refresh_home, "fresh-access-token", 4_102_444_800_000)
                .await;
            Ok(true)
        },
        move || async move {
            next_events.lock().unwrap().push("starting-point");
            Ok("selected-starting-point")
        },
    )
    .await
    .expect("remote launch preparation should succeed");

    assert_eq!(selected_starting_point, "selected-starting-point");
    assert_eq!(*events.lock().unwrap(), ["refresh", "starting-point"]);
    assert_eq!(
        files.len(),
        1,
        "the refreshed projected credential must be collected"
    );
    assert!(files[0].contents_utf8.contains("fresh-access-token"));
    assert!(
        !files[0].contents_utf8.contains("stale-access-token"),
        "credential payload must be re-read after refresh"
    );
    assert!(
        env.iter().all(|entry| {
            !ah_agents::llm_credentials::is_credential_alias(
                AgentSoftware::Claude.cli_arg(),
                &entry.name,
            )
        }),
        "the selected projected OAuth account must exclude ambient Claude auth: {env:?}"
    );
    append_test_log(&log, "refresh, payload re-read, starting-point");
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_claude_oauth_refresh_failure_is_redacted_and_blocks_starting_point() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::Mutex;

    let log = create_test_log("remote-claude-refresh-failure");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    write_projected_claude_oauth(home.path(), "stale-access-token", 1_000_000_000_000).await;
    let config = selected_projected_claude_config(home.path());
    let events = Arc::new(Mutex::new(Vec::new()));
    let refresh_events = Arc::clone(&events);
    let next_events = Arc::clone(&events);

    let error = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &config,
        move |_| async move {
            refresh_events.lock().unwrap().push("refresh");
            Err("provider body with stale-access-token at /private/credential/path".to_string())
        },
        move || async move {
            next_events.lock().unwrap().push("starting-point");
            Ok(())
        },
    )
    .await
    .expect_err("refresh failure must stop remote launch preparation");

    let message = format!("{error:#}");
    assert_eq!(message, CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!message.contains("stale-access-token"));
    assert!(!message.contains("/private/credential/path"));
    assert!(!message.contains("provider body"));
    assert_eq!(*events.lock().unwrap(), ["refresh"]);
    append_test_log(&log, "refresh failure redacted; starting-point blocked");
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn environment_fallback_claude_file_retains_ambient_auth_precedence() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::atomic::{AtomicUsize, Ordering};

    let log = create_test_log("environment-fallback-claude-precedence");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-remain");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.non_interactive = true;
    let config = args
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("environment fallback config should build through production");
    assert!(config.copy_credentials);
    assert_eq!(
        AgentStartArgs::selected_projected_claude_credential_path(&config),
        None,
        "environment fallback must not carry the selected-account projection signal"
    );
    write_projected_claude_oauth(&config.home_dir, "stale-access-token", 1_000_000_000_000).await;
    let calls = AtomicUsize::new(0);

    let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &config,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
        || async { Ok("starting-point") },
    )
    .await
    .expect("environment fallback should retain existing credential behavior");

    assert_eq!(next, "starting-point");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(files.len(), 1);
    assert!(env.iter().any(|entry| {
        entry.name == "ANTHROPIC_API_KEY" && entry.value == "ambient-api-key-that-must-remain"
    }));
    append_test_log(
        &log,
        "environment fallback did not trigger selected-account preflight",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn selected_claude_projection_is_authoritative_over_ambient_auth() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let log = create_test_log("selected-claude-projection-precedence");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth = EnvVarGuard::set(
        "ANTHROPIC_AUTH_TOKEN",
        "ambient-auth-token-that-must-not-win",
    );
    let _claude_oauth = EnvVarGuard::set(
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ambient-setup-token-that-must-not-win",
    );
    let _anthropic_file = EnvVarGuard::set(
        "ANTHROPIC_API_KEY_FILE",
        "/host-only/selected-account-conflict",
    );
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let calls = AtomicUsize::new(0);

    write_projected_claude_credentials(
        home.path(),
        serde_json::json!({"api_key": "selected-account-api-key"}),
    )
    .await;
    let config = selected_projected_claude_config(home.path());
    let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &config,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err("OAuth refresh must not run for an API-key projection".to_string()) }
        },
        || async { Ok("starting-point") },
    )
    .await
    .expect("selected API-key projection should remain authoritative");

    assert_eq!(next, "starting-point");
    assert_eq!(files.len(), 1);
    assert!(files[0].contents_utf8.contains("selected-account-api-key"));
    assert!(env.iter().all(|entry| {
        !ah_agents::llm_credentials::is_credential_alias(
            AgentSoftware::Claude.cli_arg(),
            &entry.name,
        )
    }));

    // Credentials-Management.md, "Credential Precedence for Proxied Agent
    // Sessions": a resolved account is tier 1 and ambient exports are tier
    // 2. An invalid tier-1 payload must not silently fall through to tier 2.
    write_projected_claude_credentials(
        home.path(),
        serde_json::json!({"unsupported": "selected-account-secret"}),
    )
    .await;
    let next_phase_called = AtomicBool::new(false);
    let error = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &config,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
        || {
            next_phase_called.store(true, Ordering::SeqCst);
            async { Ok(()) }
        },
    )
    .await
    .expect_err("unsupported selected projection must fail before provisioning");

    assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!format!("{error:#}").contains("selected-account-secret"));
    assert!(!next_phase_called.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    append_test_log(
        &log,
        "selected API key excluded ambient auth; unsupported projection failed redacted",
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn managed_proxy_local_selected_claude_refreshes_before_provider_capture() {
    use std::sync::Mutex;

    let log = create_test_log("managed-proxy-local-selected-claude-refresh-order");
    let _failure_log = FailureLog(log.clone());
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    write_projected_claude_oauth(home.path(), "stale-local-proxy-token", 1_000_000_000_000).await;
    // The managed proxy URL replaces the pending custom API, and this key
    // becomes the proxy session credential. Neither that provenance nor an
    // interactive agent can repair stale provider headers after capture.
    let config = selected_projected_claude_config(home.path())
        .interactive(true)
        .api_server("https://custom-api-that-managed-proxy-replaces.invalid")
        .api_key("proxy-session-key");
    let expected_path = home.path().join(".claude/.credentials.json");
    let events = Arc::new(Mutex::new(Vec::new()));
    let refresh_events = Arc::clone(&events);
    let capture_events = Arc::clone(&events);
    let refresh_home = home.path().to_path_buf();
    let capture_path = expected_path.clone();

    let captured_token = AgentStartArgs::prepare_proxy_session_for_launch_with(
        AgentSoftware::Claude,
        &config,
        move |path| async move {
            assert_eq!(path, expected_path);
            refresh_events.lock().unwrap().push("refresh");
            write_projected_claude_oauth(
                &refresh_home,
                "fresh-local-proxy-token",
                4_102_444_800_000,
            )
            .await;
            Ok(true)
        },
        move || async move {
            capture_events.lock().unwrap().push("proxy-capture");
            let credentials: serde_json::Value = serde_json::from_slice(
                &tokio::fs::read(capture_path)
                    .await
                    .context("refreshed projection should be re-readable")?,
            )
            .context("refreshed projection should remain valid JSON")?;
            ah_credentials::provider_headers::json_string_at(
                &credentials,
                &["claudeAiOauth", "accessToken"],
            )
            .context("captured projection should contain an access token")
        },
    )
    .await
    .expect("local managed-proxy capture should follow selected OAuth refresh");

    assert_eq!(captured_token, "fresh-local-proxy-token");
    assert_eq!(*events.lock().unwrap(), ["refresh", "proxy-capture"]);
    append_test_log(
        &log,
        "managed proxy refreshed before provider capture despite direct-launch bypass fields",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn proxied_vm_selected_claude_refreshes_before_proxy_capture_and_starting_point() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::Mutex;

    let log = create_test_log("proxied-vm-selected-claude-refresh-order");
    let _failure_log = FailureLog(log.clone());
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let credential_storage = ah_home.path().join("credentials");
    let _storage_override =
        EnvVarGuard::set_path(CREDENTIALS_STORAGE_OVERRIDE_ENV, &credential_storage);
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");

    let account = ah_credentials::Account::new("proxy-refresh".to_string(), AgentSoftware::Claude);
    let credentials_config = ah_credentials::CredentialsConfig::default();
    let mut registry = ah_credentials::types::AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&credentials_config, &registry)
        .await
        .expect("selected account registry should be written");
    let stale_credentials = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "stale-proxy-access-token",
            "refreshToken": "proxy-refresh-token",
            "expiresAt": 1_000_000_000_000_u64,
            "scopes": ["user:inference"]
        }
    });
    ah_credentials::storage::write_account_credentials(
        &credentials_config,
        &account,
        &stale_credentials,
        None,
        None,
    )
    .await
    .expect("selected account credentials should be written");

    // The tail of this test asserts on the VM starting-point failure, which
    // is only reachable through a runtime the legacy image resolver
    // supports. Hard-coding QEMU made the assertion unreachable on macOS
    // (see `legacy_starting_point_vm_orchestrator`).
    let Some((vm_orchestrator, vm_guest_os)) = legacy_starting_point_vm_orchestrator() else {
        ci_skip_tracker::skip_void!(
            "no VM runtime on this platform supports legacy image-backed \
             starting points, so the post-proxy-capture starting-point \
             lookup this test asserts on is unreachable here. Runs \
             unskipped on Linux (QEMU) and macOS (Tart with a Linux guest)."
        );
    };
    let mut args = vm_orch_test_args("vm", vm_orchestrator, vm_guest_os);
    args.non_interactive = true;
    args.llm_api_proxy_url = Some("http://managed-proxy.invalid".to_string());
    args.llm_api_key = Some("proxy-session-key".to_string());
    let resolved = ResolvedCredentials::Account(Box::new(account));
    let config = args
        .build_agent_config(AgentSoftware::Claude, &resolved)
        .await
        .expect("production selected-account config should build");
    assert_eq!(config.api_key.as_deref(), Some("proxy-session-key"));
    let projected_path = AgentStartArgs::selected_projected_claude_credential_path(&config)
        .expect("production config must mark the selected Claude projection");

    let events = Arc::new(Mutex::new(Vec::new()));
    let refresh_events = Arc::clone(&events);
    let capture_events = Arc::clone(&events);
    let refresh_home = config.home_dir.clone();
    let capture_args = args.clone();
    let capture_resolved = resolved.clone();
    let claude = ah_agents::claude();
    let materials = AgentStartArgs::prepare_proxy_session_for_launch_with(
        AgentSoftware::Claude,
        &config,
        move |path| async move {
            assert_eq!(path, projected_path);
            refresh_events.lock().unwrap().push("refresh");
            write_projected_claude_oauth(
                &refresh_home,
                "fresh-proxy-access-token",
                4_102_444_800_000,
            )
            .await;
            Ok(true)
        },
        move || async move {
            capture_events.lock().unwrap().push("proxy-capture");
            capture_args
                .proxy_credential_materials(&claude, AgentSoftware::Claude, &capture_resolved, None)
                .await
        },
    )
    .await
    .expect("managed proxy should capture refreshed selected credentials");

    assert_eq!(
        materials.credential_info.token, "fresh-proxy-access-token",
        "proxy provider material must be re-read after refresh"
    );
    assert_eq!(*events.lock().unwrap(), ["refresh", "proxy-capture"]);

    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-proxied-starting-point"),
    ));
    let proxy_config =
        config.api_server("http://managed-proxy.invalid").api_key("proxy-session-key");
    let error = args
        .run_in_vm(proxy_config, AgentSoftware::Claude, false, None)
        .await
        .expect_err("VM path should reach starting-point resolution after proxy capture");
    let rendered = format!("{error:#}");
    // What this test pins is the ORDER: `run_in_vm` must refresh the
    // selected account and capture proxy material BEFORE it touches
    // starting points, so the proxy never sees a stale token. The failure
    // it observes at the starting-point step is therefore the marker, and
    // *which* refusal that step emits is not a property of this test — it
    // is `supports_legacy_linux_vm_starting_points`, whose runtime scope
    // (QEMU on Linux, explicit Tart-Linux on macOS, nothing anywhere else)
    // is pinned by
    // `legacy_vm_starting_point_build_on_miss_is_scoped_to_linux_local_backends`.
    // Asserting the Linux-only spelling unconditionally made this test red
    // on every other host for a reason that had nothing to do with credential
    // ordering, so key the expectation off the same predicate the production
    // code branches on.
    if super::supports_legacy_linux_vm_starting_points(&args.vm_orchestrator, &args.vm_guest_os) {
        assert!(
            rendered.contains("missing-proxied-starting-point"),
            "expected the production VM starting-point lookup to fail on the requested \
             id after proxy capture, got {rendered}"
        );
    } else {
        // Off the legacy image-backed runtimes the same step must refuse an
        // explicit `--starting-point` outright rather than silently ignoring
        // it and booting a default image — the fail-closed half of the same
        // contract. Assert the refusal names the requested mode AND points at
        // the supported runtimes, so a regression that degrades this into a
        // generic error (or a silent `Ok(None)`) still fails here.
        assert!(
            rendered.contains("does not support legacy image-backed starting points"),
            "off QEMU-on-Linux / Tart-Linux-on-macOS the VM starting-point step must \
             refuse an explicit --starting-point, got {rendered}"
        );
        assert!(
            rendered.contains("REST task-launch path"),
            "the refusal must name the supported alternative, got {rendered}"
        );
    }
    events.lock().unwrap().push("starting-point");
    assert_eq!(
        *events.lock().unwrap(),
        ["refresh", "proxy-capture", "starting-point"]
    );
    append_test_log(
        &log,
        "selected OAuth refreshed, proxy captured fresh token, VM reached starting-point lookup",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn proxied_vm_run_rejects_expired_access_only_claude_before_proxy_request() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let log = create_test_log("proxied-vm-expired-access-only-before-proxy");
    let _failure_log = FailureLog(log.clone());
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let credential_storage = ah_home.path().join("credentials");
    let _storage_override =
        EnvVarGuard::set_path(CREDENTIALS_STORAGE_OVERRIDE_ENV, &credential_storage);
    // run() prepends current_exe() to PATH before credential preflight.
    // Preserve the exact OsString so the test cannot leak that mutation.
    let _path = EnvVarGuard::preserve("PATH");

    let account = ah_credentials::Account::new("proxy-expired".to_string(), AgentSoftware::Claude);
    let credentials_config = ah_credentials::CredentialsConfig::default();
    let mut registry = ah_credentials::types::AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&credentials_config, &registry)
        .await
        .expect("selected account registry should be written");
    ah_credentials::storage::write_account_credentials(
        &credentials_config,
        &account,
        &serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "expired-access-only-token",
                "expiresAt": 1_000_000_000_000_u64
            }
        }),
        None,
        None,
    )
    .await
    .expect("expired access-only account credentials should be written");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock prepare-session listener should bind");
    let proxy_url = format!(
        "http://{}",
        listener.local_addr().expect("mock listener address should resolve")
    );
    let request_count = Arc::new(AtomicUsize::new(0));
    let server_request_count = Arc::clone(&request_count);
    let server = tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        server_request_count.fetch_add(1, Ordering::SeqCst);
        let mut request = vec![0_u8; 16 * 1024];
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut request))
            .await;
        let body = r#"{"session_id":"unexpected-proxy-session"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes()).await;
    });

    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.account = Some(account.name);
    args.non_interactive = true;
    args.llm_api_proxy_url = Some(proxy_url);
    args.llm_api_key = Some("proxy-session-key".to_string());
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-proxied-starting-point"),
    ));

    let error = args
        .run()
        .await
        .expect_err("expired selected OAuth must stop the production proxied VM launch");
    server.abort();
    let _ = server.await;

    assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!format!("{error:#}").contains("expired-access-only-token"));
    assert!(!format!("{error:#}").contains("missing-proxied-starting-point"));
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        0,
        "prepare-session must not be contacted before selected OAuth preflight succeeds"
    );
    append_test_log(
        &log,
        "run rejected selected expired access-only OAuth before proxy request or starting point",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn selected_minimal_claude_oauth_skips_unnecessary_typed_refresh() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::atomic::{AtomicUsize, Ordering};

    let log = create_test_log("selected-minimal-claude-skips-refresh");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let calls = AtomicUsize::new(0);

    for expires_at in [Some(4_102_444_800_000), None] {
        write_minimal_refreshable_claude_oauth(home.path(), expires_at).await;
        let config = selected_projected_claude_config(home.path());
        let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err("typed refresh must not run".to_string()) }
            },
            || async { Ok("starting-point") },
        )
        .await
        .expect("minimal selected OAuth should remain usable without typed refresh");

        assert_eq!(next, "starting-point");
        assert_eq!(files.len(), 1);
        assert!(files[0].contents_utf8.contains("minimal-access-token"));
        assert!(env.iter().all(|entry| {
            !ah_agents::llm_credentials::is_credential_alias(
                AgentSoftware::Claude.cli_arg(),
                &entry.name,
            )
        }));
    }

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    append_test_log(
        &log,
        "future and no-expiry minimal OAuth skipped typed refresh and ambient auth",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn selected_claude_oauth_preserves_explicit_launch_auth_and_access_only_tokens() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let log = create_test_log("selected-claude-explicit-and-access-only");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    write_projected_claude_oauth(home.path(), "stale-access-token", 1_000_000_000_000).await;
    let calls = AtomicUsize::new(0);

    let interactive = selected_projected_claude_config(home.path()).interactive(true);
    AgentStartArgs::refresh_projected_claude_oauth_with(
        AgentSoftware::Claude,
        &interactive,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
    )
    .await
    .expect("interactive launch should retain login-capable refresh bypass");

    let custom_api = selected_projected_claude_config(home.path())
        .api_server("https://llm.example.invalid")
        .api_key("custom-api-key");
    AgentStartArgs::refresh_projected_claude_oauth_with(AgentSoftware::Claude, &custom_api, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        async { Ok(false) }
    })
    .await
    .expect("custom LLM launch should bypass provider OAuth refresh");

    let api_key = selected_projected_claude_config(home.path()).api_key("anthropic-api-key");
    AgentStartArgs::refresh_projected_claude_oauth_with(AgentSoftware::Claude, &api_key, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        async { Ok(false) }
    })
    .await
    .expect("API-key launch should bypass OAuth refresh");

    let configured_placeholder_value =
        selected_projected_claude_config(home.path()).api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY);
    assert!(!configured_placeholder_value.api_key_is_placeholder);
    AgentStartArgs::refresh_projected_claude_oauth_with(
        AgentSoftware::Claude,
        &configured_placeholder_value,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
    )
    .await
    .expect("an explicitly configured key must retain its provenance-based refresh bypass");

    let auth_token = selected_projected_claude_config(home.path())
        .env("ANTHROPIC_AUTH_TOKEN", "explicit-auth-token");
    AgentStartArgs::refresh_projected_claude_oauth_with(AgentSoftware::Claude, &auth_token, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        async { Ok(false) }
    })
    .await
    .expect("explicit launch auth token should bypass OAuth refresh");

    write_projected_claude_access_only(home.path(), "future-access-token", 4_102_444_800_000).await;
    let access_only = selected_projected_claude_config(home.path());
    let ((files, env), access_only_next_phase) = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &access_only,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
        || async { Ok("access-only-starting-point") },
    )
    .await
    .expect("future access-only OAuth should remain usable without refresh parsing");
    assert_eq!(access_only_next_phase, "access-only-starting-point");
    assert_eq!(files.len(), 1);
    assert!(
        env.iter().all(|entry| {
            !ah_agents::llm_credentials::is_credential_alias(
                AgentSoftware::Claude.cli_arg(),
                &entry.name,
            )
        }),
        "selected access-only OAuth must exclude ambient Claude auth: {env:?}"
    );

    let refresh_boundary_ms = u64::try_from(
        chrono::Utc::now()
            .timestamp()
            .saturating_add(ah_credentials::claude::CLAUDE_OAUTH_REFRESH_BUFFER_SECS),
    )
    .expect("current epoch should be positive")
    .saturating_mul(1_000);
    write_projected_claude_access_only(
        home.path(),
        "near-expiry-access-token",
        refresh_boundary_ms,
    )
    .await;
    let near_expiry_access_only = selected_projected_claude_config(home.path());
    let next_phase_called = AtomicBool::new(false);
    let error = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &near_expiry_access_only,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
        || {
            next_phase_called.store(true, Ordering::SeqCst);
            async { Ok(()) }
        },
    )
    .await
    .expect_err("near-expiry selected OAuth without refresh token must fail preflight");
    assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!next_phase_called.load(Ordering::SeqCst));

    write_projected_claude_credentials(
        home.path(),
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "malformed-expiry-access-token",
                "refreshToken": "malformed-expiry-refresh-token",
                "expiresAt": "not-a-timestamp"
            }
        }),
    )
    .await;
    let malformed_expiry = selected_projected_claude_config(home.path());
    let malformed_next_phase_called = AtomicBool::new(false);
    let error = AgentStartArgs::prepare_remote_launch_with(
        AgentSoftware::Claude,
        &malformed_expiry,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        },
        || {
            malformed_next_phase_called.store(true, Ordering::SeqCst);
            async { Ok(()) }
        },
    )
    .await
    .expect_err("a present but invalid selected OAuth expiry must fail preflight");
    let message = format!("{error:#}");
    assert_eq!(message, CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!message.contains("malformed-expiry-access-token"));
    assert!(!message.contains("not-a-timestamp"));
    assert!(!malformed_next_phase_called.load(Ordering::SeqCst));

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    append_test_log(
        &log,
        "interactive and explicit auth preserved; future access-only OAuth excluded ambient auth; refresh-boundary and malformed-expiry OAuth failed closed",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn vm_launch_rejects_expired_selected_claude_before_starting_point_resolution() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("vm-expired-selected-claude-before-starting-point");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
    write_projected_claude_access_only(
        agent_home.path(),
        "expired-access-token",
        1_000_000_000_000,
    )
    .await;

    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
    ));
    let config = selected_projected_claude_config(agent_home.path()).working_dir(workspace.path());

    let error = args
        .run_in_vm(config, AgentSoftware::Claude, false, None)
        .await
        .expect_err("VM launch must reject expired selected OAuth before provisioning");
    assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!format!("{error:#}").contains("missing-starting-point"));
    append_test_log(&log, "VM path blocked before starting-point resolution");
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn devcontainer_launch_rejects_expired_selected_claude_before_starting_point_resolution() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("devcontainer-expired-selected-claude-before-starting-point");
    let _failure_log = FailureLog(log.clone());
    let _anthropic_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _anthropic_auth = EnvVarGuard::set(
        "ANTHROPIC_AUTH_TOKEN",
        "ambient-auth-token-that-must-not-win",
    );
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
    write_projected_claude_access_only(
        agent_home.path(),
        "expired-access-token",
        1_000_000_000_000,
    )
    .await;

    let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
    ));
    let config = selected_projected_claude_config(agent_home.path()).working_dir(workspace.path());

    let error = args
        .run_in_devcontainer(config, AgentSoftware::Claude, false, None)
        .await
        .expect_err("devcontainer launch must reject expired selected OAuth before provisioning");
    assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
    assert!(!format!("{error:#}").contains("missing-starting-point"));
    append_test_log(
        &log,
        "devcontainer path blocked before starting-point resolution",
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn vm_launch_checks_credentials_before_starting_point_resolution() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("vm-credential-preflight-before-starting-point");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    write_placeholder_codex_auth(host_home.path()).await;

    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
    ));
    let config = AgentLaunchConfig::new(agent_home.path())
        .working_dir(workspace.path())
        .copy_credentials(true)
        .interactive(false);

    let error = args
        .run_in_vm(config, AgentSoftware::Codex, false, None)
        .await
        .expect_err("remote VM launch must fail credential preflight before starting-point lookup");
    let message = format!("{error:#}");
    assert!(
        message.contains("No usable scoped credentials"),
        "expected credential preflight error, got: {message}"
    );
    assert!(
        !message.contains("starting point"),
        "starting-point resolution should not run before credential preflight, got: {message}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn devcontainer_launch_checks_credentials_before_starting_point_resolution() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("devcontainer-credential-preflight-before-starting-point");
    let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
    let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
    let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    write_placeholder_codex_auth(host_home.path()).await;

    let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
    ));
    let config = AgentLaunchConfig::new(agent_home.path())
        .working_dir(workspace.path())
        .copy_credentials(true)
        .interactive(false);

    let error = args
        .run_in_devcontainer_via_unified_launcher(config, AgentSoftware::Codex, false, None)
        .await
        .expect_err(
            "remote devcontainer launch must fail credential preflight before starting-point lookup",
        );
    let message = format!("{error:#}");
    assert!(
        message.contains("No usable scoped credentials"),
        "expected credential preflight error, got: {message}"
    );
    assert!(
        !message.contains("starting point"),
        "starting-point resolution should not run before credential preflight, got: {message}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn vm_launch_rejects_claude_placeholder_before_starting_point_resolution() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("vm-claude-placeholder-before-starting-point");
    let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "mock-key");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let workspace = tempfile::TempDir::new().expect("temp workspace should be created");

    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
    ));
    let config = AgentLaunchConfig::new(agent_home.path())
        .working_dir(workspace.path())
        .copy_credentials(false)
        .interactive(false);

    let error = args.run_in_vm(config, AgentSoftware::Claude, false, None).await.expect_err(
        "remote VM launch must reject Claude placeholder env before starting-point lookup",
    );
    let message = format!("{error:#}");
    assert!(
        message.contains("No usable scoped credentials"),
        "expected credential preflight error, got: {message}"
    );
    assert!(
        !message.contains("starting point"),
        "starting-point resolution should not run before credential preflight, got: {message}"
    );
}

#[tokio::test]
#[serial_test::serial(env, grok_credentials_env)]
async fn remote_grok_projects_auth_from_grok_home_without_forwarding_the_host_path() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("remote-grok-home-credential-projection");
    let _failure_log = FailureLog(log.clone());
    let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
    let _legacy_xai_key = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");
    let _chat_proxy = EnvVarGuard::remove("GROK_CLI_CHAT_PROXY_BASE_URL");
    let _api_base = EnvVarGuard::remove("GROK_API_BASE_URL");
    let _models_base = EnvVarGuard::remove("GROK_MODELS_BASE_URL");
    let host_grok_home = tempfile::TempDir::new().expect("host Grok home should be created");
    let _grok_home = EnvVarGuard::set_path("GROK_HOME", host_grok_home.path());
    tokio::fs::write(
        host_grok_home.path().join("auth.json"),
        r#"{"api_key":"xai-projected-host-key"}"#,
    )
    .await
    .expect("host Grok auth should be written");
    let agent_home = tempfile::TempDir::new().expect("remote Grok home should be created");
    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);

    let (files, env) =
        AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Grok, &config)
            .await
            .expect("projected Grok auth should satisfy remote preflight");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, ".grok/auth.json");
    assert!(files[0].contents_utf8.contains("xai-projected-host-key"));
    assert!(
        env.iter().all(|entry| entry.name != "GROK_HOME"),
        "the guest must use its projected native path, not the host GROK_HOME: {env:?}"
    );
    append_test_log(
        &log,
        "GROK_HOME auth.json projected to .grok/auth.json without forwarding the host path",
    );
}

#[tokio::test]
#[serial_test::serial(env, grok_credentials_env)]
async fn remote_credentials_for_config_allows_grok_legacy_api_key_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-grok-legacy-env");
    let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
    let _grok_home = EnvVarGuard::remove("GROK_HOME");
    let _chat_proxy = EnvVarGuard::remove("GROK_CLI_CHAT_PROXY_BASE_URL");
    let _api_base = EnvVarGuard::remove("GROK_API_BASE_URL");
    let _models_base = EnvVarGuard::remove("GROK_MODELS_BASE_URL");
    let _legacy_xai_key = EnvVarGuard::set("GROK_CODE_XAI_API_KEY", "xai-legacy-remote-key");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let config = AgentLaunchConfig::new(home.path()).copy_credentials(false);

    let (files, env) = AgentStartArgs::remote_credentials_for_config(AgentSoftware::Grok, &config)
        .await
        .expect("remote Grok credentials should build");

    assert!(
        files.is_empty(),
        "test must prove env auth path without host credential-file fallback"
    );
    assert!(
        env.iter().all(|entry| entry.name != "XAI_API_KEY"),
        "legacy-env coverage should not be masked by primary XAI_API_KEY"
    );
    assert!(env.iter().any(|entry| {
        entry.name == "GROK_CODE_XAI_API_KEY" && entry.value == "xai-legacy-remote-key"
    }));
    AgentStartArgs::ensure_remote_noninteractive_credentials(
        AgentSoftware::Grok,
        &config,
        &files,
        &env,
    )
    .expect("legacy GROK_CODE_XAI_API_KEY should satisfy noninteractive remote auth gate");
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_falls_back_to_host_claude_credentials_when_copying() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-host-claude-fallback");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_credentials = host_home.path().join(".claude/.credentials.json");
    tokio::fs::create_dir_all(host_credentials.parent().unwrap())
        .await
        .expect("host credentials parent should be created");
    tokio::fs::write(
        &host_credentials,
        r#"{"claudeAiOauth":{"accessToken":"host-access","refreshToken":"host-refresh","expiresAt":4102444800000}}"#,
    )
    .await
    .expect("host Claude credentials should be written");

    let config = AgentLaunchConfig::new(agent_home.path()).copy_credentials(true);
    let (files, _env) =
        AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &config)
            .await
            .expect("remote credentials should build");

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, ".claude/.credentials.json");
    assert!(files[0].contents_utf8.contains("host-access"));

    let isolated = AgentLaunchConfig::new(agent_home.path()).copy_credentials(false);
    let (files, _env) =
        AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &isolated)
            .await
            .expect("remote credentials should build without host fallback");
    assert!(
        files.is_empty(),
        "copy_credentials(false) must not send host credentials to a remote executor"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_skips_expired_claude_oauth_without_refresh() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-expired-claude-oauth");
    let _anthropic_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_credentials = host_home.path().join(".claude/.credentials.json");
    tokio::fs::create_dir_all(host_credentials.parent().unwrap())
        .await
        .expect("host credentials parent should be created");
    tokio::fs::write(
        &host_credentials,
        r#"{"claudeAiOauth":{"accessToken":"expired-access","expiresAt":1000000000000}}"#,
    )
    .await
    .expect("expired host Claude credentials should be written");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);
    let (files, env) =
        AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &config)
            .await
            .expect("remote credentials should build");

    assert!(
        files.is_empty(),
        "expired OAuth credentials without a refresh token must not be sent to a remote executor"
    );
    let err = AgentStartArgs::ensure_remote_noninteractive_credentials(
        AgentSoftware::Claude,
        &config,
        &files,
        &env,
    )
    .expect_err("remote non-interactive Claude launch should fail before VM boot");
    assert!(
        err.to_string().contains("No usable scoped credentials"),
        "expected actionable preflight error, got {err:#}"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_credentials_for_config_keeps_refreshable_expired_claude_oauth() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-credentials-refreshable-claude-oauth");
    let host_home = tempfile::TempDir::new().expect("temp host home should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let host_credentials = host_home.path().join(".claude/.credentials.json");
    tokio::fs::create_dir_all(host_credentials.parent().unwrap())
        .await
        .expect("host credentials parent should be created");
    tokio::fs::write(
        &host_credentials,
        r#"{"claudeAiOauth":{"accessToken":"expired-access","refreshToken":"refreshable","expiresAt":1000000000000}}"#,
    )
    .await
    .expect("refreshable host Claude credentials should be written");

    let config = AgentLaunchConfig::new(agent_home.path())
        .copy_credentials(true)
        .interactive(false);
    let (files, env) =
        AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &config)
            .await
            .expect("remote credentials should build");

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, ".claude/.credentials.json");
    assert!(files[0].contents_utf8.contains("refreshable"));
    AgentStartArgs::ensure_remote_noninteractive_credentials(
        AgentSoftware::Claude,
        &config,
        &files,
        &env,
    )
    .expect("refreshable OAuth credentials should satisfy remote preflight");
}

/// Verifies remote VM/devcontainer launches use the already-resolved
/// agent-specific model from `AgentLaunchConfig` instead of the generic
/// CLI flag, and normalize Codex model IDs the same way as local launches.
#[tokio::test]
#[serial_test::parallel(env)]
async fn remote_model_for_config_uses_resolved_agent_model() {
    let _log = create_test_log("remote-model-resolved-agent-model");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let config = AgentLaunchConfig::new(home.path()).model("openai/gpt-5.2-codex/xhigh");

    let model = AgentStartArgs::remote_model_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote model should resolve");

    assert_eq!(model.as_deref(), Some("gpt-5.2-codex"));
}

/// Verifies remote Codex launches inherit only the native top-level model
/// setting when AH was not asked to choose a model, avoiding wholesale
/// projection of host `config.toml` into the remote executor.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn remote_model_for_config_reads_codex_native_model_only() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-model-codex-native-config");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _home = EnvVarGuard::set_path("HOME", home.path());
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");

    let codex_config = home.path().join(".codex/config.toml");
    tokio::fs::create_dir_all(codex_config.parent().unwrap())
        .await
        .expect("codex config parent should be created");
    tokio::fs::write(
        &codex_config,
        r#"
model = "openai/gpt-5.2-codex/xhigh"

[projects."/host/private/source/path"]
trust_level = "trusted"
"#,
    )
    .await
    .expect("codex config should be written");

    let config = AgentLaunchConfig::new(home.path());
    let model = AgentStartArgs::remote_model_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote model should resolve from native config");

    assert_eq!(model.as_deref(), Some("gpt-5.2-codex"));
}

/// Verifies VM/devcontainer launches with AH-managed HOME still inherit the
/// caller's account-compatible Codex model without projecting host-specific
/// project trust entries into the remote executor.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn remote_model_for_config_falls_back_to_host_codex_model_for_isolated_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("remote-model-host-codex-fallback");
    let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
    let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
    let _home = EnvVarGuard::set_path("HOME", host_home.path());
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");

    let codex_config = host_home.path().join(".codex/config.toml");
    tokio::fs::create_dir_all(codex_config.parent().unwrap())
        .await
        .expect("codex config parent should be created");
    tokio::fs::write(
        &codex_config,
        r#"
model = "gpt-5.5"

[projects."/host/private/source/path"]
trust_level = "trusted"
"#,
    )
    .await
    .expect("host Codex config should be written");

    let config = AgentLaunchConfig::new(agent_home.path());
    let model = AgentStartArgs::remote_model_for_config(AgentSoftware::Codex, &config)
        .await
        .expect("remote model should fall back to host Codex config");

    assert_eq!(model.as_deref(), Some("gpt-5.5"));
    assert!(
        !agent_home.path().join(".codex/config.toml").exists(),
        "remote model resolution must not copy the host Codex config"
    );
}

/// Verifies an agent-refreshed subscription credential in AH's persistent
/// managed HOME is not overwritten by stale registry state on the next
/// launch of the same stored account.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn stored_account_preserves_refreshed_agent_home_credentials() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("stored-account-preserves-agent-home-refresh");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
    let stored_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "stale-access-token",
            "id_token": "stale-id-token",
            "refresh_token": "stale-refresh-token",
            "account_id": "acct-work"
        }
    });
    let refreshed_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "refreshed-access-token",
            "id_token": "refreshed-id-token",
            "refresh_token": "refreshed-refresh-token",
            "account_id": "acct-work"
        }
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &stored_credentials,
        None,
        None,
    )
    .await
    .expect("stored account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let first_config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account.clone())),
        )
        .await
        .expect("first config builds and stored credentials are projected");

    let projected_path = first_config.home_dir.join(".codex").join("auth.json");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    tokio::fs::write(
        &projected_path,
        serde_json::to_string_pretty(&refreshed_credentials).unwrap(),
    )
    .await
    .expect("agent refresh should update the managed home credential file");

    let second_config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account.clone())),
        )
        .await
        .expect("second config preserves refreshed agent-home credentials");
    assert_eq!(second_config.home_dir, first_config.home_dir);

    let projected_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&projected_path)
            .await
            .expect("projected Codex credentials should still exist"),
    )
    .expect("projected credentials should be valid JSON");
    assert_eq!(projected_credentials, refreshed_credentials);

    let registry_credentials = ah_credentials::storage::read_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        None,
    )
    .await
    .expect("refreshed credentials should be re-imported into the registry");
    assert_eq!(registry_credentials, refreshed_credentials);
}

/// A fixture agy `StoredToken`. Every value is an obviously fake fixture
/// string; `expiry` orders refreshes the way agy's Go `oauth2.Token` does.
fn agy_fixture_token(access: &str, expiry: &str) -> serde_json::Value {
    serde_json::json!({
        "auth_method": "consumer",
        "token": {
            "access_token": access,
            "token_type": "Bearer",
            "refresh_token": format!("{access}-refresh"),
            "expiry": expiry
        }
    })
}

fn read_json_fixture(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).expect("credential file should exist"))
        .expect("credential file should hold JSON")
}

/// An agy account launch in a fresh AH-managed HOME, with an empty host home
/// so neither the real `~/.gemini` nor the host keyring is involved.
struct AgyAccountLaunchFixture {
    _ah_home: tempfile::TempDir,
    host_home: tempfile::TempDir,
    _guards: Vec<EnvVarGuard>,
    account: ah_credentials::Account,
    args: AgentStartArgs,
}

impl AgyAccountLaunchFixture {
    async fn new(stored: &serde_json::Value) -> Self {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
        let guards = vec![
            EnvVarGuard::set_path("AH_HOME", ah_home.path()),
            EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path()),
            EnvVarGuard::remove("GEMINI_DIR"),
        ];
        let account = ah_credentials::Account::new(
            "work".to_string(),
            ah_credentials::AgentSoftware::AntiGravity,
        );
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            stored,
            None,
            None,
        )
        .await
        .expect("stored agy account should be written");
        let args = Wrapper::parse_from([
            "cmd",
            "--agent",
            "agy",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ])
        .args;
        Self {
            _ah_home: ah_home,
            host_home,
            _guards: guards,
            account,
            args,
        }
    }

    async fn launch(&self) -> AgentLaunchConfig {
        use super::super::account_resolution::ResolvedCredentials;
        self.args
            .build_agent_config(
                AgentSoftware::AntiGravity,
                &ResolvedCredentials::Account(Box::new(self.account.clone())),
            )
            .await
            .expect("agy account launch config should build")
    }

    async fn registry(&self) -> serde_json::Value {
        ah_credentials::storage::read_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &self.account,
            None,
        )
        .await
        .expect("registry credentials should be readable")
    }
}

/// `ah agy --account` projects the stored login into BOTH files agy reads
/// (the CLI stack's file under `GEMINI_DIR` and the login stack's jetski
/// file under `HOME`), owner-only, and marks the OS keyring unavailable in
/// the managed home so agy cannot read or overwrite the host login.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn agy_account_projects_token_files_and_keeps_agy_off_the_os_keyring() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("agy-account-projection");
    let _failure_log = FailureLog(log.clone());
    let stored = agy_fixture_token("fixture-agy-access", "2098-01-01T00:00:00Z");
    let fx = AgyAccountLaunchFixture::new(&stored).await;
    // An unrelated host login with a later expiry: agy tokens carry no account
    // identity, so it must never be imported into the selected account.
    let host_cli_file = fx.host_home.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(host_cli_file.parent().unwrap()).expect("mkdir host");
    std::fs::write(
        &host_cli_file,
        agy_fixture_token("fixture-agy-host", "2099-01-01T00:00:00Z").to_string(),
    )
    .expect("write host agy file");
    let config = fx.launch().await;
    assert_eq!(
        fx.registry().await,
        stored,
        "the host agy login must not be imported"
    );
    let home = config.home_dir.clone();
    append_test_log(&log, &format!("managed home: {}", home.display()));

    let cli_file = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    let jetski_file = home.join(".gemini/jetski-standalone-oauth-token");
    assert_eq!(read_json_fixture(&cli_file), stored);
    assert_eq!(read_json_fixture(&jetski_file), stored);
    assert!(
        !home.join(".credentials/agy.json").exists(),
        "the generic fallback path is never read by agy and must not be written"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode =
            |path: &Path| std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode(&cli_file), 0o600);
        assert_eq!(mode(&jetski_file), 0o600);
        assert_eq!(mode(&home.join(".gemini")), 0o700);
        assert_eq!(mode(&home.join(".gemini/antigravity-cli")), 0o700);
    }

    for marker in ah_agents::antigravity::keyring_unavailable_marker_paths(&home) {
        let modified = std::fs::metadata(&marker)
            .unwrap_or_else(|e| panic!("{} must exist: {e}", marker.display()))
            .modified()
            .expect("marker mtime");
        let age = std::time::SystemTime::now().duration_since(modified).unwrap_or_default();
        append_test_log(&log, &format!("marker {} age {age:?}", marker.display()));
        assert!(
            age < std::time::Duration::from_secs(60),
            "{} must be fresh at launch",
            marker.display()
        );
    }
    let projection_marker: serde_json::Value =
        read_json_fixture(&AgentStartArgs::agent_home_projection_marker_path(&home));
    // Compared as a path: on Windows the marker spells it with the platform
    // separator before the file name, and the launcher reads it back with
    // `Path` equality (`projection_marker_matches_account`), which treats `/`
    // and `\` alike there.
    assert_eq!(
        projection_marker["credential_path"].as_str().map(Path::new),
        Some(Path::new(".gemini/antigravity-cli/antigravity-oauth-token"))
    );

    // The adapter launches agy with HOME and GEMINI_DIR such that the two
    // projected files are exactly the ones agy's two stacks read.
    let command = ah_agents::antigravity::AntiGravityAgent::new()
        .prepare_launch(config.clone())
        .await
        .expect("agy launch should prepare");
    let envs: HashMap<String, Option<String>> = command
        .as_std()
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let env_path = |name: &str| envs.get(name).cloned().flatten().map(PathBuf::from);
    assert_eq!(env_path("HOME"), Some(home.clone()));
    let gemini_dir = env_path("GEMINI_DIR").expect("GEMINI_DIR must be set");
    assert_eq!(
        gemini_dir.join("antigravity-cli/antigravity-oauth-token"),
        cli_file
    );
    assert_eq!(
        home.join(ah_agents::antigravity::AGY_JETSKI_TOKEN_RELATIVE_PATH),
        jetski_file
    );
    append_test_log(
        &log,
        "both token files, permissions, markers and env verified",
    );
}

/// `ah agent start --agent acp --acp-agent-cmd "agy acp" --account <agy
/// account>` (the agy Manager's launch, with `manager.account`) selects the
/// account of the bridged agent, agy, and projects its login into the ACP
/// agent's isolated home where agy reads it: both token files, owner-only,
/// with agy kept off the OS keyring, as a native `ah agy --account` does.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn an_acp_launch_of_agy_projects_its_account_into_the_isolated_home() {
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("agy-acp-account-projection");
    let _failure_log = FailureLog(log.clone());
    let stored = agy_fixture_token("fixture-agy-access", "2098-01-01T00:00:00Z");
    let fx = AgyAccountLaunchFixture::new(&stored).await;
    let _bridge = EnvVarGuard::remove("AH_ACP_AGENT_CMD");
    let args = Wrapper::parse_from([
        "cmd",
        "--agent",
        "acp",
        "--acp-agent-cmd",
        "/opt/agy/bin/agy acp",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ])
    .args;
    assert_eq!(args.credential_agent(), AgentSoftware::AntiGravity);
    let resolved = ResolvedCredentials::Account(Box::new(fx.account.clone()));
    let (config, projected) = args
        .build_agent_config_projecting(AgentSoftware::Acp, &resolved)
        .await
        .expect("the agy account is projected for the ACP launch");
    assert_eq!(projected.as_deref(), Some("work"));
    let home = config.home_dir.clone();
    append_test_log(&log, &format!("managed home: {}", home.display()));
    assert_eq!(
        read_json_fixture(&home.join(".gemini/antigravity-cli/antigravity-oauth-token")),
        stored,
        "agy's CLI stack reads its login here"
    );
    assert_eq!(
        read_json_fixture(&home.join(".gemini/jetski-standalone-oauth-token")),
        stored,
        "agy's login stack reads its login here"
    );
    assert!(
        !home.join(".credentials/acp.json").exists(),
        "the generic fallback path is never read by agy"
    );
    for marker in ah_agents::antigravity::keyring_unavailable_marker_paths(&home) {
        assert!(
            marker.exists(),
            "{} keeps agy off the OS keyring",
            marker.display()
        );
    }
}

/// A token agy rotated during a session is re-imported at the next launch
/// whichever of its two stacks wrote it, and is then projected into both.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn agy_account_reimports_a_token_rotated_into_either_file() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("agy-account-reimport");
    let _failure_log = FailureLog(log.clone());
    let fx =
        AgyAccountLaunchFixture::new(&agy_fixture_token("fixture-agy-v1", "2030-01-01T00:00:00Z"))
            .await;
    let home = fx.launch().await.home_dir;
    let cli_file = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    let jetski_file = home.join(".gemini/jetski-standalone-oauth-token");

    for (step, rotated_into, expiry) in [
        ("v2", &jetski_file, "2031-01-01T00:00:00Z"),
        ("v3", &cli_file, "2032-01-01T00:00:00Z"),
    ] {
        let rotated = agy_fixture_token(&format!("fixture-agy-{step}"), expiry);
        std::fs::write(rotated_into, serde_json::to_vec_pretty(&rotated).unwrap())
            .expect("agy refresh should update one token file");
        // A refresh that left a file group/world-readable is re-projected
        // owner-only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(rotated_into, std::fs::Permissions::from_mode(0o644))
                .expect("widen rotated file mode");
        }
        append_test_log(
            &log,
            &format!("{step} rotated into {}", rotated_into.display()),
        );

        let relaunched = fx.launch().await;
        assert_eq!(relaunched.home_dir, home);
        assert_eq!(
            fx.registry().await,
            rotated,
            "{step}: the rotated token must be re-imported into the registry"
        );
        assert_eq!(read_json_fixture(&cli_file), rotated, "{step}: CLI file");
        assert_eq!(
            read_json_fixture(&jetski_file),
            rotated,
            "{step}: jetski file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for file in [&cli_file, &jetski_file] {
                let mode = std::fs::metadata(file).expect("metadata").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{step}: {}", file.display());
            }
        }
    }

    // A copy that holds no usable login never displaces a usable one.
    std::fs::write(&jetski_file, r#"{"auth_method":"consumer","token":{}}"#)
        .expect("write unusable jetski file");
    let before = fx.registry().await;
    fx.launch().await;
    assert_eq!(
        fx.registry().await,
        before,
        "an unusable copy must not be re-imported"
    );
    assert_eq!(
        read_json_fixture(&jetski_file),
        before,
        "the mirror is re-projected"
    );
    append_test_log(&log, "rotations from both files re-imported");
}

/// The agy projection target and its mirror are agy-only: every other
/// agent keeps its native path and gains no mirror.
#[test]
#[serial_test::parallel(env)]
fn agent_home_credential_paths_for_agy_and_unchanged_for_other_agents() {
    let _log = create_test_log("agent-home-credential-paths");
    assert_eq!(
        AgentStartArgs::agent_home_credential_relative_path(AgentSoftware::AntiGravity),
        PathBuf::from(".gemini/antigravity-cli/antigravity-oauth-token")
    );
    // The login stack's file, then the CLI stack's file in the data roots
    // `--app_data_dir` names routinely (HL13).
    assert_eq!(
        AgentStartArgs::agent_home_credential_mirror_relative_paths(AgentSoftware::AntiGravity),
        vec![
            PathBuf::from(".gemini/jetski-standalone-oauth-token"),
            PathBuf::from(".gemini/antigravity/antigravity-oauth-token"),
            PathBuf::from(".gemini/antigravity-ide/antigravity-oauth-token"),
        ]
    );
    for (agent, expected) in [
        (AgentSoftware::Claude, ".claude/.credentials.json"),
        (AgentSoftware::Codex, ".codex/auth.json"),
        (AgentSoftware::Cursor, ".cursor/credentials.json"),
        (AgentSoftware::CursorCli, ".cursor/credentials.json"),
        (AgentSoftware::Copilot, ".config/github-copilot/hosts.json"),
        (AgentSoftware::Grok, ".grok/auth.json"),
        (AgentSoftware::Gemini, ".credentials/gemini.json"),
        (AgentSoftware::Goose, ".credentials/goose.json"),
        (AgentSoftware::Muse, ".config/muse/auth.json"),
    ] {
        assert_eq!(
            AgentStartArgs::agent_home_credential_relative_path(agent),
            PathBuf::from(expected),
            "{agent:?}"
        );
        assert!(
            AgentStartArgs::agent_home_credential_mirror_relative_paths(agent).is_empty(),
            "{agent:?} must not gain a mirror"
        );
    }
}

/// SAC-M15 (CRED-AREQ14): Muse's projection target is the adapter's own
/// credential path, the file wraps the stored Meta entry and unwraps to it,
/// a logged-out or foreign file is never re-imported, and a launch never
/// reads the operator's own Muse login.
#[test]
#[serial_test::parallel(env)]
fn muse_projection_wraps_the_stored_entry_in_muses_document() {
    let _log = create_test_log("muse-projection-document");
    assert_eq!(
        vec![AgentStartArgs::agent_home_credential_relative_path(
            AgentSoftware::Muse
        )],
        ah_agents::muse::credential_paths()
    );
    let entry = serde_json::json!({"api_key": "k"});
    let file = AgentStartArgs::agent_home_file_from_stored(AgentSoftware::Muse, &entry)
        .expect("Muse's file is a document of its own");
    assert_eq!(
        file,
        serde_json::json!({"schema_version": 1, "providers": {"meta": {"api_key": "k"}}})
    );
    assert_eq!(
        AgentStartArgs::stored_from_agent_home_file(
            AgentSoftware::Muse,
            file,
            Path::new("auth.json")
        ),
        Some(entry.clone())
    );
    for unusable in [
        serde_json::json!({"schema_version": 1, "providers": {}}),
        serde_json::json!({"schema_version": 2, "providers": {"meta": {"api_key": "k"}}}),
        serde_json::json!({"api_key": "k"}),
    ] {
        assert_eq!(
            AgentStartArgs::stored_from_agent_home_file(
                AgentSoftware::Muse,
                unusable.clone(),
                Path::new("auth.json")
            ),
            None,
            "{unusable}"
        );
    }
    // Other agents' files are their stored payloads.
    assert!(AgentStartArgs::agent_home_file_from_stored(AgentSoftware::Grok, &entry).is_none());
    assert_eq!(
        AgentStartArgs::stored_from_agent_home_file(
            AgentSoftware::Grok,
            entry.clone(),
            Path::new("auth.json")
        ),
        Some(entry)
    );
    assert!(
        AgentStartArgs::external_host_credential_candidate_paths(AgentSoftware::Muse).is_empty()
    );
    // An API-key account never takes a login from its home, nor the reverse.
    let login = serde_json::json!({"mechanism": "oauth", "obtained_via": "x", "access_token": "a"});
    let key = serde_json::json!({"api_key": "k"});
    assert!(!AgentStartArgs::credential_shapes_compatible(
        AgentSoftware::Muse,
        &key,
        &login
    ));
    assert!(!AgentStartArgs::credential_shapes_compatible(
        AgentSoftware::Muse,
        &login,
        &key
    ));
    assert!(AgentStartArgs::credential_shapes_compatible(
        AgentSoftware::Muse,
        &login,
        &login
    ));
}

/// A remote agy launch receives the projected login under both of agy's
/// token-file paths, and a file holding no usable login is not sent. A
/// no-account launch falls back to the host's agy token files.
#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn remote_agy_credential_files_cover_both_token_paths() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("remote-agy-credential-files");
    let _failure_log = FailureLog(log.clone());
    let host_home = tempfile::TempDir::new().expect("host home");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    let _gemini_dir = EnvVarGuard::remove("GEMINI_DIR");
    let home = tempfile::TempDir::new().expect("agent home");
    let config = AgentLaunchConfig::new(home.path()).copy_credentials(false);
    let cli_file = home.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(cli_file.parent().unwrap()).expect("mkdir");

    std::fs::write(&cli_file, r#"{"auth_method":"consumer","token":{}}"#).expect("write");
    let files =
        AgentStartArgs::remote_credential_files_for_config(AgentSoftware::AntiGravity, &config)
            .await
            .expect("remote files");
    assert!(files.is_empty(), "an unusable agy token must not be sent");

    let token = agy_fixture_token("fixture-agy-remote", "2099-01-01T00:00:00Z");
    std::fs::write(&cli_file, token.to_string()).expect("write");
    let files =
        AgentStartArgs::remote_credential_files_for_config(AgentSoftware::AntiGravity, &config)
            .await
            .expect("remote files");
    let paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
    append_test_log(&log, &format!("remote paths: {paths:?}"));
    assert_eq!(
        paths,
        [
            ".gemini/antigravity-cli/antigravity-oauth-token",
            ".gemini/jetski-standalone-oauth-token",
            ".gemini/antigravity/antigravity-oauth-token",
            ".gemini/antigravity-ide/antigravity-oauth-token",
        ]
    );
    for file in &files {
        let sent: serde_json::Value = serde_json::from_str(&file.contents_utf8).expect("json");
        assert_eq!(sent, token, "{}", file.relative_path);
    }

    // No-account launch with an empty managed home: the host's jetski file
    // (the only host copy here) is sent under both paths.
    let empty_home = tempfile::TempDir::new().expect("empty agent home");
    let host_jetski = host_home.path().join(".gemini/jetski-standalone-oauth-token");
    std::fs::create_dir_all(host_jetski.parent().unwrap()).expect("mkdir host");
    let host_token = agy_fixture_token("fixture-agy-host-remote", "2099-01-01T00:00:00Z");
    std::fs::write(&host_jetski, host_token.to_string()).expect("write host jetski");
    let fallback = AgentLaunchConfig::new(empty_home.path()).copy_credentials(true);
    let files =
        AgentStartArgs::remote_credential_files_for_config(AgentSoftware::AntiGravity, &fallback)
            .await
            .expect("remote files");
    assert_eq!(
        files.len(),
        4,
        "host fallback must cover every token path (two stacks, three data roots)"
    );
    for file in &files {
        let sent: serde_json::Value = serde_json::from_str(&file.contents_utf8).expect("json");
        assert_eq!(sent, host_token, "{}", file.relative_path);
    }
    append_test_log(&log, "managed-home and host-fallback remote files verified");
}

/// Verifies startup can import a host-home credential refreshed outside AH
/// even when file mtimes alone would make the registry copy look newer.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn stored_account_imports_fresher_host_credentials_on_startup() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("stored-account-imports-host-refresh");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");

    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
    let host_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "host-refreshed-access-token",
            "refresh_token": "host-refreshed-refresh-token",
            "account_id": "acct-work",
            "expires_at": 4_102_444_800_u64
        }
    });
    let host_auth_path = host_home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(host_auth_path.parent().unwrap())
        .await
        .expect("host Codex credential parent should be created");
    tokio::fs::write(
        &host_auth_path,
        serde_json::to_string_pretty(&host_credentials).unwrap(),
    )
    .await
    .expect("host Codex credentials should be written");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let stale_registry_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "stale-registry-access-token",
            "refresh_token": "stale-registry-refresh-token",
            "account_id": "acct-work",
            "expires_at": 1_735_689_600_u64
        }
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &stale_registry_credentials,
        None,
        None,
    )
    .await
    .expect("stale registry credentials should be written after host file");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account.clone())),
        )
        .await
        .expect("config builds and imports fresher host credentials");

    let projected_path = config.home_dir.join(".codex/auth.json");
    let projected_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&projected_path)
            .await
            .expect("projected Codex credentials should exist"),
    )
    .expect("projected credentials should be valid JSON");
    assert_eq!(projected_credentials, host_credentials);

    let registry_credentials = ah_credentials::storage::read_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        None,
    )
    .await
    .expect("host credentials should be imported into the registry");
    assert_eq!(registry_credentials, host_credentials);
}

/// Verifies an unattributed host credential is not imported when it could
/// belong to another active account for the same agent.
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn stored_account_skips_ambiguous_host_credentials_with_multiple_accounts() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("stored-account-skips-ambiguous-host-refresh");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");

    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
    let other_account =
        ah_credentials::Account::new("personal".to_string(), ah_credentials::AgentSoftware::Codex);
    let registry =
        ah_credentials::AccountRegistry::new(ah_credentials::CredentialsConfig::default());
    registry.load().await.expect("registry should load");
    registry
        .add_account(account.clone())
        .await
        .expect("selected account should be registered");
    registry
        .add_account(other_account)
        .await
        .expect("second active account should be registered");
    registry.save().await.expect("registry should be saved");

    let selected_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "selected-access-token",
            "refresh_token": "selected-refresh-token",
            "expires_at": 1_735_689_600_u64
        }
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &selected_credentials,
        None,
        None,
    )
    .await
    .expect("selected registry credentials should be written");

    let ambiguous_host_credentials = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "ambiguous-host-access-token",
            "refresh_token": "ambiguous-host-refresh-token",
            "expires_at": 4_102_444_800_u64
        }
    });
    let host_auth_path = host_home.path().join(".codex/auth.json");
    tokio::fs::create_dir_all(host_auth_path.parent().unwrap())
        .await
        .expect("host Codex credential parent should be created");
    tokio::fs::write(
        &host_auth_path,
        serde_json::to_string_pretty(&ambiguous_host_credentials).unwrap(),
    )
    .await
    .expect("ambiguous host credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::Account(Box::new(account.clone())),
        )
        .await
        .expect("config builds without importing ambiguous host credentials");

    let projected_path = config.home_dir.join(".codex/auth.json");
    let projected_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&projected_path)
            .await
            .expect("projected Codex credentials should exist"),
    )
    .expect("projected credentials should be valid JSON");
    assert_eq!(projected_credentials, selected_credentials);

    let registry_credentials = ah_credentials::storage::read_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        None,
    )
    .await
    .expect("selected registry credentials should remain unchanged");
    assert_eq!(registry_credentials, selected_credentials);
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn prunes_redundant_native_session_artifacts_without_removing_credentials() {
    let _log = create_test_log("agent-home-session-artifact-prune");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");

    let codex_auth = home.path().join(".codex/auth.json");
    let codex_config = home.path().join(".codex/config.toml");
    let codex_session = home.path().join(".codex/sessions/2026/05/22/session.rollout.jsonl");
    let codex_history = home.path().join(".codex/history.jsonl");
    tokio::fs::create_dir_all(codex_session.parent().unwrap())
        .await
        .expect("codex session parent should be created");
    tokio::fs::write(&codex_auth, "{}").await.expect("codex auth should be written");
    tokio::fs::write(&codex_config, "model = \"gpt-5\"\n")
        .await
        .expect("codex config should be written");
    tokio::fs::write(&codex_session, "{}\n")
        .await
        .expect("codex session should be written");
    tokio::fs::write(&codex_history, "prompt\n")
        .await
        .expect("codex history should be written");

    let report =
        AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::Codex, home.path()).await;

    assert_eq!(report.failed_paths, 0);
    assert_eq!(report.removed_paths, 2);
    assert!(codex_auth.exists(), "credential file must be preserved");
    assert!(codex_config.exists(), "config file must be preserved");
    assert!(
        !home.path().join(".codex/sessions").exists(),
        "Codex native session tree should be pruned"
    );
    assert!(
        !codex_history.exists(),
        "Codex prompt history should be pruned"
    );
}

#[test]
#[serial_test::serial(env)]
fn preserve_native_session_files_env_suppresses_cleanup_targeting() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("agent-home-session-artifact-preserve-env");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _preserve = EnvVarGuard::set(PRESERVE_NATIVE_SESSION_FILES_ENV, "1");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);
    let home_dir = ah_home.path().join("agents").join("codex");

    assert!(
        wrapper
            .args
            .agent_home_session_cleanup_target(AgentSoftware::Codex, &home_dir)
            .is_none(),
        "{PRESERVE_NATIVE_SESSION_FILES_ENV}=1 must leave native session files available for AHR agreement evidence"
    );
}

/// MiniMax Code campaign M5: a supervised run's session histories go
/// together with the SQLite index that lists them; the login, the config
/// (custom providers) and the MCP list stay.
#[tokio::test]
#[serial_test::parallel(env)]
async fn prunes_minimax_code_sessions_with_their_index_without_removing_auth() {
    let _log = create_test_log("minimax-code-session-artifact-prune");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let kept = [
        home.path().join(".minimax/auth/prod/global/client/auth.json"),
        home.path().join(".minimax/config.yaml"),
        home.path().join(".minimax/mcp.json"),
    ];
    let pruned = [
        home.path()
            .join(".minimax/v2/sessions/2026/11/24/05-53-53-951-session_bXZz/messages.jsonl"),
        home.path().join(".minimax/v2/sqlite/session-index.sqlite"),
    ];
    for path in kept.iter().chain(&pruned) {
        tokio::fs::create_dir_all(path.parent().unwrap()).await.expect("parent");
        tokio::fs::write(path, "{}").await.expect("fixture file");
    }

    let report =
        AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::MinimaxCode, home.path())
            .await;

    assert_eq!(report.failed_paths, 0);
    assert_eq!(report.removed_paths, 2, "v2/sessions/ and v2/sqlite/");
    for path in &kept {
        assert!(path.exists(), "{} must be preserved", path.display());
    }
    for path in &pruned {
        assert!(!path.exists(), "{} should be pruned", path.display());
    }
}

/// Muse campaign M5: a supervised Muse run's session logs go together with
/// the index that lists them; the credential, settings and installed
/// plugins stay.
#[tokio::test]
#[serial_test::parallel(env)]
async fn prunes_muse_session_logs_with_their_index_without_removing_auth() {
    let _log = create_test_log("muse-session-artifact-prune");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let kept = [
        home.path().join(".config/muse/auth.json"),
        home.path().join(".config/muse/settings.json"),
        home.path().join(".local/share/muse/plugins/installed.json"),
    ];
    let pruned = [
        home.path().join(
            ".local/share/muse/sessions/2026/10/27/01a17e1a-cd87-76d1-a186-dd70af55880e/session.jsonl",
        ),
        home.path().join(".local/share/muse/session-index.db"),
        home.path().join(".local/share/muse/session-index.db-wal"),
        home.path().join(".local/share/muse/rewind-progress-v2/01a17e1a.log"),
    ];
    for path in kept.iter().chain(&pruned) {
        tokio::fs::create_dir_all(path.parent().unwrap()).await.expect("parent");
        tokio::fs::write(path, "{}").await.expect("fixture file");
    }

    let report =
        AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::Muse, home.path()).await;

    assert_eq!(report.failed_paths, 0);
    assert_eq!(
        report.removed_paths, 4,
        "sessions/, the index, its WAL, rewind-progress-v2/"
    );
    for path in &kept {
        assert!(path.exists(), "{} must be preserved", path.display());
    }
    for path in &pruned {
        assert!(!path.exists(), "{} should be pruned", path.display());
    }
    assert_eq!(
        crate::agent::start::notification_agent_type(AgentSoftware::Muse),
        Some(ah_core::AgentType::Muse)
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn prunes_multifile_opencode_session_artifacts_without_removing_auth() {
    let _log = create_test_log("opencode-session-artifact-prune");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");

    let auth_path = home.path().join(".local/share/opencode/auth.json");
    let model_path = home.path().join(".local/state/opencode/model.json");
    let session_path =
        home.path().join(".local/share/opencode/storage/session/global/ses_test.json");
    let message_path =
        home.path().join(".local/share/opencode/storage/message/ses_test/msg_test.json");
    let part_path = home.path().join(".local/share/opencode/storage/part/msg_test/prt_test.json");
    let legacy_session_path = home.path().join(".local/share/opencode/sessions/ses_old.json");
    // Current opencode (1.2+) SQLite session store — a sibling file of the
    // sessions/ and storage/ dirs; must be pruned too.
    let db_path = home.path().join(".local/share/opencode/opencode.db");

    for path in [
        &auth_path,
        &model_path,
        &session_path,
        &message_path,
        &part_path,
        &legacy_session_path,
        &db_path,
    ] {
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .expect("opencode parent should be created");
        tokio::fs::write(path, "{}")
            .await
            .expect("opencode fixture file should be written");
    }

    let report =
        AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::Opencode, home.path())
            .await;

    assert_eq!(report.failed_paths, 0);
    assert_eq!(report.removed_paths, 5);
    assert!(auth_path.exists(), "OpenCode auth must be preserved");
    assert!(
        model_path.exists(),
        "OpenCode selected model must be preserved"
    );
    assert!(
        !home.path().join(".local/share/opencode/storage/session").exists(),
        "OpenCode session metadata should be pruned"
    );
    assert!(
        !home.path().join(".local/share/opencode/storage/message").exists(),
        "OpenCode message metadata should be pruned"
    );
    assert!(
        !home.path().join(".local/share/opencode/storage/part").exists(),
        "OpenCode part content should be pruned"
    );
    assert!(
        !home.path().join(".local/share/opencode/sessions").exists(),
        "legacy OpenCode session files should be pruned"
    );
    assert!(
        !db_path.exists(),
        "OpenCode SQLite session store (opencode.db) should be pruned"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn native_session_cleanup_does_not_follow_symlinked_ancestors() {
    let _log = create_test_log("agent-home-session-artifact-prune-symlink");
    let home = tempfile::TempDir::new().expect("temp agent home should be created");
    let outside = tempfile::TempDir::new().expect("outside temp dir should be created");
    let outside_session = outside.path().join("sessions/keep.jsonl");
    tokio::fs::create_dir_all(outside_session.parent().unwrap())
        .await
        .expect("outside session parent should be created");
    tokio::fs::write(&outside_session, "{}\n")
        .await
        .expect("outside session should be written");

    // Create the directory symlink in a cross-platform way. On
    // Windows this requires Developer Mode (or the SeCreateSymbolicLink
    // privilege); short-circuit the test if neither is available, so
    // the test still passes the symlink-resolution guarantee.
    let codex_link = home.path().join(".codex");
    let symlink_result = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), &codex_link)
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(outside.path(), &codex_link)
        }
    };
    if let Err(err) = symlink_result {
        #[cfg(windows)]
        {
            use std::io::ErrorKind;
            // ERROR_PRIVILEGE_NOT_HELD = 1314.
            if err.kind() == ErrorKind::PermissionDenied || err.raw_os_error() == Some(1314) {
                // Direct stderr write in a `#[test]` for a graceful skip
                // notice — the test harness is not wired to structured
                // tracing here.
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!(
                        "skipping: Windows symlink creation requires Developer Mode \
                         or SeCreateSymbolicLinkPrivilege (got {err:?})"
                    );
                }
                return;
            }
        }
        panic!("symlinked codex directory should be created: {err}");
    }

    let report =
        AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::Codex, home.path()).await;

    assert_eq!(report.removed_paths, 0);
    assert_eq!(report.failed_paths, 2);
    assert!(
        outside_session.exists(),
        "cleanup must not follow symlinked ancestors outside the managed home"
    );
}

#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn claude_stored_account_projects_credentials_for_dynamic_helper() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("claude-dynamic-helper-projection");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

    let account =
        ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Claude);
    let stored_credentials = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "sk-ant-oat01-stored",
            "refreshToken": "sk-ant-ort01-stored",
            "expiresAt": 4_102_444_800_000_u64,
            "scopes": ["user:inference"],
            "subscriptionType": "max"
        }
    });
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &stored_credentials,
        None,
        None,
    )
    .await
    .expect("stored Claude account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--account",
        "work",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::Account(Box::new(account)),
        )
        .await
        .expect("config builds and stored Claude credentials are copied");

    let env_map: std::collections::HashMap<String, String> =
        config.env_vars.iter().cloned().collect();
    let projected_path = env_map
        .get(CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV)
        .map(PathBuf::from)
        .expect("stored Claude account should be projected for dynamic helper setup");
    assert_eq!(
        projected_path,
        config.home_dir.join(".claude/.credentials.json")
    );
    assert_eq!(
        AgentStartArgs::selected_projected_claude_credential_path(&config),
        Some(projected_path.clone()),
        "remote preflight must recognize the production selected-account signal"
    );
    let copied_credentials: serde_json::Value = serde_json::from_slice(
        &tokio::fs::read(&projected_path)
            .await
            .expect("copied Claude credentials should exist"),
    )
    .expect("copied credentials should be valid JSON");
    assert_eq!(copied_credentials, stored_credentials);
}

/// The validated stored API-key projection is a configured launch
/// credential, while native OAuth (including mixed legacy files) is not.
/// This component test complements the real recorded Codex HTTP test; the
/// explicit-key cases test config precedence, not one-off admission.
#[tokio::test]
#[serial_test::serial(env)]
async fn test_codex_stored_account_api_key_preserves_auth_mode_and_explicit_precedence() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("codex-stored-account-api-key-precedence");
    let _failure_log = FailureLog(log.clone());
    let host_home = tempfile::TempDir::new().unwrap();
    let _host_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
    let _credential_override = EnvVarGuard::remove(CREDENTIALS_STORAGE_OVERRIDE_ENV);
    let _codex_home = EnvVarGuard::remove("CODEX_HOME");
    let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "ambient-openai-canary");
    let _codex_key = EnvVarGuard::set("CODEX_API_KEY", "ambient-codex-canary");
    let _key_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    for (name, payload, expected_key) in [
        (
            "api-key",
            json!({"OPENAI_API_KEY": "stored-api-key-canary"}),
            Some("stored-api-key-canary"),
        ),
        (
            "native-api-key",
            json!({"auth_mode": "apikey", "OPENAI_API_KEY": "stored-api-key-canary", "tokens": null}),
            Some("stored-api-key-canary"),
        ),
        (
            "oauth",
            json!({"auth_mode": "chatgpt", "tokens": {"access_token": "oauth-canary", "id_token": "id-canary"}}),
            None,
        ),
        (
            "incomplete-oauth",
            json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": "stored-api-key-canary"}),
            None,
        ),
        (
            "malformed-oauth",
            json!({"OPENAI_API_KEY": "stored-api-key-canary", "oauth": {"access_token": 7}}),
            None,
        ),
        (
            "malformed-tokens",
            json!({"OPENAI_API_KEY": "stored-api-key-canary", "tokens": "invalid"}),
            None,
        ),
        (
            "unknown-auth-mode",
            json!({"auth_mode": "future-auth-mode", "OPENAI_API_KEY": "stored-api-key-canary"}),
            None,
        ),
        (
            "mixed-oauth",
            json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": "test-api-key", "tokens": {"access_token": "oauth-canary", "id_token": "id-canary"}}),
            None,
        ),
        // A bare top-level `access_token` sits outside the `oauth`/`tokens`
        // containers the shape guard inspects, so the guard admits it and
        // credential extraction still yields an OAuth subscription token.
        // The auth-mode filter is the only control that stops that token
        // from being promoted to API-key authority.
        (
            "top-level-oauth-token",
            json!({"access_token": "oauth-canary"}),
            None,
        ),
    ] {
        for custom_endpoint in [false, true] {
            let isolated = tempfile::TempDir::new().unwrap();
            let _ah_home = EnvVarGuard::set_path("AH_HOME", isolated.path());
            let mut args = Wrapper::parse_from([
                "cmd",
                "--agent",
                "codex",
                "--account",
                name,
                "--non-interactive",
                "--cwd",
                isolated.path().to_str().unwrap(),
            ])
            .args;
            if custom_endpoint {
                args.llm_api = Some("http://127.0.0.1:52795/v1".into());
            }
            let storage = args.load_credentials_config().unwrap();
            let account = ah_credentials::Account::new(name.into(), AgentSoftware::Codex);
            let registry = ah_credentials::AccountRegistry::new(storage.clone());
            registry.add_account(account.clone()).await.unwrap();
            registry.save().await.unwrap();
            ah_credentials::storage::write_account_credentials(
                &storage, &account, &payload, None, None,
            )
            .await
            .unwrap();
            let credentials = ResolvedCredentials::Account(Box::new(account));
            let config = args.build_agent_config(AgentSoftware::Codex, &credentials).await.unwrap();
            assert!(
                config.api_key.as_deref() == expected_key,
                "stored auth mode lost; case={name} custom_endpoint={custom_endpoint}"
            );
            assert!(!config.api_key_is_placeholder);
            assert!(!config.copy_credentials);
            // Projecting a stored account must not choose a model: no model
            // was requested, so none is set (specs/Model-Selection.md).
            assert_eq!(
                config.model, None,
                "credential propagation must not choose a model; \
                 case={name} custom_endpoint={custom_endpoint}"
            );
            let projected: serde_json::Value = serde_json::from_slice(
                &std::fs::read(config.home_dir.join(".codex/auth.json")).unwrap(),
            )
            .unwrap();
            assert!(
                projected == payload,
                "native credential projection must remain intact"
            );

            // --llm-api-key is already deliberate configured authority at
            // this boundary; an account must not displace it. Proxy-issued
            // session keys use the same builder after account projection.
            args.llm_api_key = Some("explicit-configured-key-canary".into());
            let config = args.build_agent_config(AgentSoftware::Codex, &credentials).await.unwrap();
            assert!(config.api_key.as_deref() == Some("explicit-configured-key-canary"));
            assert!(!config.api_key_is_placeholder);
            append_test_log(
                &log,
                &format!(
                    "case={name} custom_endpoint={custom_endpoint}: native projection/auth mode and explicit key precedence verified"
                ),
            );
        }
    }
}

/// Verifies explicit API keys win over the custom-endpoint placeholder.
#[tokio::test]
#[serial_test::parallel(env)]
async fn custom_llm_api_key_wins_over_placeholder_credentials() {
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("custom-llm-api-key");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--llm-api",
        "http://127.0.0.1:52795/v1",
        "--llm-api-key",
        "explicit-api-key",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);

    let config = wrapper
        .args
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("config builds");

    assert_eq!(config.api_key.as_deref(), Some("explicit-api-key"));
}

/// Verifies explicit accounts still opt in to stored credentials with custom endpoints.
#[test]
#[serial_test::parallel(env)]
fn custom_llm_api_only_skips_implicit_stored_credentials() {
    let _log = create_test_log("custom-llm-api-skip-resolution");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let implicit = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--llm-api",
        "http://127.0.0.1:52795/v1",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);
    assert!(implicit.args.should_skip_stored_credentials_for_custom_llm_api());

    let explicit = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "work",
        "--llm-api",
        "http://127.0.0.1:52795/v1",
        "--prompt",
        "hello",
        "--non-interactive",
    ]);
    assert!(
        !explicit.args.should_skip_stored_credentials_for_custom_llm_api(),
        "explicit --account should still use stored credentials"
    );
}

/// The production Nix layout: the wrapper `<out>/bin/ah` (`AH_BIN`) execs
/// the binary in another store path, prepends `<out>/bin` to `PATH`, and the
/// user's profile links to `<out>/bin/ah`. The agent keeps the profile route
/// and loses `<out>/bin`, so after the host upgrades its `ah` is the host's
/// current one; without a profile route, the launch prepends its own
/// directory as before (issue
/// 2026-11-02-an-agent-session-keeps-calling-the-ah-it-was-launched-with-after-the-host-upgrades).
#[cfg(unix)]
#[test]
fn agent_path_reaches_ah_through_the_profile_not_a_pinned_store_path() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let make = |path: &Path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let out_bin = root.join("store-out").join("bin");
    let cli_bin = root.join("store-cli").join("bin");
    let other_out_bin = root.join("store-other-out").join("bin");
    make(&out_bin.join("ah"));
    make(&cli_bin.join("ah"));
    make(&other_out_bin.join("ah"));
    // ~/.nix-profile -> home-manager-path, whose bin/ah links to <out>/bin/ah.
    let hm_path = root.join("store-hm-path");
    std::fs::create_dir_all(hm_path.join("bin")).unwrap();
    symlink(out_bin.join("ah"), hm_path.join("bin").join("ah")).unwrap();
    let profile = root.join("profile");
    symlink(&hm_path, &profile).unwrap();
    let profile_bin = profile.join("bin");
    let exe = cli_bin.join("ah");
    let identity = out_bin.join("ah");
    let join = |dirs: &[&Path]| std::env::join_paths(dirs).unwrap();

    let path = join(&[&out_bin, &profile_bin, Path::new("/usr/bin")]);
    assert_eq!(
        path_reaching_ah_through_a_link(&path, &exe, Some(&identity)),
        Some(join(&[&profile_bin, Path::new("/usr/bin")])),
        "the pinned <out>/bin is dropped; the profile route stays"
    );
    let no_profile = join(&[&out_bin, Path::new("/usr/bin")]);
    assert_eq!(
        path_reaching_ah_through_a_link(&no_profile, &exe, Some(&identity)),
        None,
        "without a link to this build the launch prepends as before"
    );
    let other_build = join(&[&other_out_bin, Path::new("/usr/bin")]);
    assert_eq!(
        path_reaching_ah_through_a_link(&other_build, &exe, Some(&identity)),
        None
    );
}

/// Tests prepend_path_var deduplicates existing paths in LD_PRELOAD.
#[test]
#[serial_test::serial(env)]
fn prepend_path_var_dedupes() {
    let _env = crate::test_env::EnvSnapshot::take();
    let path = PathBuf::from("/tmp/libah_command_trace_shim.so");
    std::env::set_var(
        "LD_PRELOAD",
        "/tmp/other.so:/tmp/libah_command_trace_shim.so",
    );
    let merged = prepend_path_var("LD_PRELOAD", &path);
    assert_eq!(merged, "/tmp/other.so:/tmp/libah_command_trace_shim.so");
}

#[test]
#[serial_test::serial(env)]
fn raw_connect_redirect_env_reinjects_preload_for_agent_exec() {
    let _env = crate::test_env::EnvSnapshot::take();
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join(if cfg!(target_os = "macos") {
        "libah_command_trace_shim.dylib"
    } else {
        "libah_command_trace_shim.so"
    });
    std::fs::write(&shim, b"shim").unwrap();

    let _redirects = EnvVarGuard::set(
        "AH_CMDTRACE_CONNECT_REDIRECTS",
        "93.184.216.34:443=127.0.0.1:5555",
    );
    let _hosts = EnvVarGuard::set(
        "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS",
        "example.com:443=127.0.0.1:5555",
    );
    let _skip_count = EnvVarGuard::set(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV, "1");
    let _shim = EnvVarGuard::set_path(RAW_CONNECT_REDIRECT_SHIM_ENV, &shim);
    let _preload = EnvVarGuard::remove(native_preload_var());

    let config = propagate_raw_connect_redirect_env(AgentLaunchConfig::new(dir.path()));
    let env_map: std::collections::HashMap<String, String> =
        config.env_vars.iter().cloned().collect();

    assert_eq!(
        env_map.get("AH_CMDTRACE_CONNECT_REDIRECTS"),
        Some(&"93.184.216.34:443=127.0.0.1:5555".to_string())
    );
    assert_eq!(
        env_map.get("AH_CMDTRACE_CONNECT_REDIRECT_HOSTS"),
        Some(&"example.com:443=127.0.0.1:5555".to_string())
    );
    // Propagation is never scoped to the immediate child, on any platform:
    // the propagation hooks protect the images that cannot take the shim
    // (specs/Command-Execution-Tracing.md § 7).
    assert_eq!(env_map.get("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION"), None);
    assert_eq!(env_map.get("AH_CMDTRACE_HIDE_PRELOAD_ENV"), None);
    assert_eq!(env_map.get(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV), None);
    assert_eq!(
        env_map.get(native_preload_var()),
        Some(&shim.to_string_lossy().into_owned())
    );
}

/// Verifies find_command_trace_shim prefers AH_CMDTRACE_SHIM_PATH override.
#[test]
#[serial_test::serial(env)]
fn find_shim_prefers_override() {
    let _env = crate::test_env::EnvSnapshot::take();
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("libah_command_trace_shim.so");
    std::fs::write(&shim, b"shim").unwrap();
    let prev = std::env::var("AH_CMDTRACE_SHIM_PATH").ok();
    std::env::set_var("AH_CMDTRACE_SHIM_PATH", shim.to_string_lossy().to_string());

    let found = super::find_command_trace_shim();
    assert_eq!(found.as_deref(), Some(shim.as_path()));

    if let Some(v) = prev {
        std::env::set_var("AH_CMDTRACE_SHIM_PATH", v);
    } else {
        std::env::remove_var("AH_CMDTRACE_SHIM_PATH");
    }
}

/// Tests MCP config path with tilde expands to home directory.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_mcp_config_tilde_expansion() {
    use super::super::account_resolution::ResolvedCredentials;

    // Create a temporary MCP config file in home directory
    let home = dirs::home_dir().expect("Home directory should be available in tests");
    let test_file = home.join("test_mcp_config_tilde.json");

    let mcp_config = r#"{
  "mcpServers": {
"test": {
  "type": "http",
  "url": "http://localhost:8080",
  "timeout": 30000
}
  }
}"#;
    std::fs::write(&test_file, mcp_config).expect("Failed to write test config");

    // Manually construct AgentStartArgs with minimal fields
    let args = AgentStartArgs {
        session_state_dir: None,
        agent: AgentSoftware::Claude,
        account: None,
        account_hint: None,
        accounts_strategy: None,
        non_interactive: false,
        branch: None,
        executor: None,
        requires: Vec::new(),
        server: None,
        attach: false,
        attach_split: None,
        role: None,
        labels: Vec::new(),
        prompt_snapshot: None,
        resolved_prompt: Default::default(),
        output_format: OutputFormat::Text,
        agent_ui_style: AgentUiStyle::Native,
        strict_output_spec: false,
        llm_api: None,
        llm_api_key: None,
        llm_api_proxy_url: None,
        wait_out_session_limit_up_to: None,
        working_copy: WorkingCopyMode::Isolated,
        fs_snapshots: FsSnapshotsType::Auto,
        continuous_snapshots: None,
        home_isolation: HomeIsolationMode::Isolated,
        cwd: None,
        collect_output_files: Vec::new(),
        resume_session_file: None,
        resume_recover_cwd: None,
        seed_dir: None,
        secret_shield_off: None,
        acp_agent_cmd: None,
        from_snapshot: None,
        starting_point: None,
        sandbox_selection: crate::sandbox_selection::SandboxSelectionArgs::disabled(),
        sandbox_overrides: Default::default(),
        resolved_sandbox: None,
        sandbox_settings: Default::default(),
        sandbox_config: None,
        seccomp: None,
        seccomp_debug: None,
        allow_web_search: false,
        model: None,
        codex_model: None,
        copilot_model: None,
        claude_model: None,
        gemini_model: None,
        grok_model: None,
        muse_model: None,
        zcode_model: None,
        minimax_code_model: None,
        prompt: Some("test".to_string()),
        agent_flags: None,
        mcp_config: Some(PathBuf::from("~/test_mcp_config_tilde.json")),
        task_manager_socket: None,
        session_id: None,
        task_executor: TaskExecutorEngine::Native,
        auto_answer: None,
        auto_answer_timing: None,
        nodejs_interpreter: "auto".to_string(),
        vm_orchestrator: "auto".to_string(),
        vm_guest_os: "auto".to_string(),
        aws_doctor: Default::default(),
        vm_name: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        use_desktop_skill: false,
        print_launch_secret_needs: false,
        show_agent_config: false,
        with_extras: Vec::new(),
        without_extras: Vec::new(),
        role_with_extras: Vec::new(),
        role_without_extras: Vec::new(),
        data_sources: Vec::new(),
        data_sources_write: Vec::new(),
        directory_exposure: Default::default(),
        ah_lib: ah_lib_loader::AhLib::default(),
        extra_mcp_servers: vec![],
        monitor_bootstrap: None,
        manager_feed: None,
        acp_stdio: false,
        prefix_normalization: None,
        launch_affinity: Default::default(),
        proxy_note: None,
        agent_config_probed_version: Default::default(),
        agent_config_session_dir: Default::default(),
        #[cfg(target_os = "linux")]
        granted_paths: Default::default(),
        agent_config_experiment_flag: Default::default(),
        launch_prompt_recorder: None,
        notification_section_follow_up: None,
        adopted_session_row: None,
        launch_stop_signals: None,
        remote_llm_proxy: None,
        description: None,
        passthrough_args: Vec::new(),
        no_record: true,
        no_monitoring: false,
        no_viewer: false,
        allowed_sudo_commands: None,
        allow_dynamic_sudo: false,
        sudo_run_as: None,
        no_sudo_daemon: false,
        allow_dynamic_domains: false,
        priority: None,
        allowed_tools: None,
        read_only_workspace: false,
        mount_ro: Vec::new(),
    };

    let result = args
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await;

    // Clean up
    std::fs::remove_file(&test_file).ok();

    // Verify the config loaded successfully
    assert!(
        result.is_ok(),
        "Should successfully load config with tilde path: {:?}",
        result.err()
    );
    let config = result.unwrap();
    assert_eq!(
        config.mcp_servers.len(),
        1,
        "Should have loaded 1 MCP server"
    );
    assert_eq!(config.mcp_servers[0].name, "test");
}

/// Tests MCP config with absolute path loads servers correctly.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_mcp_config_absolute_path() {
    use super::super::account_resolution::ResolvedCredentials;
    use std::io::Write;
    use tempfile::NamedTempFile;

    // Create a temporary MCP config file
    let mut temp_file = NamedTempFile::new().expect("Failed to create temp file");
    let mcp_config = r#"{
  "mcpServers": {
"test": {
  "type": "stdio",
  "command": "node",
  "args": ["server.js"]
}
  }
}"#;
    temp_file
        .write_all(mcp_config.as_bytes())
        .expect("Failed to write to temp file");
    temp_file.flush().expect("Failed to flush temp file");

    let config_path = temp_file.path().to_path_buf();

    // Manually construct AgentStartArgs with minimal fields
    let args = AgentStartArgs {
        session_state_dir: None,
        agent: AgentSoftware::Claude,
        account: None,
        account_hint: None,
        accounts_strategy: None,
        non_interactive: false,
        branch: None,
        executor: None,
        requires: Vec::new(),
        server: None,
        attach: false,
        attach_split: None,
        role: None,
        labels: Vec::new(),
        prompt_snapshot: None,
        resolved_prompt: Default::default(),
        output_format: OutputFormat::Text,
        agent_ui_style: AgentUiStyle::Native,
        strict_output_spec: false,
        llm_api: None,
        llm_api_key: None,
        llm_api_proxy_url: None,
        wait_out_session_limit_up_to: None,
        working_copy: WorkingCopyMode::Isolated,
        fs_snapshots: FsSnapshotsType::Auto,
        continuous_snapshots: None,
        home_isolation: HomeIsolationMode::Isolated,
        cwd: None,
        collect_output_files: Vec::new(),
        resume_session_file: None,
        resume_recover_cwd: None,
        seed_dir: None,
        secret_shield_off: None,
        acp_agent_cmd: None,
        from_snapshot: None,
        starting_point: None,
        sandbox_selection: crate::sandbox_selection::SandboxSelectionArgs::disabled(),
        sandbox_overrides: Default::default(),
        resolved_sandbox: None,
        sandbox_settings: Default::default(),
        sandbox_config: None,
        seccomp: None,
        seccomp_debug: None,
        allow_web_search: false,
        model: None,
        codex_model: None,
        copilot_model: None,
        claude_model: None,
        gemini_model: None,
        grok_model: None,
        muse_model: None,
        zcode_model: None,
        minimax_code_model: None,
        prompt: Some("test".to_string()),
        agent_flags: None,
        mcp_config: Some(config_path),
        task_manager_socket: None,
        session_id: None,
        task_executor: TaskExecutorEngine::Native,
        auto_answer: None,
        auto_answer_timing: None,
        nodejs_interpreter: "auto".to_string(),
        vm_orchestrator: "auto".to_string(),
        vm_guest_os: "auto".to_string(),
        aws_doctor: Default::default(),
        vm_name: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        use_desktop_skill: false,
        print_launch_secret_needs: false,
        show_agent_config: false,
        with_extras: Vec::new(),
        without_extras: Vec::new(),
        role_with_extras: Vec::new(),
        role_without_extras: Vec::new(),
        data_sources: Vec::new(),
        data_sources_write: Vec::new(),
        directory_exposure: Default::default(),
        ah_lib: ah_lib_loader::AhLib::default(),
        extra_mcp_servers: vec![],
        monitor_bootstrap: None,
        manager_feed: None,
        acp_stdio: false,
        prefix_normalization: None,
        launch_affinity: Default::default(),
        proxy_note: None,
        agent_config_probed_version: Default::default(),
        agent_config_session_dir: Default::default(),
        #[cfg(target_os = "linux")]
        granted_paths: Default::default(),
        agent_config_experiment_flag: Default::default(),
        launch_prompt_recorder: None,
        notification_section_follow_up: None,
        adopted_session_row: None,
        launch_stop_signals: None,
        remote_llm_proxy: None,
        description: None,
        passthrough_args: Vec::new(),
        no_record: true,
        no_monitoring: false,
        no_viewer: false,
        allowed_sudo_commands: None,
        allow_dynamic_sudo: false,
        sudo_run_as: None,
        no_sudo_daemon: false,
        allow_dynamic_domains: false,
        priority: None,
        allowed_tools: None,
        read_only_workspace: false,
        mount_ro: Vec::new(),
    };

    let result = args
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await;

    // Verify the config loaded successfully
    assert!(
        result.is_ok(),
        "Should successfully load config with absolute path: {:?}",
        result.err()
    );
    let config = result.unwrap();
    assert_eq!(
        config.mcp_servers.len(),
        1,
        "Should have loaded 1 MCP server"
    );
    assert_eq!(config.mcp_servers[0].name, "test");
    assert_eq!(config.mcp_servers[0].command, Some("node".to_string()));
}

/// RawAcpMessage events are intentionally NOT re-classified into Status events by
/// `task_event_to_session_event`. The ACP bridge emits authoritative Status events
/// via prompt response matching and translation. Re-parsing raw JSON here with
/// recursive scanning could find false `stopReason` values in content blocks.
#[test]
#[serial_test::parallel(env)]
fn raw_acp_message_is_not_re_classified_as_status() {
    // end_turn stop reason — previously mapped to Paused, now returns None.
    let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
        raw_json: serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "stopReason": "end_turn"
                }
            }
        })
        .to_string(),
        method: Some("session/update".to_string()),
        session_id: Some("sess-1".to_string()),
        ts: chrono::Utc::now(),
    };
    assert!(
        task_event_to_session_event("sess-1", &event).is_none(),
        "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
    );

    // cancelled stop reason — previously mapped to Cancelled, now returns None.
    let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
        raw_json: serde_json::json!({
            "result": {
                "stopReason": "cancelled"
            }
        })
        .to_string(),
        method: None,
        session_id: Some("sess-1".to_string()),
        ts: chrono::Utc::now(),
    };
    assert!(
        task_event_to_session_event("sess-1", &event).is_none(),
        "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
    );

    // session_complete update — previously mapped to Paused, now returns None.
    let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
        raw_json: serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-1",
                "update": {
                    "sessionUpdate": "session_complete"
                }
            }
        })
        .to_string(),
        method: Some("session/update".to_string()),
        session_id: Some("sess-1".to_string()),
        ts: chrono::Utc::now(),
    };
    assert!(
        task_event_to_session_event("sess-1", &event).is_none(),
        "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
    );

    // Prompt answer without stop reason — previously mapped to Paused, now returns None.
    let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
        raw_json: serde_json::json!({
            "jsonrpc": "2.0",
            "id": "req-1",
            "result": {
                "content": [
                    {
                        "type": "text",
                        "text": "All set. I completed the requested change."
                    }
                ]
            }
        })
        .to_string(),
        method: None,
        session_id: Some("sess-1".to_string()),
        ts: chrono::Utc::now(),
    };
    assert!(
        task_event_to_session_event("sess-1", &event).is_none(),
        "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
    );
}

/// The deprecated `raw_acp_terminal_session_status` classification function still works
/// correctly in isolation — these tests verify the helper for reference.
#[test]
#[serial_test::parallel(env)]
fn raw_acp_terminal_session_status_helper_still_classifies_correctly() {
    // end_turn → Paused
    assert_eq!(
        raw_acp_terminal_session_status(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "update": { "stopReason": "end_turn" } }
            })
            .to_string(),
            Some("session/update"),
        ),
        Some(ah_rest_api_contract::types::SessionStatus::Paused),
    );

    // cancelled → Cancelled
    assert_eq!(
        raw_acp_terminal_session_status(
            &serde_json::json!({ "result": { "stopReason": "cancelled" } }).to_string(),
            None,
        ),
        Some(ah_rest_api_contract::types::SessionStatus::Cancelled),
    );

    // tool_use → None (non-terminal)
    assert_eq!(
        raw_acp_terminal_session_status(
            &serde_json::json!({
                "method": "session/update",
                "params": { "update": { "stopReason": "tool_use" } }
            })
            .to_string(),
            Some("session/update"),
        ),
        None,
    );
}

// =========================================================================
// Task Executor CLI Parsing Tests
// =========================================================================

/// Tests --task-executor CLI flag parses native value correctly.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_cli_parsing_native() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--task-executor",
        "native",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::Native);
}

/// Tests --task-executor CLI flag parses agent-harbor value correctly.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_cli_parsing_agent_harbor() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--task-executor",
        "agent-harbor",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::AgentHarbor);
}

/// Tests --task-executor defaults to native when not specified.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_cli_default() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::Native);
}

/// Tests the documented --allow-vms sandbox flag parses for legacy agent start.
#[test]
#[serial_test::parallel(env)]
fn test_allow_vms_cli_parsing() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--sandbox",
        "--allow-vms",
        "false",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.sandbox_overrides.allow_vms, Some(false));
}

/// Tests --nodejs-interpreter CLI flag parses auto value correctly.
#[test]
#[serial_test::parallel(env)]
fn test_nodejs_interpreter_cli_parsing_auto() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--nodejs-interpreter",
        "auto",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.nodejs_interpreter, "auto");
    let config = wrapper.args.build_task_executor_config().unwrap();
    assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Auto);
}

/// Tests --nodejs-interpreter CLI flag parses electron value correctly.
#[test]
#[serial_test::parallel(env)]
fn test_nodejs_interpreter_cli_parsing_electron() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--nodejs-interpreter",
        "electron",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.nodejs_interpreter, "electron");
    let config = wrapper.args.build_task_executor_config().unwrap();
    assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Electron);
}

/// Tests --nodejs-interpreter CLI flag parses custom path correctly.
#[test]
#[serial_test::parallel(env)]
fn test_nodejs_interpreter_cli_parsing_path() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--nodejs-interpreter",
        "/usr/local/bin/node",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.nodejs_interpreter, "/usr/local/bin/node");
    let config = wrapper.args.build_task_executor_config().unwrap();
    assert_eq!(
        config.nodejs_interpreter,
        NodejsInterpreter::Path(PathBuf::from("/usr/local/bin/node"))
    );
}

/// Tests --nodejs-interpreter defaults to auto when not specified.
#[test]
#[serial_test::parallel(env)]
fn test_nodejs_interpreter_cli_default() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    assert_eq!(wrapper.args.nodejs_interpreter, "auto");
    let config = wrapper.args.build_task_executor_config().unwrap();
    assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Auto);
}

// =========================================================================
// Task Executor Validation Tests
// =========================================================================

/// Tests validation warns when nodejs-interpreter is set with native executor.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_validation_warning_nodejs_with_native() {
    let config = TaskExecutorConfig {
        task_executor: TaskExecutorEngine::Native,
        nodejs_interpreter: NodejsInterpreter::Electron,
    };

    let result = config.validate();
    assert!(result.is_ok());
    let warnings = result.unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("ignored when --task-executor is 'native'"));
}

/// Tests validation passes with agent-harbor executor and nodejs-interpreter.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_validation_valid_agent_harbor() {
    let config = TaskExecutorConfig {
        task_executor: TaskExecutorEngine::AgentHarbor,
        nodejs_interpreter: NodejsInterpreter::Electron,
    };

    let result = config.validate();
    assert!(result.is_ok());
    let warnings = result.unwrap();
    assert!(warnings.is_empty());
}

/// Tests validation passes with native executor and auto interpreter (no warning).
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_validation_native_auto() {
    let config = TaskExecutorConfig {
        task_executor: TaskExecutorEngine::Native,
        nodejs_interpreter: NodejsInterpreter::Auto,
    };

    let result = config.validate();
    assert!(result.is_ok());
    let warnings = result.unwrap();
    assert!(warnings.is_empty());
}

/// Tests validation fails when custom path does not exist.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_validation_invalid_path() {
    let config = TaskExecutorConfig {
        task_executor: TaskExecutorEngine::AgentHarbor,
        nodejs_interpreter: NodejsInterpreter::Path(PathBuf::from("/nonexistent/path/to/node")),
    };

    let result = config.validate();
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("does not exist"));
}

// =========================================================================
// Task Executor Configuration Building Tests
// =========================================================================

/// Tests task_executor_config() builds correct configuration from CLI args.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_config_building() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let wrapper = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--task-executor",
        "agent-harbor",
        "--nodejs-interpreter",
        "electron",
        "--prompt",
        "test",
        "--non-interactive",
    ]);

    let config = wrapper.args.task_executor_config().unwrap();
    assert_eq!(config.task_executor, TaskExecutorEngine::AgentHarbor);
    assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Electron);
    assert!(config.nodejs_interpreter_is_relevant());
}

/// Tests TaskExecutorEngine display names are correct.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_engine_display() {
    assert_eq!(TaskExecutorEngine::Native.display_name(), "Native");
    assert_eq!(
        TaskExecutorEngine::AgentHarbor.display_name(),
        "Agent Harbor"
    );
    assert_eq!(TaskExecutorEngine::Native.to_string(), "native");
    assert_eq!(TaskExecutorEngine::AgentHarbor.to_string(), "agent-harbor");
}

/// Tests NodejsInterpreter display format is correct.
#[test]
#[serial_test::parallel(env)]
fn test_nodejs_interpreter_display() {
    assert_eq!(NodejsInterpreter::Auto.to_string(), "auto");
    assert_eq!(NodejsInterpreter::Electron.to_string(), "electron");
    assert_eq!(
        NodejsInterpreter::Path(PathBuf::from("/usr/bin/node")).to_string(),
        "/usr/bin/node"
    );
}

/// Tests TaskExecutorEngine::uses_loop_driver() returns correct values.
#[test]
#[serial_test::parallel(env)]
fn test_task_executor_uses_loop_driver() {
    assert!(!TaskExecutorEngine::Native.uses_loop_driver());
    assert!(TaskExecutorEngine::AgentHarbor.uses_loop_driver());
}

/// Tests NodejsInterpreter helper methods.
#[test]
#[serial_test::parallel(env)]
fn test_nodejs_interpreter_helpers() {
    assert!(NodejsInterpreter::Auto.is_auto());
    assert!(!NodejsInterpreter::Electron.is_auto());

    assert!(NodejsInterpreter::Electron.is_electron());
    assert!(!NodejsInterpreter::Auto.is_electron());

    let path_interp = NodejsInterpreter::Path(PathBuf::from("/usr/bin/node"));
    assert!(path_interp.is_path());
    assert!(!NodejsInterpreter::Auto.is_path());

    assert_eq!(
        path_interp.as_path(),
        Some(std::path::Path::new("/usr/bin/node"))
    );
    assert_eq!(NodejsInterpreter::Auto.as_path(), None);
}

/// A launch whose session-row registration **failed** still installed its
/// stop-signal handling before it tried, and that handling acts on a stop
/// signal by itself (ending the launch by it) until it is taken over. A
/// launch that re-runs itself — the `--sandbox` relaunch, a branch-view
/// re-run — takes it over first (`AgentStartArgs::take_launch_stop_signals`),
/// so that its own handling stops the scope or tears down the view before the
/// launch ends. It used to reach the handling only through the row, so with
/// no row the watcher kept acting and a `SIGTERM` killed the launch halfway.
///
/// Through the real handoff (`LaunchAdoption::after_registration` with no
/// row, `hand_to`), a real `SIGTERM` to this process: the re-run site gets the
/// handling, the signal arrives in its receiver, and this process lives.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_launch_whose_row_registration_failed_hands_its_stop_signals_to_its_re_run() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut args = Wrapper::parse_from(["cmd", "--agent", "claude"]).args;
    let pending = crate::agent::launch_wait::PendingStopSignals::install().expect("install");
    let adoption = crate::session_priority::LaunchAdoption::after_registration(Some(pending), None);
    adoption.hand_to(&mut args);
    assert!(
        args.adopted_session_row.is_none(),
        "vacuity: the registration failed, so there is no row"
    );
    let mut taken = args
        .take_launch_stop_signals()
        .await
        .expect("the re-run site takes the handling over with no row");
    assert!(
        args.take_launch_stop_signals().await.is_none(),
        "handed over once"
    );
    // SAFETY: a plain signal to this process (nextest runs each test in one
    // of its own), whose stop signals are handled.
    unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
    let received = tokio::time::timeout(std::time::Duration::from_secs(10), taken.signals.recv())
        .await
        .expect("a record in time")
        .expect("the listener runs");
    assert_eq!(
        received.signal,
        libc::SIGTERM,
        "the re-run site has the signal; the watcher did not end the launch"
    );
}

/// The record of the command supervisor's tree-wide stops a launch is named
/// on macOS (`ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV`) is read
/// when the launch installs its stop-signal handling and scrubbed before the
/// agent starts: a stop recorded for the launch is not the agent's, and the
/// agent's own launches run under no such supervisor. Through the production
/// scrub, with a value the supervisor exports.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn test_the_tree_stop_record_is_scrubbed_before_the_agent_starts() {
    const RECORD: &str = "/tmp/ah-tree-stops-test/stops";
    let _env = crate::test_env::EnvSnapshot::take();
    let _record = EnvVarGuard::set(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV, RECORD);
    assert_eq!(
        ah_proc_contain::tree_stops::tree_stop_record().as_deref(),
        Some(std::path::Path::new(RECORD)),
        "vacuity: the launch reads the record of the supervisor it runs under"
    );
    scrub_internal_env_vars();
    assert_eq!(
        std::env::var_os(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV),
        None,
        "the record's name does not reach the agent"
    );
    assert_eq!(
        launch_tree_stop_record(),
        Some(std::path::Path::new(RECORD)),
        "the launch still knows it after the scrub: its stand-in and its wait read it then"
    );
}

/// The record of the supervisor a launch runs under is named to the
/// request-capture wrapper it starts, which forwards stops to the agent and
/// must tell the supervisor's tree-wide stop apart too; never to the agent
/// itself, whose own launches run under no such supervisor; and to nothing
/// when the launch runs under none.
///
/// @tag unit
/// @spec specs/LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs
#[cfg(unix)]
#[test]
fn test_the_tree_stop_record_is_named_to_the_capture_wrapper_only() {
    const RECORD: &str = "/tmp/ah-tree-stops-test/stops";
    let named = |command: &std::process::Command| {
        command
            .get_envs()
            .find(|(key, _)| {
                *key == std::ffi::OsStr::new(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV)
            })
            .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
    };
    let record = Some(std::path::Path::new(RECORD));
    let mut wrapper = std::process::Command::new("/opt/ah/bin/llm-api-proxy");
    wrapper.args([
        "raw-tls-mitm-launch",
        "--inherit-child-stdio",
        "--",
        "claude",
    ]);
    name_tree_stop_record_to_capture_wrapper(&mut wrapper, record);
    assert_eq!(
        named(&wrapper).as_deref(),
        Some(RECORD),
        "the wrapper is named it"
    );

    let mut agent = std::process::Command::new("claude");
    agent.args(["--print", "hi"]);
    name_tree_stop_record_to_capture_wrapper(&mut agent, record);
    assert_eq!(named(&agent), None, "the agent is not");

    let mut unsupervised = std::process::Command::new("/opt/ah/bin/llm-api-proxy");
    unsupervised.args(["raw-tls-mitm-launch", "--", "claude"]);
    name_tree_stop_record_to_capture_wrapper(&mut unsupervised, None);
    assert_eq!(
        named(&unsupervised),
        None,
        "nothing is named without a supervisor"
    );
}

/// DS-159: `run()` scrubs AH-internal environment variables so they don't
/// leak to agent-spawned child processes.
///
/// The cleanup code runs early in `run()` right after argument validation.
/// This test verifies that `scrub_internal_env_vars()` actually removes
/// task/session socket variables plus daemon identity and REST port
/// variables from the environment, and that `INTERNAL_ENV_VARS` covers the
/// known campaign-hijack variables.
#[test]
#[serial_test::serial(env)]
fn agent_start_removes_internal_env_vars() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = tempfile::tempfile().expect("create isolated agent-start test log");

    let sentinel = "ds159-test-sentinel";

    // Save originals, set sentinels.
    let originals: Vec<Option<String>> = INTERNAL_ENV_VARS
        .iter()
        .map(|v| {
            let orig = std::env::var(v).ok();
            std::env::set_var(v, sentinel);
            orig
        })
        .collect();
    let preserved_vars = [
        "AH_REQUEST_CAPTURE",
        "AH_VM_SESSION_LAUNCH_URL",
        "AH_FLEET_URL",
        // The fork capability, and the distinction is the point of listing
        // it here. Every other `AH_*` the substrate uses to find its own
        // state is scrubbed so an untrusted agent cannot reach it by name;
        // this one is a *capability* bound for that agent, and handing it
        // over is the whole reason it exists. Adding it to
        // `INTERNAL_ENV_VARS` would silently remove the agent's only route
        // to its own timeline, so the decision is pinned rather than left
        // to a comment (agentic-UX M10).
        crate::session_fork::ENV_SESSION_FORK_SOCKET,
        // The session's tenant: the in-session notification readers resolve
        // the session within it, and a tenancy claim is deliberately never a
        // flag, so the environment is its only carrier.
        "AH_TENANT_ID",
    ];
    let preserved_originals: Vec<Option<String>> =
        preserved_vars.iter().map(|var| std::env::var(var).ok()).collect();
    for var in preserved_vars {
        std::env::set_var(var, sentinel);
    }

    // Call the PRODUCTION cleanup function (not a reimplementation).
    scrub_internal_env_vars();

    // Verify all vars from INTERNAL_ENV_VARS are removed.
    for var in INTERNAL_ENV_VARS {
        assert!(
            std::env::var(var).is_err(),
            "{var} must be removed from the environment after scrub_internal_env_vars()"
        );
    }

    // Also verify the constant covers the specific vars from
    // DS-159/DS-162/DS-167.
    let expected = [
        "AH_DAEMON_CONTROL_SOCK",
        "AH_DAEMON_DB_PATH",
        "AH_DAEMON_PID_FILE",
        "AH_HOME",
        PRESERVE_NATIVE_SESSION_FILES_ENV,
        "AH_REST_PORT",
        "AH_SERVER_PORT",
        "AH_SOCKET_DIR",
        "AH_TASK_MANAGER_SOCKET",
        "AH_SESSION_ID",
        "AH_TMUX_SOCKET",
        // A notification hook binding inherited from an enclosing launch
        // would drain that launch's queue.
        ah_agents::notification_capability::BOUND_SESSION_ENV,
        ah_agents::notification_capability::BOUND_DATABASE_ENV,
        ah_agents::notification_capability::BOUND_TENANT_ENV,
        ah_agents::notification_capability::BOUND_ENDPOINT_ENV,
        // A drain endpoint handed down by an enclosing `ah sandbox` is read
        // before the scrub and reaches the agent only through its hook
        // binding; a session declaration must not make the agent's own `ah
        // sandbox` runs host endpoints implicitly.
        crate::notification_drain::ENV_NOTIFICATION_DRAIN_SOCKET,
        crate::notification_drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
        crate::notification_drain::ENV_SANDBOX_SESSION_ID,
        // SDS7: the daemon's data-source grant is a launch input, never the
        // agent's (a nested launch must not inherit the enclosing grant).
        crate::agent::data_source_grant::DATA_SOURCE_GRANT_ENV,
    ];
    for var in &expected {
        assert!(
            INTERNAL_ENV_VARS.contains(var),
            "INTERNAL_ENV_VARS must include {var}"
        );
    }
    for var in preserved_vars {
        assert_eq!(
            std::env::var(var).ok().as_deref(),
            Some(sentinel),
            "scrub_internal_env_vars must preserve {var}"
        );
    }

    // Restore originals.
    for (var, orig) in INTERNAL_ENV_VARS.iter().zip(originals.iter()) {
        if let Some(v) = orig {
            std::env::set_var(var, v);
        }
    }
    for (var, original) in preserved_vars.iter().zip(preserved_originals.iter()) {
        if let Some(v) = original {
            std::env::set_var(var, v);
        } else {
            std::env::remove_var(var);
        }
    }
}

#[test]
#[serial_test::serial(env)]
fn acp_socket_forwarding_requires_direct_socket_opt_in() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _direct = EnvVarGuard::remove("AH_TASK_MANAGER_DIRECT_SOCKET");
    assert!(
        !should_use_acp_socket_forwarding(AgentSoftware::Acp, true, false),
        "recorded ACP launches inherit AH_TASK_MANAGER_SOCKET but route through the daemon unless direct socket mode is requested"
    );

    let _direct = EnvVarGuard::set("AH_TASK_MANAGER_DIRECT_SOCKET", "1");
    assert!(
        should_use_acp_socket_forwarding(AgentSoftware::Acp, true, false),
        "LocalTaskHarness-style ACP launches can still opt into the direct socket forwarder"
    );
    assert!(
        !should_use_acp_socket_forwarding(AgentSoftware::Acp, true, true),
        "sandboxed ACP launches keep the sandbox-managed path"
    );
    assert!(
        !should_use_acp_socket_forwarding(AgentSoftware::Codex, true, false),
        "native launchers must not be routed through the ACP forwarder"
    );
    assert!(
        !should_use_acp_socket_forwarding(AgentSoftware::Acp, false, false),
        "ACP launches without a task-manager socket can use the normal exec path"
    );
}

/// A recorded ACP launch gets the direct task-manager route only for the
/// daemon's own socket — including one that does not exist yet (a cold daemon
/// the recorder is still spawning) or that is spelled through another path —
/// and never for another owner's socket such as the ephemeral one a local
/// `ah task create` removes when it exits.
///
/// Before the fix every recorded ACP launch got the route, so the local
/// `ah task create` case below asserted `false` and failed.
///
/// @tag acp
/// @tag recorder
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn recorded_acp_direct_route_targets_only_the_daemon_task_manager_socket() {
    let log = create_test_log("recorded-acp-direct-route");
    let sockets = tempfile::tempdir().expect("socket dir");
    let daemon = sockets.path().join("task-manager.sock");
    let advertised = sockets.path().join("custom-daemon.sock");
    let local_task_create = sockets.path().join(format!("tm-{}-0.sock", std::process::id()));
    let alias = tempfile::tempdir().expect("alias dir");
    let aliased_dir = alias.path().join("sockets-link");
    std::os::unix::fs::symlink(sockets.path(), &aliased_dir).expect("symlink the socket dir");
    let candidates = vec![daemon.clone(), advertised.clone()];
    let decide = |agent, from_recorder, socket: Option<&Path>| {
        let decision =
            recorded_acp_requests_direct_route(agent, from_recorder, socket, &candidates);
        std::fs::write(
            &log,
            format!(
                "{}{agent:?} from_recorder={from_recorder} socket={socket:?} -> {decision}\n",
                std::fs::read_to_string(&log).unwrap_or_default()
            ),
        )
        .expect("write the test log");
        decision
    };

    assert!(
        !daemon.exists(),
        "the daemon socket is not bound yet, as on a cold start"
    );
    assert!(
        decide(AgentSoftware::Acp, true, Some(&daemon)),
        "the daemon's default socket gets the route even before it exists; log: {}",
        log.display()
    );
    assert!(
        decide(AgentSoftware::Acp, true, Some(&advertised)),
        "a socket the daemon's PID file advertises gets the route; log: {}",
        log.display()
    );
    assert!(
        decide(
            AgentSoftware::Acp,
            true,
            Some(&aliased_dir.join("task-manager.sock"))
        ),
        "another spelling of the daemon's socket is the same socket; log: {}",
        log.display()
    );
    assert!(
        !decide(AgentSoftware::Acp, true, Some(&local_task_create)),
        "a local `ah task create` socket is not the daemon's and gets no direct route to \
         itself; log: {}",
        log.display()
    );
    assert!(
        !decide(AgentSoftware::Acp, false, Some(&daemon)),
        "a socket the launch was given itself, not by a recorder, is not a recorded route"
    );
    assert!(
        !decide(AgentSoftware::Claude, true, Some(&daemon)),
        "only the Harbor ACP wrapper consumes the route"
    );
    assert!(!decide(AgentSoftware::Acp, true, None));
}

/// The event route a recorded ACP launch reports — and applies — is the one
/// it gets: a caller's explicit direct route stays direct (the REST executor
/// owns that socket, so no daemon is named), a recorder socket that is the
/// daemon's gets the direct route naming its daemon, any other recorder
/// socket gets the direct route to the daemon's own socket in its place, and
/// only a daemon that advertises no socket leaves the daemon-client route, to
/// this launch's daemon, both of whose coordinates it names.
///
/// Before this distinction the launch logged "keeps the daemon-client event
/// route" for a REST-executor launch whose route stayed direct. Before the
/// daemon's own socket replaced the recorder's other one, such a launch kept
/// the daemon-client route: resolved after the `AH_HOME` scrub it reported
/// to (and started) the default daemon of the wrapper's `HOME`, and pointed
/// at the launch's daemon it was a second sequenced producer of the session
/// whose frames the daemon dropped as replays.
///
/// @tag acp
/// @tag recorder
/// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
#[test]
#[serial_test::parallel(env)]
fn recorded_acp_event_route_reports_an_explicit_direct_route_as_direct() {
    let log = create_test_log("recorded-acp-event-route");
    let pid_file = PathBuf::from("/run/ah/server.pid");
    let control_sock = PathBuf::from("/run/ah/control.sock");
    let daemon_socket = PathBuf::from("/run/ah/task-manager.sock");
    let route = |caller_requested, adds_route, known_socket: bool| {
        recorded_acp_event_route(
            caller_requested,
            adds_route,
            pid_file.clone(),
            control_sock.clone(),
            &DaemonTaskManagerSockets {
                candidates: vec![daemon_socket.clone()],
                own_socket: known_socket.then(|| daemon_socket.clone()),
                observed: true,
            },
        )
    };
    let mut lines = Vec::new();
    for caller_requested in [true, false] {
        for adds_route in [true, false] {
            for known_socket in [true, false] {
                lines.push(format!(
                    "caller_requested={caller_requested} adds_route={adds_route} \
                     known_socket={known_socket} -> {:?}",
                    route(caller_requested, adds_route, known_socket)
                ));
            }
        }
    }
    std::fs::write(&log, lines.join("\n")).expect("write the test log");

    for adds_route in [false, true] {
        for known_socket in [false, true] {
            assert_eq!(
                route(true, adds_route, known_socket),
                RecordedAcpEventRoute::DirectAsRequested,
                "a caller's direct route is neither replaced nor reported as daemon-client; \
                 log: {}",
                log.display()
            );
        }
    }
    for known_socket in [false, true] {
        assert_eq!(
            route(false, true, known_socket),
            RecordedAcpEventRoute::DirectToDaemon {
                daemon_pid_file: pid_file.clone(),
                daemon_observed: true,
            },
            "log: {}",
            log.display()
        );
    }
    assert_eq!(
        route(false, false, true),
        RecordedAcpEventRoute::DirectToDaemonSocket {
            daemon_pid_file: pid_file.clone(),
            daemon_socket: daemon_socket.clone(),
            daemon_observed: true,
        },
        "a recorder socket that is not the daemon's is replaced by the daemon's own; log: {}",
        log.display()
    );
    assert_eq!(
        route(false, false, false),
        RecordedAcpEventRoute::DaemonClient {
            daemon: ah_core::task_manager_wire::AcpClientDaemon {
                pid_file: pid_file.clone(),
                control_sock: control_sock.clone(),
            }
        },
        "with no daemon socket known, the daemon-client route names this launch's daemon; \
         log: {}",
        log.display()
    );
}

/// A recorded ACP launch whose recorder's socket is not the daemon's is
/// handed the direct route to the daemon's own socket only while a daemon is
/// running or being started at the launch's PID file; with none — no lock
/// file beside the PID file, or a stale one — nothing will bind that socket,
/// and the daemon-client route to the launch's daemon serves it instead. A
/// recorder handed the cold-start socket keeps the direct route to it
/// whatever the daemon's state (its own daemon start binds it), naming
/// whether the launch could see that daemon.
///
/// Before this the cold-start socket was offered as the daemon's own whenever
/// no daemon had published one, so a launch whose recorder reports to no
/// daemon (`remote_agent_matrix`'s real-agent cells) had its wrapper wait for
/// a socket nothing binds until the ACP client's watchdog
/// (the resolved issue `2026-11-24-a-recorded-real-acp-cells-agent-start-waits-on-a-daemon-socket-nothing-serves`);
/// the first assertion failed on that code.
///
/// @tag acp
/// @tag recorder
/// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
#[test]
#[serial_test::parallel(env)]
fn recorded_acp_launch_takes_the_daemons_own_socket_only_while_a_daemon_serves_it() {
    use ah_server::client::DaemonStartState::{Absent, Running, Starting, Unobservable};
    let log = create_test_log("recorded-acp-daemon-own-socket");
    let pid_file = PathBuf::from("/run/ah/server.pid");
    let control_sock = PathBuf::from("/run/ah/control.sock");
    let cold_start = PathBuf::from("/run/ah/task-manager.sock");
    let custom = PathBuf::from("/run/ah/custom-daemon.sock");
    let recorder_own = PathBuf::from("/tmp/ah-m12-tm-qwen-4242.sock");
    let published = |served: Option<&PathBuf>| {
        Some(Box::new(ah_server::pidfile::DaemonPidFile {
            pid: 4242,
            version: "test".into(),
            started_at: "now".into(),
            control_sock: control_sock.clone(),
            task_manager_sock: served.cloned(),
            ..Default::default()
        }))
    };
    let mut lines = Vec::new();
    let mut route = |state: ah_server::client::DaemonStartState, recorder_socket: &Path| {
        let sockets = daemon_task_manager_sockets(&state, vec![cold_start.clone()]);
        let route = recorded_acp_event_route(
            false,
            recorded_acp_requests_direct_route(
                AgentSoftware::Acp,
                true,
                Some(recorder_socket),
                &sockets.candidates,
            ),
            pid_file.clone(),
            control_sock.clone(),
            &sockets,
        );
        lines.push(format!(
            "{state:?} recorder={} -> {sockets:?} -> {route:?}",
            recorder_socket.display()
        ));
        std::fs::write(&log, lines.join("\n")).expect("write the test log");
        route
    };
    let daemon_client = RecordedAcpEventRoute::DaemonClient {
        daemon: ah_core::task_manager_wire::AcpClientDaemon {
            pid_file: pid_file.clone(),
            control_sock: control_sock.clone(),
        },
    };
    let own = |socket: &PathBuf| RecordedAcpEventRoute::DirectToDaemonSocket {
        daemon_pid_file: pid_file.clone(),
        daemon_socket: socket.clone(),
        daemon_observed: true,
    };

    // No daemon running or being started: no lock file at all (nobody ever
    // started one there), or lock files nobody holds (a stale PID file).
    for state in [Unobservable, Absent] {
        assert_eq!(
            route(state.clone(), &recorder_own),
            daemon_client,
            "{state:?}: nothing will bind the daemon's socket, so the wrapper is not sent to \
             wait for it; log: {}",
            log.display()
        );
    }

    // A daemon running or being started serves the launch over its own
    // socket (the regression guard for the route's purpose).
    for state in [Starting, Running { published: None }] {
        assert_eq!(
            route(state.clone(), &recorder_own),
            own(&cold_start),
            "{state:?}: the daemon being started binds the cold-start socket; log: {}",
            log.display()
        );
    }
    assert_eq!(
        route(
            Running {
                published: published(Some(&custom))
            },
            &recorder_own
        ),
        own(&custom),
        "a running daemon's published socket; log: {}",
        log.display()
    );
    assert_eq!(
        route(
            Running {
                published: published(None)
            },
            &recorder_own
        ),
        daemon_client,
        "a running daemon that serves no task-manager socket; log: {}",
        log.display()
    );

    // A recorder handed the daemon's cold-start socket reports over it and
    // keeps the direct route to it, as on a cold start.
    for (state, observed) in [(Unobservable, false), (Absent, true), (Starting, true)] {
        assert_eq!(
            route(state.clone(), &cold_start),
            RecordedAcpEventRoute::DirectToDaemon {
                daemon_pid_file: pid_file.clone(),
                daemon_observed: observed,
            },
            "{state:?}; log: {}",
            log.display()
        );
    }
}

/// The Linux sandbox carries the directory of the task-manager socket the
/// agent is handed, not only the recorder's. On the direct route to the
/// daemon's own socket the Harbor ACP wrapper's `--task-manager-socket` is the
/// daemon's (in dev mode `<runtime>/ah-dev/<checkout>/task-manager.sock`)
/// while the recorder's is a local `ah task create`'s, in another directory;
/// carrying only the recorder's left the wrapper unable to reach the socket
/// it was handed, and it waited its whole connect budget (issue
/// `2026-11-24-a-sandboxed-acp-wrapper-cannot-reach-the-daemons-own-socket-it-is-handed`).
/// The first assertion failed on that code.
///
/// Real directories, no mocks: the helper's only input from the world is
/// whether each directory exists.
///
/// @tag acp
/// @tag sandbox
/// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
/// @spec specs/Sandboxing/Local-Sandboxing-on-Linux.md
#[test]
fn the_linux_sandbox_carries_the_directory_of_the_socket_the_agent_is_handed() {
    let log = create_test_log("sandbox-carries-handed-task-manager-socket-dir");
    let root = tempfile::tempdir().expect("scratch directory");
    let recorder_dir = root.path().join("ah-task-create");
    let daemon_dir = root.path().join("ah-dev").join("checkout");
    std::fs::create_dir_all(&recorder_dir).expect("recorder socket directory");
    std::fs::create_dir_all(&daemon_dir).expect("daemon socket directory");
    let recorder_socket = recorder_dir.join("tm-4242-0.sock");
    let daemon_socket = daemon_dir.join("task-manager.sock");
    let mut lines = Vec::new();
    let mut carried = |recorder: Option<&Path>, agent: Option<&Path>| {
        let dirs = sandbox_task_manager_socket_dirs(recorder, agent);
        lines.push(format!("recorder={recorder:?} agent={agent:?} -> {dirs:?}"));
        std::fs::write(&log, lines.join("\n")).expect("write the test log");
        dirs
    };

    assert_eq!(
        carried(Some(&recorder_socket), Some(&daemon_socket)),
        vec![recorder_dir.clone(), daemon_dir.clone()],
        "the direct route to the daemon's own socket: both the recorder's socket directory \
         (AH_TASK_MANAGER_SOCKET) and the daemon's, which the wrapper connects to; log: {}",
        log.display()
    );
    assert_eq!(
        carried(Some(&recorder_socket), Some(&recorder_socket)),
        vec![recorder_dir.clone()],
        "the agent handed the recorder's own socket: its directory, once; log: {}",
        log.display()
    );
    assert_eq!(
        carried(None, Some(&daemon_socket)),
        vec![daemon_dir.clone()],
        "no recorder socket: the agent's; log: {}",
        log.display()
    );
    let gone = root.path().join("never-created").join("task-manager.sock");
    assert_eq!(
        carried(Some(&recorder_socket), Some(&gone)),
        vec![recorder_dir],
        "a directory that does not exist is not carried (nothing to bind); log: {}",
        log.display()
    );
    assert!(
        carried(None, None).is_empty(),
        "no socket, nothing carried; log: {}",
        log.display()
    );
}

/// AD-AREQ10: on the direct route to an `AH_HOME` daemon's own socket the
/// wrapper is handed `$AH_HOME/run/task-manager/task-manager.sock`, and the
/// Linux sandbox carries `$AH_HOME/run/task-manager/`, never `$AH_HOME`
/// (which holds the agents' writable managed homes, so sandbox-core refuses
/// to carry it) nor `$AH_HOME/run/` (which holds other runtime state). The daemon's
/// PID file names both of its sockets; a daemon being started is taken to
/// bind both. A recorder handed either is reporting over the daemon's own.
///
/// Before the move the daemon's only socket was `$AH_HOME/task-manager.sock`,
/// and the directory requested was `$AH_HOME`, which the sandbox refused, so
/// the wrapper waited its whole connect budget (issue
/// `2026-11-24-a-sandboxed-acp-wrapper-cannot-reach-the-daemons-own-socket-it-is-handed`).
///
/// Real directories, no mocks: the helpers' only input from the world is
/// whether each directory exists.
///
/// @tag acp
/// @tag sandbox
/// @spec specs/Auto-Daemonization.md#sockets-and-ports
/// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
#[test]
#[serial_test::parallel(env)]
fn an_ah_home_daemons_direct_route_hands_run_and_the_sandbox_carries_only_run() {
    use ah_server::client::DaemonStartState::{Running, Starting};
    let log = create_test_log("ah-home-direct-route-carries-run");
    let root = tempfile::tempdir().expect("scratch directory");
    let ah_home = root.path().join("ah-home");
    let layout = ah_core::task_manager_wire::AhHomeTaskManagerSockets::of(&ah_home);
    // The socket's own leaf, inside `run/`, which holds other runtime state.
    let run_dir = ah_home.join("run").join("task-manager");
    let recorder_dir = root.path().join("ah-task-create");
    for dir in [&run_dir, &recorder_dir, &ah_home.join("agents").join("own")] {
        std::fs::create_dir_all(dir).expect("directory");
    }
    let recorder_socket = recorder_dir.join("tm-4242-0.sock");
    let published = Running {
        published: Some(Box::new(ah_server::pidfile::DaemonPidFile {
            pid: 4242,
            version: "test".into(),
            started_at: "now".into(),
            control_sock: ah_home.join("daemon.sock"),
            task_manager_sock: Some(layout.legacy.clone()),
            task_manager_run_sock: Some(layout.run.clone()),
            ..Default::default()
        })),
    };
    let mut lines = Vec::new();
    for state in [published, Starting] {
        let sockets = daemon_task_manager_sockets(&state, layout.candidates());
        let carried =
            sandbox_task_manager_socket_dirs(Some(&recorder_socket), sockets.own_socket.as_deref());
        lines.push(format!("{state:?} -> {sockets:?} -> carried {carried:?}"));
        std::fs::write(&log, lines.join("\n")).expect("write the test log");
        assert_eq!(
            sockets.own_socket.as_deref(),
            Some(layout.run.as_path()),
            "the wrapper is handed the run/task-manager/ socket; log: {}",
            log.display()
        );
        assert_eq!(
            carried,
            vec![recorder_dir.clone(), run_dir.clone()],
            "the sandbox carries run/task-manager/, never run/ or AH_HOME; log: {}",
            log.display()
        );
        for handed in [&layout.run, &layout.legacy] {
            assert!(
                recorded_acp_requests_direct_route(
                    AgentSoftware::Acp,
                    true,
                    Some(handed),
                    &sockets.candidates
                ),
                "a recorder handed {} reports over the daemon's own socket; log: {}",
                handed.display(),
                log.display()
            );
        }
    }
}

/// The macOS sandbox admits a connect to exactly the task-manager sockets the
/// workload is handed — the recorder's and, on the direct route to the
/// daemon's own socket, the daemon's `$AH_HOME/run/task-manager/task-manager.sock` — each as
/// given and as Seatbelt resolves it (`/private/var/folders/…` for the
/// temporary directory's `/var/folders/…`), and never a directory, the
/// daemon's control socket or its ACP socket, even through a symbolic link.
/// Before, the macOS arm named neither task-manager socket, so the Harbor ACP
/// wrapper's connect was refused with `EPERM`.
///
/// SDS7 (operator ruling 2026-12-07): a sandboxed host-home launch withholds
/// the projection root from the agent. The rule was dropped once without a
/// test noticing (7915bc0590 discarded `deny_read`'s result; fixed in
/// 744f6f313a, issue
/// `2026-12-08-the-macos-launch-drops-the-projection-roots-deny-rule-and-agents-does-not-compile-for-darwin`),
/// so the generated Seatbelt profile itself is checked: it denies reading and
/// writing the root by every form Seatbelt matches it by, the path it is
/// reached through and its resolved form. The root is reached through a
/// symbolic link, as `/var/folders/…` reaches `/private/var/folders/…`.
///
/// @tag sandbox
/// @spec specs/Sensitive-Data-Sources.md
/// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
#[cfg(target_os = "macos")]
#[test]
fn the_macos_profile_denies_the_host_home_projection_root() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let real = scratch.path().join("real");
    std::fs::create_dir_all(real.join("projections")).expect("real projection root");
    let linked = scratch.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).expect("link to the real directory");
    let root = linked.join("projections");
    let home = root.join("codex-1234");
    std::fs::create_dir_all(&home).expect("a projection home");
    let exposure = host_home_projection::SandboxProjectionExposure {
        hidden_root: root.clone(),
        writable_homes: vec![home],
    };

    let config = exposure.deny_hidden_root(ah_macos_launcher::LauncherConfig::new(vec![
        "/usr/bin/true".to_string(),
    ]));
    let profile = ah_macos_launcher::seatbelt_profile_text(&config);

    let resolved = root.canonicalize().expect("canonical projection root");
    assert_ne!(resolved, root, "precondition: the root resolves elsewhere");
    for form in [&root, &resolved] {
        for rule in ["file-read*", "file-write*"] {
            let deny = format!("(deny {rule} (subpath \"{}\"))", form.display());
            assert!(
                profile.contains(&deny),
                "the profile lacks `{deny}`:\n{profile}"
            );
        }
    }
    // Negative control: a profile built without the exposure denies neither.
    let bare =
        ah_macos_launcher::seatbelt_profile_text(&ah_macos_launcher::LauncherConfig::new(vec![
            "/usr/bin/true".to_string(),
        ]));
    assert!(
        !bare.contains(&resolved.display().to_string()),
        "anti-vacuity: the bare profile names the root:\n{bare}"
    );
}

/// Real directories and socket paths, no mocks: the helper's only input from
/// the world is how each path resolves.
///
/// @tag acp
/// @tag sandbox
/// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
/// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
#[cfg(target_os = "macos")]
#[test]
fn the_macos_sandbox_admits_exactly_the_task_manager_sockets_the_workload_is_handed() {
    let log = create_test_log("macos-sandbox-admits-handed-task-manager-sockets");
    // Every socket is handed through a symbolic link to its real directory,
    // as `/var/folders/…` reaches `/private/var/folders/…`, so each has a
    // resolved form distinct from the path it is handed as, wherever the
    // temporary directory is.
    let root = tempfile::tempdir().expect("scratch directory");
    let real = root.path().join("real");
    std::fs::create_dir_all(&real).expect("real directory");
    let linked = root.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).expect("link to the real directory");
    let ah_home = linked.join("ah-home");
    let recorder_dir = linked.join("ah-task-create");
    std::fs::create_dir_all(ah_home.join("run").join("task-manager"))
        .expect("AH_HOME/run/task-manager");
    std::fs::create_dir_all(&recorder_dir).expect("recorder socket directory");
    let recorder_socket = recorder_dir.join("tm-4242-0.sock");
    let daemon_socket = ah_home.join("run").join("task-manager").join("task-manager.sock");
    let control_socket = ah_home.join("daemon.sock");
    let custom_control_socket = ah_home.join("c.sock");
    let acp_socket = recorder_dir.join("acp.sock");
    let never_admitted = vec![control_socket.clone(), custom_control_socket.clone()];
    let resolved = |socket: &Path| {
        socket
            .parent()
            .expect("socket parent")
            .canonicalize()
            .expect("canonical socket directory")
            .join(socket.file_name().expect("socket name"))
    };
    assert_ne!(
        resolved(&daemon_socket),
        daemon_socket,
        "precondition: the linked directory resolves elsewhere ({})",
        linked.display()
    );
    let mut lines = Vec::new();
    let mut admitted = |recorder: Option<&Path>, agent: Option<&Path>| {
        let forms = macos_sandbox_task_manager_sockets(recorder, agent, &never_admitted);
        lines.push(format!(
            "recorder={recorder:?} agent={agent:?} -> {forms:?}"
        ));
        std::fs::write(&log, lines.join("\n")).expect("write the test log");
        forms
    };

    assert_eq!(
        admitted(Some(&recorder_socket), Some(&daemon_socket)),
        vec![
            recorder_socket.clone(),
            resolved(&recorder_socket),
            daemon_socket.clone(),
            resolved(&daemon_socket),
        ],
        "the direct route to the daemon's own socket: the recorder's socket and the daemon's, \
         each as handed and resolved, and nothing else; log: {}",
        log.display()
    );
    assert_eq!(
        admitted(Some(&recorder_socket), Some(&recorder_socket)),
        vec![recorder_socket.clone(), resolved(&recorder_socket)],
        "the agent handed the recorder's own socket: admitted once; log: {}",
        log.display()
    );
    for private in [&control_socket, &custom_control_socket, &acp_socket] {
        assert_eq!(
            admitted(Some(&recorder_socket), Some(private)),
            vec![recorder_socket.clone(), resolved(&recorder_socket)],
            "{} is the daemon's control or ACP socket and is never admitted, even when handed \
             as a task-manager socket; log: {}",
            private.display(),
            log.display()
        );
    }
    assert_eq!(
        admitted(None, Some(&resolved(&control_socket))),
        Vec::<PathBuf>::new(),
        "the control socket by its resolved path is refused too; log: {}",
        log.display()
    );
    // A handed socket that is itself a symbolic link to the control socket
    // resolves to it, and is refused although neither its name nor the path
    // it is handed as is the control socket's.
    std::fs::write(&control_socket, b"").expect("stand-in for the control socket");
    let linked_socket = recorder_dir.join("tm-link.sock");
    std::os::unix::fs::symlink(&control_socket, &linked_socket)
        .expect("link to the control socket");
    assert_eq!(
        admitted(Some(&recorder_socket), Some(&linked_socket)),
        vec![recorder_socket.clone(), resolved(&recorder_socket)],
        "a socket linked to the control socket is never admitted; log: {}",
        log.display()
    );
    assert_eq!(
        admitted(Some(Path::new("relative/tm.sock")), None),
        Vec::<PathBuf>::new(),
        "a relative path names no socket the profile can match; log: {}",
        log.display()
    );
    assert!(
        admitted(None, None).is_empty(),
        "no socket, nothing admitted; log: {}",
        log.display()
    );
}

/// The daemon sockets a recorded ACP launch weighs come from the daemon that
/// will serve it: a running daemon that published its PID file owns only the
/// socket it advertises, while with no daemon, a stale PID file or a daemon
/// that has not published yet the recorder's cold-start socket is the one.
///
/// A recorder handed the default socket while a running daemon publishes a
/// custom one is therefore not given the direct route to the default socket
/// (the wrapper is handed the published one instead,
/// `RecordedAcpEventRoute::DirectToDaemonSocket`). Before this distinction
/// the default socket was always a candidate, so that launch got a direct
/// route to a socket nobody binds and failed at once; the first assertion
/// failed on that code.
///
/// @tag acp
/// @tag recorder
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn recorded_acp_daemon_sockets_follow_the_daemon_that_serves_the_launch() {
    let log = create_test_log("recorded-acp-daemon-sockets");
    let dir = tempfile::tempdir().expect("daemon directory");
    let pid_file = dir.path().join("server.pid");
    let cold_start = dir.path().join("task-manager.sock");
    let custom = dir.path().join("custom-daemon.sock");
    let published = |pid: u32| ah_server::pidfile::DaemonPidFile {
        pid,
        version: "test".into(),
        started_at: "now".into(),
        control_sock: dir.path().join("control.sock"),
        task_manager_sock: Some(custom.clone()),
        ..Default::default()
    };
    let observe = |label: &str| {
        let sockets = observe_daemon_task_manager_sockets(&pid_file, vec![cold_start.clone()]);
        let candidates = &sockets.candidates;
        let direct_for_cold_start = recorded_acp_requests_direct_route(
            AgentSoftware::Acp,
            true,
            Some(&cold_start),
            candidates,
        );
        let direct_for_custom =
            recorded_acp_requests_direct_route(AgentSoftware::Acp, true, Some(&custom), candidates);
        std::fs::write(
            &log,
            format!(
                "{}{label}: sockets={sockets:?} direct(cold_start)={direct_for_cold_start} \
                 direct(custom)={direct_for_custom}\n",
                std::fs::read_to_string(&log).unwrap_or_default()
            ),
        )
        .expect("write the test log");
        (
            (direct_for_cold_start, direct_for_custom),
            sockets.own_socket,
        )
    };

    // A running daemon (it holds its instance lock) published a custom socket.
    let daemon = ah_server::pidfile::acquire_instance_lock(
        &pid_file,
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    )
    .await
    .expect("take the daemon instance lock")
    .expect("no other daemon holds it");
    ah_server::pidfile::write_pid_file_atomic(&pid_file, &published(std::process::id()))
        .expect("publish the PID file");
    assert_eq!(
        observe("running daemon on a custom socket"),
        ((false, true), Some(custom.clone())),
        "the running daemon owns only the socket it publishes: a recorder handed the default \
         socket gets no direct route to it; log: {}",
        log.display()
    );

    // The same PID file once its daemon is gone: the recorder spawns a fresh
    // daemon, which binds the cold-start socket.
    drop(daemon);
    assert_eq!(
        observe("stale PID file"),
        ((true, false), None),
        "a stale PID file's socket belongs to no daemon, and with no daemon running or being \
         started no socket is the daemon's own to hand a wrapper; log: {}",
        log.display()
    );

    // No daemon and no PID file: a cold start.
    std::fs::remove_file(&pid_file).expect("remove the PID file");
    assert_eq!(
        observe("cold start"),
        ((true, false), None),
        "log: {}",
        log.display()
    );

    // A daemon that is starting and has not published yet is taken to bind
    // the cold-start socket the recorder spawned it with.
    let _starting = ah_server::pidfile::acquire_instance_lock(
        &pid_file,
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    )
    .await
    .expect("take the daemon instance lock")
    .expect("no other daemon holds it");
    assert_eq!(
        observe("starting daemon"),
        ((true, false), Some(cold_start.clone())),
        "log: {}",
        log.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_acp_socket_launch_prepares_grok_env_and_preserves_config_env() {
    let _log = create_test_log("direct-acp-grok-env");
    let home = tempfile::tempdir().expect("home tempdir");
    let work = tempfile::tempdir().expect("work tempdir");
    let proxy_url = "http://127.0.0.1:43827/v1";
    let launch = AcpLaunchCommand::from_command_string("grok agent stdio").expect("parse command");
    let config = AgentLaunchConfig::new(home.path())
        .working_dir(work.path())
        .copy_credentials(false)
        .api_server(proxy_url)
        .api_key("xai-test-key")
        .env("FOO", "bar")
        .env("GROK_HOME", "/stale/grok");

    let (prepared_launch, env_vars) =
        AgentStartArgs::prepare_direct_acp_session_launch(launch, &config)
            .await
            .expect("prepare direct ACP session launch");

    assert_eq!(prepared_launch.binary, PathBuf::from("grok"));
    assert!(
        prepared_launch.args.iter().any(|arg| arg == "--no-leader"),
        "direct ACP Grok launch should disable the Grok leader, got {:?}",
        prepared_launch.args
    );
    assert!(
        prepared_launch.args.iter().any(|arg| arg == "--always-approve"),
        "direct ACP Grok launch should run without approval prompts, got {:?}",
        prepared_launch.args
    );
    assert!(
        prepared_launch
            .args
            .windows(2)
            .any(|w| w == ["--cli-chat-proxy-base-url", proxy_url]),
        "direct ACP Grok launch should include proxy CLI args, got {:?}",
        prepared_launch.args
    );

    let env_map: std::collections::HashMap<String, String> = env_vars.into_iter().collect();
    let grok_home = home.path().join(".grok");
    assert_eq!(env_map.get("FOO").map(String::as_str), Some("bar"));
    assert_eq!(
        env_map.get("GROK_HOME").map(String::as_str),
        Some(grok_home.to_str().unwrap())
    );
    assert_eq!(
        env_map.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
        Some(proxy_url)
    );
    assert_eq!(
        env_map.get("GROK_API_BASE_URL").map(String::as_str),
        Some(proxy_url)
    );
    assert_eq!(
        env_map.get("GROK_MODELS_BASE_URL").map(String::as_str),
        Some(proxy_url)
    );
    assert_eq!(
        env_map.get("XAI_API_KEY").map(String::as_str),
        Some("xai-test-key")
    );
}

// =========================================================================
// Already Isolated Workspace Detection Tests
// =========================================================================

/// Verifies that workspace preparation detects already-isolated paths.
///
/// When the current directory is under one of the Agent Harbor isolation
/// directories (~/.cache/ah/git-worktrees/, ~/.cache/ah/agentharborfs/, etc.),
/// workspace preparation should be skipped to prevent double-isolation.
/// This is critical for nested agent invocations where an outer agent
/// spawns an inner agent - the inner agent should not attempt to create
/// another isolated workspace.
///
/// @tag workspace
/// @tag unit
/// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_detects_git_worktrees() {
    use std::path::Path;

    // Git worktree isolation paths should be detected
    let git_worktree_path =
        Path::new("/home/user/.cache/ah/git-worktrees/abc123/my-repo/src/main.rs");
    assert!(
        super::is_already_isolated_workspace(git_worktree_path),
        "Path within git-worktrees should be detected as isolated"
    );

    // Also test the root of a worktree
    let git_worktree_root = Path::new("/home/user/.cache/ah/git-worktrees/abc123");
    assert!(
        super::is_already_isolated_workspace(git_worktree_root),
        "Git worktree root path should be detected as isolated"
    );
}

/// Verifies detection of AgentHarborFS isolation paths.
///
/// AgentHarborFS is a FUSE-based filesystem that provides copy-on-write
/// semantics for agent workspaces. Paths under ~/.cache/ah/agentharborfs/
/// should be recognized as already isolated.
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_detects_agentharborfs() {
    use std::path::Path;

    let agentharborfs_path = Path::new("/home/user/.cache/ah/agentharborfs/session-456/project");
    assert!(
        super::is_already_isolated_workspace(agentharborfs_path),
        "Path within agentharborfs should be detected as isolated"
    );

    let agentharborfs_nested =
        Path::new("/home/user/.cache/ah/agentharborfs/session-456/project/deep/nested/file.rs");
    assert!(
        super::is_already_isolated_workspace(agentharborfs_nested),
        "Deeply nested path within agentharborfs should be detected as isolated"
    );
}

/// Verifies detection of ZFS snapshot isolation paths.
///
/// ZFS snapshots provide filesystem-level isolation with efficient
/// copy-on-write semantics. Paths under ~/.cache/ah/zfs/ should be
/// recognized as already isolated.
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_detects_zfs() {
    use std::path::Path;

    let zfs_path = Path::new("/home/user/.cache/ah/zfs/snapshot-789/workspace");
    assert!(
        super::is_already_isolated_workspace(zfs_path),
        "Path within zfs should be detected as isolated"
    );

    // ZFS clones are mounted at /tmp/ah-zfs-clones/ (the actual mount_root in zfs.rs)
    let zfs_clone_path = Path::new(
        "/tmp/ah-zfs-clones/zfs_root_root_home-ah_clone_ah_123_456_0/user/code/repos/my-repo",
    );
    assert!(
        super::is_already_isolated_workspace(zfs_clone_path),
        "Path within /tmp/ah-zfs-clones/ should be detected as isolated"
    );
}

/// Verifies detection of Btrfs snapshot isolation paths.
///
/// Btrfs subvolumes and snapshots provide efficient copy-on-write
/// isolation. Paths under ~/.cache/ah/btrfs/ should be recognized
/// as already isolated.
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_detects_btrfs() {
    use std::path::Path;

    let btrfs_path = Path::new("/home/user/.cache/ah/btrfs/subvol-abc/repo");
    assert!(
        super::is_already_isolated_workspace(btrfs_path),
        "Path within btrfs should be detected as isolated"
    );
}

/// Verifies that regular paths are NOT detected as isolated.
///
/// Non-isolated paths (user home directories, project directories, etc.)
/// should NOT trigger isolation detection. These paths require normal
/// workspace preparation.
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_rejects_regular_paths() {
    use std::path::Path;

    // Regular user home directory
    let home_path = Path::new("/home/user/projects/my-repo");
    assert!(
        !super::is_already_isolated_workspace(home_path),
        "Regular home directory path should NOT be detected as isolated"
    );

    // System path
    let system_path = Path::new("/usr/local/bin");
    assert!(
        !super::is_already_isolated_workspace(system_path),
        "System path should NOT be detected as isolated"
    );

    // Tmp directory
    let tmp_path = Path::new("/tmp/test-workspace");
    assert!(
        !super::is_already_isolated_workspace(tmp_path),
        "Tmp directory should NOT be detected as isolated"
    );

    // Root path
    let root_path = Path::new("/");
    assert!(
        !super::is_already_isolated_workspace(root_path),
        "Root path should NOT be detected as isolated"
    );

    // Current directory marker
    let current_dir = Path::new(".");
    assert!(
        !super::is_already_isolated_workspace(current_dir),
        "Current directory marker should NOT be detected as isolated"
    );
}

/// Verifies that paths with similar but different patterns are NOT detected.
///
/// This tests edge cases where paths might look similar to isolation
/// patterns but are actually different directories. For example, a
/// user-created directory named "ah" that is not under ~/.cache.
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_rejects_similar_patterns() {
    use std::path::Path;

    // User has a directory named "ah" but not in .cache
    let fake_ah_path = Path::new("/home/user/ah/git-worktrees/something");
    assert!(
        !super::is_already_isolated_workspace(fake_ah_path),
        "Path with 'ah' not under .cache should NOT be detected as isolated"
    );

    // Directory named git-worktrees outside of ah cache
    let fake_worktrees = Path::new("/home/user/.cache/other/git-worktrees/repo");
    assert!(
        !super::is_already_isolated_workspace(fake_worktrees),
        "git-worktrees not under .cache/ah should NOT be detected as isolated"
    );

    // Partial pattern match - missing trailing slash in directory name
    // This path contains "agentharborfs" as a file/directory name, not the pattern
    let partial_match = Path::new("/home/user/.cache/ah/agentharborfs-backup");
    assert!(
        !super::is_already_isolated_workspace(partial_match),
        "Partial pattern without trailing slash should NOT be detected as isolated"
    );

    // Path that contains pattern as substring but in non-standard location.
    // This WILL match because the pattern is present in the path.
    // The detection is intentionally permissive - if you're in a path that
    // contains the pattern, you're considered isolated regardless of where
    // .cache is relative to the actual home directory. This is a deliberate
    // design choice to err on the side of caution and avoid double-isolation.
    let non_standard_location = Path::new("/home/user/docs/.cache/ah/git-worktrees/notes.txt");
    assert!(
        super::is_already_isolated_workspace(non_standard_location),
        "Path with isolation pattern in non-standard location should still be detected \
         (intentionally permissive to prevent double-isolation)"
    );

    // Similar directory names that shouldn't match
    let similar_name = Path::new("/home/user/.cache/ah/git-worktree/repo");
    assert!(
        !super::is_already_isolated_workspace(similar_name),
        "git-worktree (singular, no trailing slash) should NOT be detected"
    );
}

/// Verifies isolation detection works with different home directory paths.
///
/// Different systems and users may have different home directory structures.
/// The detection should work regardless of the user name or home location.
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_is_already_isolated_workspace_different_home_paths() {
    use std::path::Path;

    // Different usernames
    let alice_path = Path::new("/home/alice/.cache/ah/git-worktrees/repo");
    assert!(
        super::is_already_isolated_workspace(alice_path),
        "Path with different username should be detected as isolated"
    );

    // macOS-style home directory
    let macos_path = Path::new("/Users/bob/.cache/ah/agentharborfs/project");
    assert!(
        super::is_already_isolated_workspace(macos_path),
        "macOS-style path should be detected as isolated"
    );

    // Root user
    let root_path = Path::new("/root/.cache/ah/zfs/snapshot");
    assert!(
        super::is_already_isolated_workspace(root_path),
        "Root user path should be detected as isolated"
    );

    // Non-standard home location
    let custom_home = Path::new("/data/users/charlie/.cache/ah/btrfs/subvol");
    assert!(
        super::is_already_isolated_workspace(custom_home),
        "Custom home location should be detected as isolated"
    );
}

/// An inherited branch context is a **claim**, trusted only when the path
/// it names really is the branch's working copy here.
///
/// The hole this closes: `AH_BRANCH_PATH`/`AH_BRANCH_EXEC_PATH` reach every
/// descendant of a branch launch, including one running outside the
/// branch's view, where `AH_BRANCH_PATH` is the *source* tree. Trusting
/// the variable there skipped workspace preparation and ran the agent on
/// the source. Here the two paths are different directories, exactly what a
/// process outside the view sees, and the launch must not count as isolated.
///
/// @tag workspace
/// @tag unit
#[test]
#[cfg(unix)]
#[serial_test::serial(env)]
fn test_is_already_isolated_workspace_trusts_a_branch_claim_only_inside_its_view() {
    let _env = crate::test_env::EnvSnapshot::take();
    let root = tempfile::TempDir::new().expect("temp root");
    let source = root.path().join("source/repo");
    let clone = root.path().join("clone/repo");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&clone).unwrap();
    let _id = EnvVarGuard::set("AH_BRANCH_ID", "branch-claim");
    let _path = EnvVarGuard::set_path("AH_BRANCH_PATH", &source);
    let _exec = EnvVarGuard::set_path("AH_BRANCH_EXEC_PATH", &clone);

    assert!(
        !super::is_already_isolated_workspace(&source),
        "outside the view the claimed path is the source tree: preparing nothing there \
         would run the agent on the source"
    );

    // Inside the view the two names reach one directory. A symlink is the
    // portable stand-in for the bind: what is compared is the inode.
    let alias = root.path().join("bound-clone");
    std::os::unix::fs::symlink(&source, &alias).unwrap();
    let _exec = EnvVarGuard::set_path("AH_BRANCH_EXEC_PATH", &alias);
    assert!(super::is_already_isolated_workspace(&source));
    assert!(super::is_already_isolated_workspace(&source.join("sub")));

    // A provider path this process cannot see proves nothing either way.
    let _exec = EnvVarGuard::set_path("AH_BRANCH_EXEC_PATH", &root.path().join("gone"));
    assert!(!super::is_already_isolated_workspace(&source));
}

/// A claim of a branch at its provider path — `AH_BRANCH_PATH` alone, or
/// equal to `AH_BRANCH_EXEC_PATH` — used to be trusted by name, so a
/// process that inherited `AH_BRANCH_PATH=<source>` skipped workspace
/// preparation on the source tree. It now counts only with the
/// fingerprint the exporting launcher recorded, and only for that
/// directory.
///
/// @tag ah-cli
/// @tag unit
#[test]
#[cfg(unix)]
#[serial_test::serial(env)]
fn test_a_branch_claim_at_its_provider_path_needs_the_launchers_fingerprint() {
    let _env = crate::test_env::EnvSnapshot::take();
    let root = tempfile::TempDir::new().expect("temp root");
    let source = root.path().join("source/repo");
    let other = root.path().join("other");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let _id = EnvVarGuard::set("AH_BRANCH_ID", "branch-claim");
    let _path = EnvVarGuard::set_path("AH_BRANCH_PATH", &source);
    let _exec = EnvVarGuard::remove("AH_BRANCH_EXEC_PATH");
    let _inode = EnvVarGuard::remove(crate::branch_context::ENV_BRANCH_EXEC_INODE);

    assert!(
        !super::is_already_isolated_workspace(&source),
        "AH_BRANCH_PATH=<source> alone proves nothing: preparing nothing would run the \
         agent on the source tree"
    );
    let _exec = EnvVarGuard::set_path("AH_BRANCH_EXEC_PATH", &source);
    assert!(
        !super::is_already_isolated_workspace(&source),
        "nor do the two names agreeing"
    );
    let other_fingerprint = crate::branch_context::directory_identity(&other).expect("fingerprint");
    let _inode = EnvVarGuard::set(
        crate::branch_context::ENV_BRANCH_EXEC_INODE,
        &other_fingerprint,
    );
    assert!(!super::is_already_isolated_workspace(&source));

    let fingerprint = crate::branch_context::directory_identity(&source).expect("fingerprint");
    let _inode = EnvVarGuard::set(crate::branch_context::ENV_BRANCH_EXEC_INODE, &fingerprint);
    assert!(
        super::is_already_isolated_workspace(&source.join("sub")),
        "the directory the launcher fingerprinted is the branch"
    );
}

/// The re-run inside a branch view starts at the repository path, so a
/// relative `--cwd` must reach it absolute — or it names `repo/repo`, the
/// re-run does not see itself in the branch, and it prepares a workspace
/// of its own.
///
/// @tag ah-cli
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_rerun_arguments_pass_cwd_on_absolute() {
    let os = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
    let cwd = Path::new("/home/u/ws/repo");
    assert_eq!(
        super::rerun_arguments(os(&["claude", "--cwd", "repo", "go"]), Some(cwd)),
        os(&["claude", "--cwd", "/home/u/ws/repo", "go"])
    );
    assert_eq!(
        super::rerun_arguments(os(&["claude", "--cwd=repo", "go"]), Some(cwd)),
        os(&["claude", "--cwd=/home/u/ws/repo", "go"])
    );
    assert_eq!(
        super::rerun_arguments(os(&["claude", "--", "--cwd", "x"]), Some(cwd)),
        os(&["claude", "--cwd", "/home/u/ws/repo", "--", "--cwd", "x"]),
        "preserve the operand after `--` while setting the launch cwd"
    );
    assert_eq!(
        super::rerun_arguments(os(&["claude", "go"]), Some(cwd)),
        os(&["claude", "go", "--cwd", "/home/u/ws/repo"]),
        "the root view is independent of the launch cwd"
    );
    assert_eq!(
        super::rerun_arguments(os(&["claude", "--cwd", "repo"]), None),
        os(&["claude", "--cwd", "repo"])
    );
}

/// The re-run inside a freshly prepared clone's view used to see a
/// branch it did not prepare, with no `PreparedWorkspace`, so the ACP arm
/// never emitted `WorkspacePrepared`. The outer launch hands the
/// description over; the re-run takes it only for the working copy it
/// confirmed it is in, and never with ownership (no cleanup token).
///
/// @tag ah-cli
/// @tag unit
#[test]
#[serial_test::serial(env)]
fn test_a_rerun_reports_the_workspace_its_outer_launch_prepared() {
    let _env = crate::test_env::EnvSnapshot::take();
    let clone = PathBuf::from("/tmp/ah-zfs-clones/clone/repo");
    let _guard = EnvVarGuard::remove(super::RERUN_PREPARED_WORKSPACE_ENV);
    super::hand_prepared_workspace_to_rerun(&PreparedWorkspace {
        exec_path: clone.clone(),
        working_copy: WorkingCopyMode::CowOverlay,
        provider: ah_fs_snapshots::SnapshotProviderKind::Zfs,
        cleanup_token: "zfs:secret-token".to_string(),
    });
    let value = super::take_handed_over_workspace_description().expect("handed over");
    assert!(
        std::env::var_os(super::RERUN_PREPARED_WORKSPACE_ENV).is_none(),
        "consumed, so it never reaches the agent"
    );
    assert!(
        !value.contains("secret-token"),
        "ownership is not handed over"
    );

    let adopted = super::parse_handed_over_workspace(&value, &clone).expect("adopted");
    assert_eq!(adopted.exec_path, clone);
    assert_eq!(adopted.working_copy, WorkingCopyMode::CowOverlay);
    assert_eq!(adopted.provider, ah_fs_snapshots::SnapshotProviderKind::Zfs);
    assert!(adopted.cleanup_token.is_empty());

    assert!(
        super::parse_handed_over_workspace(&value, Path::new("/elsewhere")).is_none(),
        "a description of another working copy is not this re-run's"
    );
    assert!(super::parse_handed_over_workspace("not json", &clone).is_none());
    let root = clone.parent().unwrap();
    assert!(
        super::parse_handed_over_workspace(&value, root).is_some(),
        "the reported cwd may be below the verified branch root"
    );
    let escaped = value.replace("/clone/repo", "/clone/../other");
    assert!(
        super::parse_handed_over_workspace(&escaped, root).is_none(),
        "a lexical prefix must not accept traversal out of the branch"
    );
}

/// A first login inside a branch must write the agent's tokens where the
/// host reads them. The view carries only directories that exist, so the
/// launched agent's configuration and credential directories are created
/// on the host before the view is built.
///
/// @tag ah-cli
/// @tag unit
#[test]
#[cfg(unix)]
#[serial_test::serial(env)]
fn test_the_launched_agents_directories_exist_on_the_host_before_a_view() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::TempDir::new().expect("temp home");
    let _home = EnvVarGuard::set_path(ah_core::AH_TEST_HOME_ENV, home.path());
    let executor = super::local_agent_executor(AgentSoftware::Claude).expect("claude");
    let config_dir = executor.config_dir(home.path());
    assert!(!config_dir.exists());

    super::ensure_agent_live_directories(executor.as_ref());

    assert!(config_dir.is_dir(), "{} is created", config_dir.display());
    assert_eq!(
        std::fs::metadata(&config_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for credential in executor.credential_paths() {
        let parent = home.path().join(credential).parent().unwrap().to_path_buf();
        assert!(parent.is_dir(), "{} is created", parent.display());
    }
}

/// Verifies the constant ISOLATION_PATH_PATTERNS contains all expected patterns.
///
/// This test serves as documentation and ensures all snapshot providers
/// have corresponding detection patterns. ZFS has two patterns: one for the
/// cache path (`/.cache/ah/zfs/`) and one for the actual clone mountpoint
/// (`/tmp/ah-zfs-clones/`).
///
/// @tag workspace
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn test_isolation_path_patterns_completeness() {
    // Verify all expected patterns are present
    assert!(
        super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/git-worktrees/"),
        "git-worktrees pattern should be defined"
    );
    assert!(
        super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/agentharborfs/"),
        "agentharborfs pattern should be defined"
    );
    assert!(
        super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/zfs/"),
        "zfs cache pattern should be defined"
    );
    assert!(
        super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/btrfs/"),
        "btrfs pattern should be defined"
    );
    assert!(
        super::ISOLATION_PATH_PATTERNS.contains(&"/tmp/ah-zfs-clones/"),
        "ZFS clone mountpoint pattern should be defined"
    );

    // Verify we have exactly 5 patterns (one per provider, plus ZFS clone mountpoint)
    assert_eq!(
        super::ISOLATION_PATH_PATTERNS.len(),
        5,
        "Should have exactly 5 isolation path patterns"
    );
}

// ------------------------------------------------------------------
// M16: --starting-point integration with `ah agent start`
// ------------------------------------------------------------------

/// Verify `--starting-point clean` preserves repository context for the
/// workspace prepare subprocess.
#[test]
#[serial_test::parallel(env)]
fn test_cli_agent_start_starting_point_clean() {
    let _log = create_test_log("agent-start-starting-point-clean-selector");
    let result = super::resolve_agent_starting_point(
        &None,
        &Some(StartingPointMode::Clean),
        "/repos/my-project",
    );
    assert_eq!(
        result,
        Some("clean:/repos/my-project".to_string()),
        "--starting-point clean should preserve repository context"
    );
}

/// Verify `--starting-point dirty` preserves repository context for the
/// workspace prepare subprocess.
#[test]
#[serial_test::parallel(env)]
fn test_cli_agent_start_starting_point_dirty() {
    let _log = create_test_log("agent-start-starting-point-dirty-selector");
    let result = super::resolve_agent_starting_point(
        &None,
        &Some(StartingPointMode::Dirty),
        "/repos/my-project",
    );
    assert_eq!(
        result,
        Some("dirty:/repos/my-project".to_string()),
        "--starting-point dirty should preserve repository context"
    );
}

/// Verify the auto-select behaviour: explicit `--starting-point auto` is
/// preserved while omitting both flags keeps the legacy default.
#[test]
#[serial_test::parallel(env)]
fn test_cli_agent_start_starting_point_auto() {
    let _log = create_test_log("agent-start-starting-point-auto-selector");
    // Explicit --starting-point auto
    let result_auto = super::resolve_agent_starting_point(
        &None,
        &Some(StartingPointMode::Auto),
        "/repos/my-project",
    );
    assert_eq!(
        result_auto,
        Some("auto:/repos/my-project".to_string()),
        "--starting-point auto should preserve explicit selector intent"
    );

    // Omitted entirely (both flags None)
    let result_default = super::resolve_agent_starting_point(&None, &None, "/repos/my-project");
    assert_eq!(
        result_default, None,
        "omitting both flags should keep the legacy workspace-prepare default"
    );
}

/// Verify `--from-snapshot <id>` takes priority over `--starting-point`.
/// (clap prevents both from being supplied, but the resolver should still
/// be robust to it.)
#[test]
#[serial_test::parallel(env)]
fn test_cli_agent_start_from_snapshot_priority() {
    let _log = create_test_log("agent-start-from-snapshot-priority");
    let result = super::resolve_agent_starting_point(
        &Some("snap-42".to_string()),
        &Some(StartingPointMode::Clean),
        "/repos/my-project",
    );
    assert_eq!(
        result,
        Some("snap-42".to_string()),
        "--from-snapshot should take priority over --starting-point"
    );
}

/// Verify `--starting-point <specific-id>` passes through the ID verbatim.
#[test]
#[serial_test::parallel(env)]
fn test_cli_agent_start_starting_point_specific() {
    let _log = create_test_log("agent-start-starting-point-specific-selector");
    let specific_id = "sp-abc-123-deadbeef";
    let result = super::resolve_agent_starting_point(
        &None,
        &Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new(specific_id),
        )),
        "/repos/my-project",
    );
    assert_eq!(
        result,
        Some(specific_id.to_string()),
        "--starting-point <id> should pass through the ID verbatim"
    );
}

#[test]
#[serial_test::parallel(env)]
fn materialized_starting_point_output_retains_artifact_and_build_metadata() {
    let _log = create_test_log("materialized-starting-point-output-retains-metadata");
    let output = serde_json::json!({
        "materialization_key": "materialization-m64",
        "build": {
            "image": "registry.test/project:layer4",
            "status": "built"
        },
        "artifact": {
            "id": "sp-layer4-m64",
            "artifact_identity": "sp-artifact-sha256-m64"
        }
    })
    .to_string();

    let selected = super::parse_materialized_remote_starting_point_image(&output)
        .expect("valid production JSON should retain launch provenance");

    assert_eq!(selected.image_ref, "registry.test/project:layer4");
    assert_eq!(selected.selection.starting_point_id, "sp-layer4-m64");
    assert_eq!(
        selected.selection.selected_artifact_identity.as_deref(),
        Some("sp-artifact-sha256-m64")
    );
    assert_eq!(
        selected.selection.build,
        Some(StartingPointBuildMetadata {
            status: StartingPointBuildStatus::Built,
            materialization_key: Some("materialization-m64".to_string()),
        })
    );
}

#[test]
#[serial_test::parallel(env)]
fn materialized_starting_point_output_rejects_missing_or_unknown_provenance() {
    let _log = create_test_log("materialized-starting-point-output-rejects-invalid-metadata");
    let missing_identity = serde_json::json!({
        "build": {
            "image": "registry.test/project:layer4",
            "status": "built"
        },
        "artifact": {
            "id": "sp-layer4-m64"
        }
    })
    .to_string();
    let unknown_status = serde_json::json!({
        "materialization_key": "materialization-m64",
        "build": {
            "image": "registry.test/project:layer4",
            "status": "partial"
        },
        "artifact": {
            "id": "sp-layer4-m64",
            "artifact_identity": "sp-artifact-sha256-m64"
        }
    })
    .to_string();
    let missing_materialization_key = serde_json::json!({
        "build": {
            "image": "registry.test/project:layer4",
            "status": "built"
        },
        "artifact": {
            "id": "sp-layer4-m64",
            "artifact_identity": "sp-artifact-sha256-m64"
        }
    })
    .to_string();

    let identity_error = super::parse_materialized_remote_starting_point_image(&missing_identity)
        .expect_err("an image without immutable artifact identity must not launch");
    assert!(identity_error.to_string().contains("/artifact/artifact_identity"));

    let status_error = super::parse_materialized_remote_starting_point_image(&unknown_status)
        .expect_err("an unknown materialization outcome must not launch");
    assert!(status_error.to_string().contains("unsupported build.status 'partial'"));

    let key_error =
        super::parse_materialized_remote_starting_point_image(&missing_materialization_key)
            .expect_err("build provenance without its deterministic key must not launch");
    assert!(key_error.to_string().contains("/materialization_key"));
}

struct CliLayer4RecordSpec<'a> {
    id: &'a str,
    repo_url: &'a str,
    kind: &'a str,
    commit: &'a str,
    artifact_kind: StartingPointArtifactKind,
    environment_kind: StartingPointExecutionEnvironmentKind,
    created_at: &'a str,
    provider_reference: &'a str,
}

fn cli_layer4_record(spec: CliLayer4RecordSpec<'_>) -> StartingPointRecord {
    let provider_ref = ah_domain_types::starting_point::ProviderNativeArtifactRef {
        provider: "mock-image".to_string(),
        reference: spec.provider_reference.to_string(),
        metadata: Default::default(),
    };
    StartingPointRecord {
        id: spec.id.to_string(),
        kind: spec.kind.to_string(),
        repo_url: spec.repo_url.to_string(),
        base_commit: spec.commit.to_string(),
        working_copy_patch: None,
        storage_json: serde_json::json!({
            "type": "image-artifact",
            "layer": 4,
            "provider": provider_ref.provider.clone(),
            "reference": provider_ref.reference.clone(),
        })
        .to_string(),
        created_at: "2026-07-01T00:00:00Z".to_string(),
        disk_usage_bytes: 0,
        creation_duration_ms: 0,
        status: "active".to_string(),
        tombstoned_at: None,
        updated_at: "2026-07-01T00:00:00Z".to_string(),
        last_used_at: None,
        use_count: 0,
        artifact_json: None,
        artifact_kind: Some(spec.artifact_kind.as_str().to_string()),
        artifact_identity: Some(format!("artifact-{}", spec.id)),
        parent_artifact_identity: Some("artifact-parent".to_string()),
        recipe_cache_key: Some("recipe-cache-key".to_string()),
        resolved_source_commit: Some(spec.commit.to_string()),
        source_ref: Some("refs/heads/main".to_string()),
        execution_environment_json: Some(
            serde_json::to_string(
                &ah_domain_types::starting_point::StartingPointExecutionEnvironment {
                    kind: spec.environment_kind,
                    name: "test-runtime".to_string(),
                },
            )
            .expect("serialize execution environment"),
        ),
        architecture_json: None,
        provider_artifact_ref_json: Some(
            serde_json::to_string(&provider_ref).expect("serialize provider ref"),
        ),
        artifact_size_bytes: Some(0),
        artifact_build_duration_ms: Some(0),
        artifact_created_at: Some(spec.created_at.to_string()),
        artifact_last_used_at: None,
        artifact_use_count: Some(0),
        retention_class: Some("cache".to_string()),
    }
}

#[test]
#[serial_test::parallel(env)]
fn db_selected_starting_point_without_immutable_identity_fails_closed() {
    let _log =
        create_test_log("db-selected-starting-point-without-immutable-identity-fails-closed");
    let mut record = cli_layer4_record(CliLayer4RecordSpec {
        id: "missing-artifact-identity",
        repo_url: "https://example.invalid/missing-identity.git",
        kind: "clean-build",
        commit: "commit-a",
        artifact_kind: StartingPointArtifactKind::OciImage,
        environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
        created_at: "2026-07-01T01:00:00Z",
        provider_reference: "mock/layer4:missing-identity",
    });
    record.artifact_identity = None;

    let error = super::remote_starting_point_image_from_record(&record, &["mock-image"])
        .expect_err("a DB-selected image without immutable identity must not launch");
    assert!(
        error.to_string().contains("missing its immutable artifact identity"),
        "unexpected error: {error:#}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn db_selected_starting_point_provider_must_match_launch_backend() {
    let _log = create_test_log("db-selected-starting-point-provider-matches-launch-backend");
    let record = cli_layer4_record(CliLayer4RecordSpec {
        id: "wrong-provider",
        repo_url: "https://example.invalid/wrong-provider.git",
        kind: "clean-build",
        commit: "commit-a",
        artifact_kind: StartingPointArtifactKind::LocalVmImage,
        environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
        created_at: "2026-07-01T01:00:00Z",
        provider_reference: "mock/layer4:wrong-provider",
    });

    let error = super::remote_starting_point_image_from_record(&record, &["qemu"])
        .expect_err("a provider-mismatched image must not reach availability probing");
    assert_eq!(
        error.to_string(),
        "starting point 'wrong-provider' uses provider 'mock-image', but this launch requires one of: qemu"
    );
}

#[test]
#[serial_test::parallel(env)]
fn remote_starting_point_image_reference_selects_runtime_compatible_records() {
    let _log = create_test_log("remote-starting-point-image-reference-selects-runtime-compatible");
    let repo_url = "https://example.invalid/cli-selector.git";
    let commit = "commit-a";
    let records = vec![
        cli_layer4_record(CliLayer4RecordSpec {
            id: "devcontainer-image",
            repo_url,
            kind: "clean-build",
            commit,
            artifact_kind: StartingPointArtifactKind::OciImage,
            environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "mock/layer4:devcontainer",
        }),
        cli_layer4_record(CliLayer4RecordSpec {
            id: "newer-local-host-oci",
            repo_url,
            kind: "clean-build",
            commit,
            artifact_kind: StartingPointArtifactKind::OciImage,
            environment_kind: StartingPointExecutionEnvironmentKind::LocalHost,
            created_at: "2026-07-01T03:00:00Z",
            provider_reference: "mock/layer4:local-host-oci",
        }),
        cli_layer4_record(CliLayer4RecordSpec {
            id: "local-vm-image",
            repo_url,
            kind: "clean-build",
            commit,
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
            created_at: "2026-07-01T02:00:00Z",
            provider_reference: "mock/layer4:local-vm",
        }),
    ];
    let source = RemoteStartingPointImageSource {
        repo_url: repo_url.to_string(),
        commit: Some(commit.to_string()),
        branch: Some("main".to_string()),
    };

    let devcontainer = select_remote_starting_point_image_reference_from_records(
        &records,
        &source,
        StartingPointImageSelectionMode::Auto,
        &StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
        ),
    );
    assert_eq!(
        devcontainer.as_deref(),
        Some("mock/layer4:devcontainer"),
        "newer local-host OCI records must not satisfy devcontainer launch"
    );

    let local_vm = select_remote_starting_point_image_reference_from_records(
        &records,
        &source,
        StartingPointImageSelectionMode::Auto,
        &StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
        ),
    );
    assert_eq!(
        local_vm.as_deref(),
        Some("mock/layer4:local-vm"),
        "local VM launch must select a local VM image, not a newer local-host OCI record"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_auto_starting_point_uses_existing_layer4_image() {
    let _log = create_test_log("devcontainer-auto-starting-point-uses-existing-layer4-image");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(Some(
                "ah-linux-nixos-24.11-agent-harbor:startingpoint-existing".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("auto hit must not materialize")
        },
    )
    .await
    .expect("auto should select the existing devcontainer image");

    assert_eq!(
        image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-existing",
        "devcontainer auto must prefer a compatible Layer-4 OCI image"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_auto_stale_layer4_image_is_rematerialized() {
    let _log = create_test_log("devcontainer-auto-stale-layer4-image-rematerialized");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        |_| async { Ok(Some("project-layer4:deleted".to_string())) },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_missing,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("project-layer4:rematerialized".to_string())
        },
    )
    .await
    .expect("auto should replace a stale devcontainer image");

    assert_eq!(image, "project-layer4:rematerialized");
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a stale database record must trigger exactly one clean materialization"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_auto_starting_point_no_match_materializes_clean_image() {
    let _log = create_test_log("devcontainer-auto-starting-point-no-match-materializes-clean");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-auto-built".to_string())
        },
    )
    .await
    .expect("auto miss should materialize a clean Layer-4 image");

    assert_eq!(
        image,
        "ah-linux-nixos-24.11-agent-harbor:startingpoint-auto-built"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_default_starting_point_no_match_materializes_clean_image() {
    let _log = create_test_log("devcontainer-default-starting-point-no-match-materializes-clean");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("project-layer4:default-built".to_string())
        },
    )
    .await
    .expect("the default review path should materialize a clean Layer-4 image");

    assert_eq!(image, "project-layer4:default-built");
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_auto_starting_point_query_error_fails_closed() {
    let _log = create_test_log("devcontainer-auto-starting-point-query-error-fails-closed");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            anyhow::bail!("artifact database unavailable")
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("auto query error must not materialize")
        },
    )
    .await
    .expect_err("auto query errors must fail closed");

    assert!(error.to_string().contains("artifact database unavailable"));
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_clean_starting_point_uses_existing_layer4_image() {
    let _log = create_test_log("devcontainer-clean-starting-point-uses-existing-layer4-image");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            Ok(Some(
                "ah-linux-nixos-24.11-agent-harbor:startingpoint-clean-existing".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("clean hit must not materialize")
        },
    )
    .await
    .expect("clean should select the existing devcontainer image");

    assert_eq!(
        image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-clean-existing",
        "devcontainer clean must prefer a compatible Layer-4 OCI image"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_clean_starting_point_no_match_materializes_launch_image() {
    let _log = create_test_log("devcontainer-clean-starting-point-no-match-materializes");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123".to_string())
        },
    )
    .await
    .expect("clean miss should materialize");

    assert_eq!(
        image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123",
        "devcontainer clean misses must keep the existing materialization fallback"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_clean_starting_point_query_error_fails_closed() {
    let _log = create_test_log("devcontainer-clean-starting-point-query-error-fails-closed");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            anyhow::bail!("artifact database unavailable")
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("clean query error must not materialize")
        },
    )
    .await
    .expect_err("explicit clean should fail closed on artifact query errors");

    assert!(
        error.to_string().contains("artifact database unavailable"),
        "diagnostic should expose the query failure, got: {error:#}"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_dirty_starting_point_validates_delta_through_materializer() {
    let _log =
        create_test_log("devcontainer-dirty-starting-point-validates-delta-through-materializer");
    let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let selections = std::sync::Arc::clone(&selection_calls);
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Dirty),
        move |_mode| async move {
            selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Some(
                "ah-linux-nixos-24.11-agent-harbor:commit-only-stale-dirty".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("ah-linux-nixos-24.11-agent-harbor:exact-delta-cache-hit".to_string())
        },
    )
    .await
    .expect("dirty should validate the current delta through materialization");

    assert_eq!(
        image, "ah-linux-nixos-24.11-agent-harbor:exact-delta-cache-hit",
        "devcontainer dirty must return the materializer's exact-key cache result"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "dirty resolution must invoke materialization exactly once"
    );
    assert_eq!(
        selection_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "dirty resolution must never query the commit-only artifact selector"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_dirty_starting_point_materializer_error_propagates() {
    let _log = create_test_log("devcontainer-dirty-starting-point-materializer-error");
    let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let selections = std::sync::Arc::clone(&selection_calls);
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Dirty),
        move |_mode| async move {
            selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("current dirty delta materialization failed")
        },
    )
    .await
    .expect_err("dirty devcontainer materialization errors must propagate");

    assert!(
        error.to_string().contains("current dirty delta materialization failed"),
        "dirty devcontainer failure must retain the materializer diagnostic: {error:#}"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        selection_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "dirty resolution must bypass commit-only selection when materialization fails"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_from_snapshot_fails_closed_without_remote_provider_bridge() {
    let _log = create_test_log("devcontainer-from-snapshot-fails-closed");
    let error = super::resolve_devcontainer_starting_point_image_with(
        Some("sp-specific"),
        None,
        |_| async { anyhow::bail!("from-snapshot must not query existing images") },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        || async { anyhow::bail!("from-snapshot must not materialize") },
    )
    .await
    .expect_err("specific snapshots are not wired for remote devcontainers");

    assert!(
        error.to_string().contains("not wired"),
        "diagnostic should explain the unsupported remote selector, got: {error:#}"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_specific_starting_point_uses_exact_layer4_image() {
    let _log = create_test_log("devcontainer-specific-starting-point-uses-exact-layer4-image");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
        )),
        unexpected_mode_starting_point_query,
        |id| {
            assert_eq!(id, "sp-specific");
            async { Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-specific".to_string()) }
        },
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("specific ID hit must not materialize")
        },
    )
    .await
    .expect("specific image-backed ID should resolve to its provider reference");

    assert_eq!(
        image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-specific",
        "devcontainer specific IDs must launch the selected provider-native image reference"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_specific_stale_layer4_image_fails_closed() {
    let _log = create_test_log("devcontainer-specific-stale-layer4-image-fails-closed");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_devcontainer_starting_point_image_with(
        None,
        Some(&StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("sp-deleted"),
        )),
        unexpected_mode_starting_point_query,
        |_| async { Ok("project-layer4:deleted".to_string()) },
        vm_starting_point_image_missing,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("an exact stale ID must not materialize a replacement")
        },
    )
    .await
    .expect_err("an exact ID must fail when its OCI image no longer exists");

    assert!(
        error
            .to_string()
            .contains("starting-point image artifact 'project-layer4:deleted' is not available"),
        "the failure must identify the unavailable immutable artifact: {error:#}"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "exact-ID behavior must not silently select another artifact"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn devcontainer_specific_starting_point_failures_do_not_materialize() {
    let _log = create_test_log("devcontainer-specific-starting-point-failures");

    for (case, diagnostic) in [
        ("missing", "starting point 'sp-specific' was not found"),
        (
            "incompatible",
            "starting point 'sp-specific' is not compatible with the target runtime",
        ),
        (
            "non-image",
            "starting point 'sp-specific' is not an image-backed Layer-4 artifact",
        ),
        (
            "missing-ref",
            "starting point 'sp-specific' is missing a provider-native image reference",
        ),
    ] {
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);
        let result = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
            )),
            unexpected_mode_starting_point_query,
            move |id| {
                assert_eq!(id, "sp-specific");
                async move { anyhow::bail!("{diagnostic}") }
            },
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("specific ID failure must not materialize")
            },
        )
        .await;
        let error = match result {
            Ok(image) => panic!("{case} exact ID should fail closed, got image {image}"),
            Err(error) => error,
        };

        assert!(
            error.to_string().contains(diagnostic),
            "{case} diagnostic should fail closed clearly, got: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{case} exact ID failure must not materialize"
        );
    }
}

#[test]
#[serial_test::parallel(env)]
fn legacy_vm_starting_point_build_on_miss_is_scoped_to_linux_local_backends() {
    let _log = create_test_log("legacy-vm-starting-point-runtime-scope");
    assert_eq!(
        super::supports_legacy_linux_vm_starting_points("qemu", "linux"),
        cfg!(target_os = "linux"),
        "QEMU Layer-4 launches are wired by the production daemon only on Linux"
    );
    assert_eq!(
        super::supports_legacy_linux_vm_starting_points("tart", "linux"),
        cfg!(target_os = "macos"),
        "Tart Linux Layer-4 launches are wired by the production daemon only on macOS"
    );
    assert!(
        !super::supports_legacy_linux_vm_starting_points("lima", "linux"),
        "the daemon has no production Lima VM-session launcher yet"
    );
    for orchestrator in [
        "aws-ec2",
        "gcp-compute",
        "azure-vm",
        "oci-compute",
        "hetzner-cloud",
        "digitalocean",
        "ovh-cloud",
        "openstack",
        "kube-pod",
        "kubevirt",
        "nomad-job",
    ] {
        assert!(
            !super::supports_legacy_linux_vm_starting_points(orchestrator, "linux"),
            "{orchestrator} must not be mislabeled as a local-VM artifact runtime"
        );
    }
    assert!(
        !super::supports_legacy_linux_vm_starting_points("tart", "macos"),
        "Tart macOS guests must preserve their provider default until macOS recipes exist"
    );
    assert_eq!(
        super::supports_legacy_linux_vm_starting_points("auto", "auto"),
        cfg!(target_os = "linux"),
        "auto materialization must run only where the daemon's auto local-VM launcher is Linux"
    );
    assert_eq!(
        super::supports_legacy_linux_vm_starting_points("auto", "linux"),
        cfg!(target_os = "linux"),
        "macOS auto prefers Lima for Linux guests, but the daemon does not yet route Lima sessions"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_auto_starting_point_uses_existing_layer4_image_without_vm_name() {
    let _log = create_test_log("vm-auto-starting-point-uses-existing-layer4-image");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(Some(
                "agent-harbor-local-vm:startingpoint-existing".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("auto hit must not materialize")
        },
    )
    .await
    .expect("auto should select the existing VM image");

    assert_eq!(
        image.as_deref(),
        Some("agent-harbor-local-vm:startingpoint-existing"),
        "VM auto must prefer a compatible Layer-4 local VM image"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_auto_starting_point_no_match_materializes_clean_image() {
    let _log = create_test_log("vm-auto-starting-point-no-match-materializes-clean");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("agent-harbor-local-vm:startingpoint-auto-built".to_string())
        },
    )
    .await
    .expect("auto miss should materialize a clean Layer-4 VM image");

    assert_eq!(
        image.as_deref(),
        Some("agent-harbor-local-vm:startingpoint-auto-built")
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_default_starting_point_no_match_materializes_clean_image() {
    let _log = create_test_log("vm-default-starting-point-no-match-materializes-clean");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        None,
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("project-local-vm:default-built".to_string())
        },
    )
    .await
    .expect("the default review path should materialize a clean Layer-4 VM image");

    assert_eq!(image.as_deref(), Some("project-local-vm:default-built"));
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_auto_starting_point_stale_existing_image_materializes_replacement() {
    let _log = create_test_log("vm-auto-starting-point-stale-existing-image-materializes");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            Ok(Some(
                "agent-harbor-local-vm:startingpoint-stale-auto".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_missing,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("agent-harbor-local-vm:startingpoint-auto-replacement".to_string())
        },
    )
    .await
    .expect("auto stale image should materialize a replacement");

    assert_eq!(
        image.as_deref(),
        Some("agent-harbor-local-vm:startingpoint-auto-replacement")
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_auto_starting_point_query_error_fails_closed() {
    let _log = create_test_log("vm-auto-starting-point-query-error-fails-closed");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Auto),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Auto);
            anyhow::bail!("artifact database unavailable")
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("auto query error must not materialize")
        },
    )
    .await
    .expect_err("auto query errors must fail closed");

    assert!(error.to_string().contains("artifact database unavailable"));
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_clean_starting_point_uses_existing_layer4_image() {
    let _log = create_test_log("vm-clean-starting-point-uses-existing-layer4-image");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            Ok(Some(
                "agent-harbor-local-vm:startingpoint-clean-existing".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("clean hit must not materialize")
        },
    )
    .await
    .expect("clean should select the existing VM image");

    assert_eq!(
        image.as_deref(),
        Some("agent-harbor-local-vm:startingpoint-clean-existing"),
        "VM clean must prefer a compatible Layer-4 local VM image"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_clean_starting_point_no_match_materializes_temporary_vm_image() {
    let _log = create_test_log("vm-clean-starting-point-no-match-materializes");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123".to_string())
        },
    )
    .await
    .expect("clean VM miss should materialize");

    assert_eq!(
        image.as_deref(),
        Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123"),
        "VM clean misses must create temporary VMs from a materialized Layer-4 image"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_clean_starting_point_stale_existing_image_materializes_replacement() {
    let _log = create_test_log("vm-clean-starting-point-stale-existing-image-materializes");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            Ok(Some(
                "agent-harbor-local-vm:startingpoint-stale-clean".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_missing,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-replacement".to_string())
        },
    )
    .await
    .expect("clean stale image should materialize a replacement");

    assert_eq!(
        image.as_deref(),
        Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-replacement"),
        "VM clean stale records must not return missing backend images"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_clean_starting_point_query_error_fails_closed() {
    let _log = create_test_log("vm-clean-starting-point-query-error-fails-closed");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        None,
        |mode| async move {
            assert_eq!(mode, StartingPointImageSelectionMode::Clean);
            anyhow::bail!("artifact database unavailable")
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("clean query error must not materialize")
        },
    )
    .await
    .expect_err("explicit clean should fail closed on artifact query errors");

    assert!(
        error.to_string().contains("artifact database unavailable"),
        "diagnostic should expose the query failure, got: {error:#}"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_clean_starting_point_rejects_existing_vm_name() {
    let _log = create_test_log("vm-clean-starting-point-rejects-existing-vm-name");
    let error = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Clean),
        Some("existing-vm"),
        |_| async { anyhow::bail!("existing VM path must not query existing images") },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        || async { anyhow::bail!("existing VM path must not materialize") },
    )
    .await
    .expect_err("clean VM starting point cannot target an existing VM yet");

    assert!(
        error.to_string().contains("--vm-name 'existing-vm'"),
        "diagnostic should explain the --vm-name conflict, got: {error:#}"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_dirty_starting_point_rejects_existing_vm_name_before_selection() {
    let _log = create_test_log("vm-dirty-starting-point-rejects-existing-vm-name");
    let error = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Dirty),
        Some("existing-vm"),
        |_| async { anyhow::bail!("dirty with --vm-name must not query existing images") },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        || async { anyhow::bail!("dirty with --vm-name must not materialize") },
    )
    .await
    .expect_err("dirty VM starting point cannot target an existing VM yet");

    assert!(
        error.to_string().contains("--vm-name 'existing-vm'"),
        "diagnostic should explain the --vm-name conflict, got: {error:#}"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_specific_starting_point_uses_exact_layer4_image_without_vm_name() {
    let _log = create_test_log("vm-specific-starting-point-uses-exact-layer4-image");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
        )),
        None,
        unexpected_mode_starting_point_query,
        |id| {
            assert_eq!(id, "sp-specific");
            async { Ok("agent-harbor-local-vm:startingpoint-specific".to_string()) }
        },
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("specific ID hit must not materialize")
        },
    )
    .await
    .expect("specific VM image-backed ID should resolve to its provider reference");

    assert_eq!(
        image.as_deref(),
        Some("agent-harbor-local-vm:startingpoint-specific"),
        "VM specific IDs must launch the selected provider-native image reference"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_specific_starting_point_stale_image_fails_closed_without_materializing() {
    let _log = create_test_log("vm-specific-starting-point-stale-image-fails-closed");
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
        )),
        None,
        unexpected_mode_starting_point_query,
        |id| {
            assert_eq!(id, "sp-specific");
            async { Ok("agent-harbor-local-vm:startingpoint-specific-stale".to_string()) }
        },
        vm_starting_point_image_missing,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("specific stale ID must not materialize")
        },
    )
    .await
    .expect_err("specific stale image should fail closed");

    assert_eq!(
        error.to_string(),
        "starting-point image artifact 'agent-harbor-local-vm:startingpoint-specific-stale' is not available in the selected runtime backend",
        "diagnostic should identify the stale immutable image and runtime boundary"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_specific_starting_point_failures_do_not_materialize() {
    let _log = create_test_log("vm-specific-starting-point-failures");

    for (case, diagnostic) in [
        ("missing", "starting point 'sp-specific' was not found"),
        (
            "incompatible",
            "starting point 'sp-specific' is not compatible with the target runtime",
        ),
        (
            "non-image",
            "starting point 'sp-specific' is not an image-backed Layer-4 artifact",
        ),
        (
            "missing-ref",
            "starting point 'sp-specific' is missing a provider-native image reference",
        ),
    ] {
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);
        let result = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
            )),
            None,
            unexpected_mode_starting_point_query,
            move |id| {
                assert_eq!(id, "sp-specific");
                async move { anyhow::bail!("{diagnostic}") }
            },
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("specific ID failure must not materialize")
            },
        )
        .await;
        let error = match result {
            Ok(image) => panic!("{case} exact ID should fail closed, got image {image:?}"),
            Err(error) => error,
        };

        assert!(
            error.to_string().contains(diagnostic),
            "{case} diagnostic should fail closed clearly, got: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{case} exact ID failure must not materialize"
        );
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_dirty_starting_point_validates_delta_through_materializer() {
    let _log = create_test_log("vm-dirty-starting-point-validates-delta-through-materializer");
    let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let selections = std::sync::Arc::clone(&selection_calls);
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let image = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Dirty),
        None,
        move |_mode| async move {
            selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Some(
                "agent-harbor-local-vm:commit-only-stale-dirty".to_string(),
            ))
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("agent-harbor-local-vm:exact-delta-cache-hit".to_string())
        },
    )
    .await
    .expect("dirty should validate the current delta through materialization");

    assert_eq!(
        image.as_deref(),
        Some("agent-harbor-local-vm:exact-delta-cache-hit"),
        "VM dirty must return the materializer's exact-key cache result"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "dirty VM resolution must invoke materialization exactly once"
    );
    assert_eq!(
        selection_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "dirty VM resolution must never query the commit-only artifact selector"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_dirty_starting_point_materializer_error_propagates() {
    let _log = create_test_log("vm-dirty-starting-point-materializer-error");
    let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let selections = std::sync::Arc::clone(&selection_calls);
    let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::clone(&materialize_calls);

    let error = super::resolve_vm_starting_point_image_with(
        None,
        Some(&StartingPointMode::Dirty),
        None,
        move |_mode| async move {
            selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(None)
        },
        unexpected_exact_starting_point_query,
        vm_starting_point_image_exists,
        move || async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("current dirty VM delta materialization failed")
        },
    )
    .await
    .expect_err("dirty VM materialization errors must propagate");

    assert!(
        error.to_string().contains("current dirty VM delta materialization failed"),
        "dirty VM failure must retain the materializer diagnostic: {error:#}"
    );
    assert_eq!(
        materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        selection_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "dirty VM resolution must bypass commit-only selection when materialization fails"
    );
}

// ---------------------------------------------------------------------------
// VM orchestrator selection (Dev-VM-Sessions.md M1)
// ---------------------------------------------------------------------------

/// The `(vm_orchestrator, vm_guest_os)` pair whose legacy image-backed
/// starting-point resolver is wired up on THIS host, or `None` where no
/// pair is.
///
/// [`supports_legacy_linux_vm_starting_points`] accepts only QEMU/auto on
/// Linux and *explicit* Tart with a Linux guest on macOS. A test that
/// hard-codes `("qemu", "linux")` and then asserts on a starting-point
/// failure therefore does not merely lose coverage off Linux — it takes the
/// unsupported-runtime early return and fails with "the selected VM runtime
/// does not support legacy image-backed starting points" instead of the
/// error it was written to assert. Choosing the locally supported pair keeps
/// the SAME production path under test on every host, which is strictly
/// better than trading a red run for a skipped one.
///
/// `None` is the genuine no-runtime case (currently Windows, where the
/// resolver supports nothing at all); callers record that through the CI
/// skip tracker so it stays visible rather than silent.
fn legacy_starting_point_vm_orchestrator() -> Option<(&'static str, &'static str)> {
    if cfg!(target_os = "linux") {
        Some(("qemu", "linux"))
    } else if cfg!(target_os = "macos") {
        Some(("tart", "linux"))
    } else {
        None
    }
}

/// Regression: [`legacy_starting_point_vm_orchestrator`] must name a pair
/// the production predicate actually accepts.
///
/// Without this, a change to `supports_legacy_linux_vm_starting_points`
/// would silently push every test that uses the helper back onto the
/// unsupported-runtime early return — the exact failure mode the helper
/// exists to remove, and one that only shows up as a confusing assertion
/// message far away from the cause.
#[test]
#[serial_test::parallel(env)]
fn locally_supported_vm_orchestrator_reaches_the_legacy_starting_point_resolver() {
    match legacy_starting_point_vm_orchestrator() {
        Some((orchestrator, guest_os)) => {
            assert!(
                supports_legacy_linux_vm_starting_points(orchestrator, guest_os),
                "({orchestrator}, {guest_os}) must reach the legacy starting-point \
                 resolver on this platform"
            );
            assert!(
                !legacy_linux_vm_starting_point_providers(orchestrator).is_empty(),
                "({orchestrator}, {guest_os}) must have configured starting-point providers"
            );
        }
        // Reporting `None` is only honest if the predicate really rejects
        // every runtime here; otherwise the helper would be skipping tests
        // on a platform that can in fact run them.
        None => {
            for (orchestrator, guest_os) in
                [("qemu", "linux"), ("auto", "linux"), ("tart", "linux")]
            {
                assert!(
                    !supports_legacy_linux_vm_starting_points(orchestrator, guest_os),
                    "this platform was reported as having no legacy \
                     starting-point runtime, yet ({orchestrator}, {guest_os}) is accepted"
                );
            }
        }
    }
}

/// Give `args` the spec the built-in `profile` resolves to (against no
/// configuration layers), as `AgentStartArgs::run` does before anything else.
pub(super) fn set_test_sandbox(args: &mut AgentStartArgs, profile: &str) {
    args.resolved_sandbox = None;
    args.sandbox_selection = crate::sandbox_selection::SandboxSelectionArgs::of_profile(profile);
    args.sandbox_config = Some(std::sync::Arc::new(Default::default()));
    args.resolve_sandbox(&[]).expect("a built-in profile resolves");
}

/// Build a minimal `AgentStartArgs` for orchestrator-selection tests.
///
/// We need a fully-populated value because `AgentStartArgs` has dozens of
/// fields without `Default`. We only override the orchestrator-related
/// fields per call; everything else is set to safe placeholders that
/// don't affect `create_vm_orchestrator` or `validate_args`.
pub(super) fn vm_orch_test_args(
    sandbox_type: &str,
    vm_orchestrator: &str,
    vm_guest_os: &str,
) -> AgentStartArgs {
    let mut args = AgentStartArgs {
        session_state_dir: None,
        agent: AgentSoftware::Claude,
        account: None,
        account_hint: None,
        accounts_strategy: None,
        non_interactive: false,
        branch: None,
        executor: None,
        requires: Vec::new(),
        server: None,
        attach: false,
        attach_split: None,
        role: None,
        labels: Vec::new(),
        prompt_snapshot: None,
        resolved_prompt: Default::default(),
        output_format: OutputFormat::Text,
        agent_ui_style: AgentUiStyle::Native,
        strict_output_spec: false,
        llm_api: None,
        llm_api_key: None,
        llm_api_proxy_url: None,
        wait_out_session_limit_up_to: None,
        working_copy: WorkingCopyMode::Isolated,
        fs_snapshots: FsSnapshotsType::Auto,
        continuous_snapshots: None,
        home_isolation: HomeIsolationMode::Isolated,
        cwd: None,
        collect_output_files: Vec::new(),
        resume_session_file: None,
        resume_recover_cwd: None,
        seed_dir: None,
        secret_shield_off: None,
        acp_agent_cmd: None,
        from_snapshot: None,
        starting_point: None,
        sandbox_selection: Default::default(),
        sandbox_overrides: Default::default(),
        resolved_sandbox: None,
        sandbox_settings: Default::default(),
        sandbox_config: None,
        seccomp: None,
        seccomp_debug: None,
        allow_web_search: false,
        model: None,
        codex_model: None,
        copilot_model: None,
        claude_model: None,
        gemini_model: None,
        grok_model: None,
        muse_model: None,
        zcode_model: None,
        minimax_code_model: None,
        prompt: Some("test".to_string()),
        agent_flags: None,
        mcp_config: None,
        task_manager_socket: None,
        session_id: None,
        task_executor: TaskExecutorEngine::Native,
        auto_answer: None,
        auto_answer_timing: None,
        nodejs_interpreter: "auto".to_string(),
        vm_orchestrator: vm_orchestrator.to_string(),
        vm_guest_os: vm_guest_os.to_string(),
        aws_doctor: Default::default(),
        vm_name: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        use_desktop_skill: false,
        print_launch_secret_needs: false,
        show_agent_config: false,
        with_extras: Vec::new(),
        without_extras: Vec::new(),
        role_with_extras: Vec::new(),
        role_without_extras: Vec::new(),
        data_sources: Vec::new(),
        data_sources_write: Vec::new(),
        directory_exposure: Default::default(),
        ah_lib: ah_lib_loader::AhLib::default(),
        extra_mcp_servers: vec![],
        monitor_bootstrap: None,
        manager_feed: None,
        acp_stdio: false,
        prefix_normalization: None,
        launch_affinity: Default::default(),
        proxy_note: None,
        agent_config_probed_version: Default::default(),
        agent_config_session_dir: Default::default(),
        #[cfg(target_os = "linux")]
        granted_paths: Default::default(),
        agent_config_experiment_flag: Default::default(),
        launch_prompt_recorder: None,
        notification_section_follow_up: None,
        adopted_session_row: None,
        launch_stop_signals: None,
        remote_llm_proxy: None,
        description: None,
        passthrough_args: Vec::new(),
        no_record: true,
        no_monitoring: false,
        no_viewer: false,
        allowed_sudo_commands: None,
        allow_dynamic_sudo: false,
        sudo_run_as: None,
        no_sudo_daemon: false,
        allow_dynamic_domains: false,
        priority: None,
        allowed_tools: None,
        read_only_workspace: false,
        mount_ro: Vec::new(),
    };
    // `local` here is the old "no sandbox" default of these fixtures.
    set_test_sandbox(
        &mut args,
        if sandbox_type == "local" {
            "disabled"
        } else {
            sandbox_type
        },
    );
    args
}

// -----------------------------------------------------------------------
// Remote Mode M1: Direct API `agent start` dispatch.
//
// `ah --api-base-url <url> agent start …` must create the task/session on
// the remote server and NOT spawn a local daemon / run the local executor.
// See `specs/Remote-Mode.md` §4 and
// `milestones/Remote-Mode/milestones/001-m1-direct-api-base-url.milestones.org`.
// -----------------------------------------------------------------------

/// Serializes the tests that mutate process-global env vars
/// (`AH_API_BASE_URL`, `AH_DAEMON_PID_FILE`) so cargo's parallel test
/// execution cannot cross-contaminate them.
static DIRECT_REMOTE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// An in-process REST stub that records POST `/api/v1/tasks` hits and
/// returns a canned [`CreateTaskResponse`]. Returns the stub base URL.
async fn spawn_create_task_probe_server(
    hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> String {
    use std::sync::atomic::Ordering;
    let app = axum::Router::new().route(
        "/api/v1/tasks",
        axum::routing::post(move || {
            let hits = std::sync::Arc::clone(&hits);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                axum::Json(serde_json::json!({
                    "task_id": "task-remote-1",
                    "session_ids": ["sess-remote-1"],
                    "status": "queued",
                    "links": {
                        "self": "/api/v1/tasks/task-remote-1",
                        "events": "/api/v1/tasks/task-remote-1/events",
                        "logs": "/api/v1/tasks/task-remote-1/logs"
                    }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind create-task probe stub");
    let addr = listener.local_addr().expect("create-task stub local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// `ah --api-base-url http://127.0.0.1:<port> agent start …` creates the
/// task on that remote server (a POST landing on the `--api-base-url` host)
/// and never spawns a local daemon or runs the local executor.
#[tokio::test]
#[serial_test::serial(env)]
async fn test_api_base_url_agent_start_dispatches_remotely() {
    let _env = crate::test_env::EnvSnapshot::take();
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _guard = DIRECT_REMOTE_ENV_LOCK.lock().await;

    // Point the daemon PID file at a path that does not exist. Only the
    // local-daemon path reads (and its spawn writes) this file; asserting
    // it stays absent after dispatch proves auto-daemonization never ran.
    let pid_dir = tempfile::tempdir().expect("tempdir");
    let pid_file = pid_dir.path().join("daemon.pid");
    // SAFETY: env access is serialized by `DIRECT_REMOTE_ENV_LOCK`.
    unsafe {
        std::env::set_var("AH_DAEMON_PID_FILE", &pid_file);
        std::env::remove_var("AH_API_BASE_URL");
    }

    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let base_url = spawn_create_task_probe_server(std::sync::Arc::clone(&hits)).await;

    // `main.rs` re-exports `--api-base-url` into `AH_API_BASE_URL`; mirror
    // that here so the production resolver picks the Direct API endpoint.
    // SAFETY: still under the env lock.
    unsafe {
        std::env::set_var("AH_API_BASE_URL", &base_url);
    }

    let args = vm_orch_test_args("local", "auto", "auto");

    // The dispatch decision: `run()` short-circuits to the remote server.
    assert_eq!(
        args.direct_remote_base_url(),
        Some(base_url.clone()),
        "the --api-base-url endpoint must select Direct API dispatch"
    );

    // The production dispatch creates the task on the remote server.
    let response = args
        .dispatch_direct_remote(&base_url)
        .await
        .expect("agent start must create the task on the --api-base-url server");
    assert_eq!(response.task_id, "task-remote-1");
    assert_eq!(response.session_ids, vec!["sess-remote-1".to_string()]);

    // The create request landed on the direct server exactly once.
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the create-task request must be sent directly to the --api-base-url server"
    );

    // No daemon PID file was created → no local daemon was spawned and the
    // local/VM executor never ran.
    assert!(
        !pid_file.exists(),
        "remote agent start must bypass auto-daemonization; no daemon PID file may be written"
    );

    // SAFETY: still under the env lock.
    unsafe {
        std::env::remove_var("AH_API_BASE_URL");
        std::env::remove_var("AH_DAEMON_PID_FILE");
    }
}

/// The remote request faithfully carries the invocation's prompt, agent,
/// and model; an empty prompt is refused before any network call.
#[test]
#[serial_test::parallel(env)]
fn direct_remote_task_request_carries_agent_prompt_and_model() {
    let mut args = vm_orch_test_args("local", "auto", "auto");
    args.agent = AgentSoftware::Claude;
    args.prompt = Some("do the thing".to_string());
    args.claude_model = Some("opus".to_string());

    let request = args
        .build_direct_remote_task_request()
        .expect("a prompted agent start builds a remote task request");
    assert_eq!(request.prompt, "do the thing");
    assert_eq!(request.agents.len(), 1);
    assert_eq!(request.agents[0].agent.software, AgentSoftware::Claude);
    assert_eq!(request.agents[0].model, "opus");

    // A missing prompt is refused (the REST contract rejects an empty one).
    args.prompt = None;
    let err = args
        .build_direct_remote_task_request()
        .expect_err("remote agent start without a prompt must be refused");
    assert!(
        format!("{err:#}").contains("requires a prompt"),
        "error should explain the missing prompt: {err:#}"
    );
}

/// Direct dispatch must refuse isolation options it cannot represent before
/// creating a task that would execute with weaker server defaults.
#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_remote_refuses_unrepresentable_isolation_before_task_creation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let log = create_test_log("direct-remote-isolation");
    let _failure_log = FailureLog(log.clone());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let base = spawn_create_task_probe_server(hits.clone()).await;
    let mut cases = Vec::new();
    for sandbox_type in ["local", "vm", "devcontainer"] {
        let mut args = vm_orch_test_args("local", "auto", "auto");
        // An explicit selection of each kind is a request about the server.
        set_test_sandbox(&mut args, sandbox_type);
        cases.push(args);
    }
    let mut network = vm_orch_test_args("local", "auto", "auto");
    network.sandbox_overrides.allow_network = Some(false);
    cases.push(network);
    let mut seccomp = vm_orch_test_args("local", "auto", "auto");
    seccomp.seccomp = Some(true);
    cases.push(seccomp);
    for (orchestrator, guest) in [("qemu", "auto"), ("auto", "linux")] {
        cases.push(vm_orch_test_args("local", orchestrator, guest));
    }
    let mut named_vm = vm_orch_test_args("local", "auto", "auto");
    named_vm.vm_name = Some("review-vm".to_string());
    cases.push(named_vm);
    // Self-Hosted-Fleet M14 review: a launcher with `--server` drops its
    // implicit local sandbox, so these must be refused on their own.
    let mut read_only = vm_orch_test_args("local", "auto", "auto");
    read_only.read_only_workspace = true;
    cases.push(read_only);
    let mut static_mode = vm_orch_test_args("local", "auto", "auto");
    static_mode.sandbox_overrides.mode = Some(crate::sandbox::SandboxModeArg::Static);
    cases.push(static_mode);

    let mut rejected = 0;
    for args in cases {
        let result = args.dispatch_direct_remote(&base).await;
        append_test_log(
            &log,
            &format!("sandbox={} result={result:?}", args.sandbox_profile_name()),
        );
        if let Err(error) = result {
            let message = error.to_string();
            assert!(
                message.contains("isolation") || message.contains("execution target"),
                "{error:#}"
            );
            rejected += 1;
        }
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no task may be created after dropping isolation policy"
    );
    assert_eq!(rejected, 10);
}

/// The Direct API request carries the launch's Extension selection.
#[test]
#[serial_test::parallel(env)]
fn direct_remote_task_request_carries_the_extension_selection() {
    // Department SaaS Connectors M8 (platform TPWI rule 11, decision 13): the
    // Direct API request delivers the launch's selection as its `extensions`; one
    // with no selection sends none, as before.
    let mut args = vm_orch_test_args("local", "auto", "auto");
    args.prompt = Some("do the thing".to_string());
    assert_eq!(
        args.build_direct_remote_task_request().unwrap().extensions,
        None
    );

    args.with_extras = vec![
        "repo-stats@1.2.0:window=30d".to_string(),
        "figma".to_string(),
    ];
    args.without_extras = vec!["spec-review".to_string()];
    args.role_with_extras = vec!["reviewer:gamma:depth=2".to_string()];
    args.role_without_extras = vec!["reviewer:delta".to_string()];
    let extras = args
        .build_direct_remote_task_request()
        .unwrap()
        .extensions
        .expect("the selection is delivered");
    let mut pinned =
        ah_rest_api_contract::ExtensionsWithEntry::from("repo-stats@1.2.0".to_string());
    pinned.options = Some([("window".to_string(), "30d".to_string())].into_iter().collect());
    let mut gamma = ah_rest_api_contract::ExtensionsWithEntry::name("gamma");
    gamma.options = Some([("depth".to_string(), "2".to_string())].into_iter().collect());
    assert_eq!(
        extras,
        ah_rest_api_contract::ExtensionsRequest {
            with: vec![
                pinned,
                ah_rest_api_contract::ExtensionsWithEntry::name("figma")
            ],
            without: vec!["spec-review".to_string()],
            roles: [(
                "reviewer".to_string(),
                ah_rest_api_contract::RoleExtensionsRequest {
                    with: vec![gamma],
                    without: vec!["delta".to_string()],
                },
            )]
            .into_iter()
            .collect(),
        }
    );
}

/// A selector that cannot be put into the request refuses the launch before
/// anything reaches the server, naming it, rather than being dropped.
#[tokio::test]
#[serial_test::parallel(env)]
async fn direct_remote_refuses_an_undeliverable_selection_before_task_creation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let base = spawn_create_task_probe_server(hits.clone()).await;
    for (with, role_with) in [
        (vec!["repo-stats:no-equals-sign".to_string()], Vec::new()),
        (Vec::new(), vec!["no-role-separator".to_string()]),
    ] {
        let mut args = vm_orch_test_args("local", "auto", "auto");
        // The server target, as `--server` names it: a launch without one is
        // a local launch, which resolves the selection here instead.
        args.server = Some(base.clone());
        args.prompt = Some("do the thing".to_string());
        args.with_extras = with;
        args.role_with_extras = role_with;
        let error = args
            .dispatch_direct_remote(&base)
            .await
            .expect_err("an undeliverable selection is refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("cannot be delivered") && message.contains("not started without it"),
            "{message}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing reaches the server");
}

/// Decision 18 (D2): a session under a third-party grant is not handed off to
/// a remote REST target. Under `AH_THIRD_PARTY_GRANT` a Direct API start is
/// refused before the server is contacted, naming the grant and the rule,
/// whether or not it names `--executor`: platform TPWI rule 11 lists
/// `ah agent start --executor` among the hand-offs that refuse. The negative
/// control: with no grant, both starts are sent.
#[tokio::test]
#[serial_test::serial(env)]
async fn direct_remote_under_a_third_party_grant_is_refused_with_or_without_an_executor() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env = crate::test_env::EnvSnapshot::take();
    let _guard = DIRECT_REMOTE_ENV_LOCK.lock().await;
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let base = spawn_create_task_probe_server(hits.clone()).await;

    for executor in [None, Some("exec-1")] {
        let mut args = vm_orch_test_args("local", "auto", "auto");
        // The server target, as `--server` names it: a launch without one is
        // a local launch, which resolves the selection here instead.
        args.server = Some(base.clone());
        args.prompt = Some("do the thing".to_string());
        args.with_extras = vec!["repo-stats".to_string()];
        args.executor = executor.map(str::to_string);

        // SAFETY: env access is serialized by `serial(env)` and the lock.
        unsafe {
            std::env::set_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV, "1");
        }
        let before = hits.load(Ordering::SeqCst);
        let error = args
            .dispatch_direct_remote(&base)
            .await
            .expect_err("a remote REST target is refused under the grant");
        let message = format!("{error:#}");
        assert!(
            message.contains("third-party grant") && message.contains("decision 18"),
            "executor {executor:?}: {message}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before,
            "executor {executor:?}: nothing reaches the server"
        );

        // Negative control: the same start with no grant is sent.
        // SAFETY: still serialized.
        unsafe {
            std::env::remove_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV);
        }
        args.dispatch_direct_remote(&base).await.unwrap_or_else(|error| {
            panic!("executor {executor:?}: sent without a grant: {error:#}")
        });
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before + 1,
            "executor {executor:?}: the request is sent without a grant"
        );
    }
}

/// Omitting this field lets the remote executor default to in-place writes
/// even when the caller selected an isolated working copy.
#[test]
#[serial_test::parallel(env)]
fn direct_remote_preserves_working_copy_isolation() {
    let log = create_test_log("direct-remote-working-copy");
    let _failure_log = FailureLog(log.clone());
    for (mode, wire_mode) in [
        (WorkingCopyMode::Isolated, "snapshot"),
        (WorkingCopyMode::CowOverlay, "overlay"),
        (WorkingCopyMode::Worktree, "git_worktree"),
        (WorkingCopyMode::InPlace, "in_place"),
    ] {
        let mut args = vm_orch_test_args("local", "auto", "auto");
        args.working_copy = mode;
        let request = args.build_direct_remote_task_request().unwrap();
        append_test_log(
            &log,
            &format!("mode={mode:?} wire={:?}", request.working_copy_mode),
        );
        assert_eq!(request.working_copy_mode.as_deref(), Some(wire_mode));
    }
}

/// FM23: `--label k=v` is carried on the task request of a server launch, and
/// a launch on this machine refuses it instead of dropping it.
#[test]
#[serial_test::parallel(env)]
fn launch_labels_ride_the_direct_remote_request_and_local_launches_refuse_them() {
    let mut args = vm_orch_test_args("local", "auto", "auto");
    args.labels = vec![
        "ah.conversation=conv-9".to_string(),
        "campaign=fm23".to_string(),
    ];
    args.server = Some("http://127.0.0.1:1".to_string());
    let request = args.build_direct_remote_task_request().unwrap();
    assert_eq!(
        request.labels.get("ah.conversation").map(String::as_str),
        Some("conv-9")
    );
    assert_eq!(
        request.labels.get("campaign").map(String::as_str),
        Some("fm23")
    );

    args.labels = vec!["no-equals".to_string()];
    let error = args.build_direct_remote_task_request().unwrap_err().to_string();
    assert!(error.contains("k=v"), "{error}");
    for bad in [
        "=v",
        "a b=c",
        "ah.manager.role=x",
        "ah.workspace.id=1",
        "AH.Launch.slot=1",
        "agentHarbor.budget=1",
    ] {
        args.labels = vec![bad.to_string()];
        let error = args.build_direct_remote_task_request().unwrap_err().to_string();
        assert!(
            error.contains(bad.split('=').next().unwrap()) || error.contains("k=v"),
            "{bad}: {error}"
        );
    }
    args.labels = vec!["a=1".to_string(), "a=2".to_string()];
    assert!(
        args.build_direct_remote_task_request().is_err(),
        "conflicting duplicate"
    );

    // No server named: nothing could carry the label.
    args.labels = vec!["a=b".to_string()];
    args.server = None;
    if args.direct_remote_base_url().is_none() {
        let error = args.validate_args().unwrap_err().to_string();
        assert!(
            error.contains("--label") && error.contains("server"),
            "{error}"
        );
    }
}

// -----------------------------------------------------------------------
// Execution-target guard
//
// `ah agent start` / `ah codex` accept `--vm-orchestrator`,
// `--vm-guest-os`, `--vm-name` and an image-artifact `--starting-point`
// independently of `--sandbox --sandbox-type vm`. Before the guard those
// flags were parsed and then silently dropped, and the agent ran on the
// host in a local sandbox while the operator believed it was confined to a
// VM. These cells pin the refusal, pin the dispatch decision on the
// accepted side (`execution_target()` is what `run()` branches on, so no VM
// is booted), and pin that ordinary local selectors are NOT over-refused.
// -----------------------------------------------------------------------

/// Build args with explicit control over the two flags that select the
/// execution target (`vm_orch_test_args` takes `local` as "no sandbox").
fn execution_target_args(
    sandbox: bool,
    sandbox_type: &str,
    vm_orchestrator: &str,
    vm_guest_os: &str,
) -> AgentStartArgs {
    let mut args = vm_orch_test_args(sandbox_type, vm_orchestrator, vm_guest_os);
    set_test_sandbox(&mut args, if sandbox { sandbox_type } else { "disabled" });
    args
}

/// A syntactically valid Layer-4 image-artifact starting-point id, in the
/// exact shape `StartingPointArtifact::compute_identity` mints.
const IMAGE_ARTIFACT_STARTING_POINT_ID: &str =
    "sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7";

#[test]
#[serial_test::parallel(env)]
fn image_artifact_starting_point_ids_are_distinguished_from_snapshot_ids() {
    let log = create_test_log("image-artifact-starting-point-id-shape");
    let _failure_log = FailureLog(log.clone());

    assert!(is_image_artifact_starting_point_id(
        IMAGE_ARTIFACT_STARTING_POINT_ID
    ));
    // Filesystem-snapshot starting points carry provider-generated ids and
    // must stay usable on the host-local path.
    assert!(!is_image_artifact_starting_point_id("sp-host-19af3c-7"));
    assert!(!is_image_artifact_starting_point_id("sp-7"));
    assert!(!is_image_artifact_starting_point_id("clean"));
    // Right prefix, wrong digest length / alphabet: not an artifact id.
    assert!(!is_image_artifact_starting_point_id(
        "sp-artifact-sha256-abc"
    ));
    assert!(!is_image_artifact_starting_point_id(
        "sp-artifact-sha256-zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
    ));

    append_test_log(&log, "artifact ids separated from snapshot ids");
}

#[test]
#[serial_test::parallel(env)]
fn vm_selectors_with_local_sandbox_target_are_refused_before_launch() {
    let log = create_test_log("vm-selectors-refused-on-local-target");
    let _failure_log = FailureLog(log.clone());

    let mut args = execution_target_args(true, "local", "qemu", "linux");
    args.vm_name = Some("ah-dev-vm".to_string());

    // Pinning the dispatch decision: `run()` branches on this value, and it
    // is not the VM branch.
    assert_eq!(args.execution_target(), ExecutionTarget::LocalSandbox);

    let error = args
        .validate_args()
        .expect_err("a VM-only selector on a host-local target must be refused");
    let message = format!("{error:#}");
    assert!(message.contains("--vm-orchestrator qemu"), "{message}");
    assert!(message.contains("--vm-guest-os linux"), "{message}");
    assert!(message.contains("--vm-name ah-dev-vm"), "{message}");
    assert!(
        message.contains("require a VM execution target"),
        "{message}"
    );
    assert!(
        message.contains("the host-local sandbox (--sandbox-profile local)"),
        "{message}"
    );
    assert!(message.contains("--sandbox-profile vm"), "{message}");

    append_test_log(&log, "local target refused the VM selectors");
}

#[test]
#[serial_test::parallel(env)]
fn vm_selectors_without_any_sandbox_are_refused_before_launch() {
    let log = create_test_log("vm-selectors-refused-on-host-target");
    let _failure_log = FailureLog(log.clone());

    let args = execution_target_args(false, "local", "qemu", "auto");
    assert_eq!(args.execution_target(), ExecutionTarget::Host);

    let error = args
        .validate_args()
        .expect_err("a VM-only selector with no sandbox must be refused");
    let message = format!("{error:#}");
    assert!(message.contains("--vm-orchestrator qemu"), "{message}");
    assert!(
        message.contains("the host itself (no sandbox is enabled)"),
        "{message}"
    );
    assert!(
        message.contains("Enable the sandbox and pass --sandbox-profile vm"),
        "{message}"
    );

    append_test_log(&log, "no-sandbox target refused the VM selectors");
}

#[test]
#[serial_test::parallel(env)]
fn vm_selectors_with_devcontainer_target_are_refused_before_launch() {
    let log = create_test_log("vm-selectors-refused-on-devcontainer-target");
    let _failure_log = FailureLog(log.clone());

    let args = execution_target_args(true, "devcontainer", "qemu", "auto");
    assert_eq!(args.execution_target(), ExecutionTarget::Devcontainer);

    let error = args
        .validate_args()
        .expect_err("a VM-only selector on a devcontainer target must be refused");
    let message = format!("{error:#}");
    assert!(message.contains("--vm-orchestrator qemu"), "{message}");
    assert!(
        message.contains("a devcontainer executor (--sandbox-profile devcontainer)"),
        "{message}"
    );
    assert!(message.contains("--sandbox-profile vm"), "{message}");

    append_test_log(&log, "devcontainer target refused the VM-only selector");
}

#[test]
#[serial_test::parallel(env)]
fn vm_selectors_with_vm_target_are_accepted_and_dispatch_to_the_vm() {
    let log = create_test_log("vm-selectors-accepted-on-vm-target");
    let _failure_log = FailureLog(log.clone());

    let mut args = execution_target_args(true, "vm", "qemu", "linux");
    args.vm_name = Some("ah-dev-vm".to_string());

    args.validate_args().expect("a VM selector on a VM target must be accepted");
    // The accepted side asserts the dispatch decision rather than booting a
    // VM: `run()` takes its VM branch on exactly this value.
    assert_eq!(args.execution_target(), ExecutionTarget::Vm);

    append_test_log(
        &log,
        "VM target accepted the VM selectors and dispatches to run_in_vm",
    );
}

#[test]
#[serial_test::parallel(env)]
fn image_artifact_starting_point_with_local_target_is_refused_before_launch() {
    let log = create_test_log("image-artifact-starting-point-refused-on-local-target");
    let _failure_log = FailureLog(log.clone());

    let mut args = execution_target_args(true, "local", "auto", "auto");
    args.starting_point = Some(StartingPointMode::Specific(
        ah_domain_types::starting_point::StartingPointId::new(IMAGE_ARTIFACT_STARTING_POINT_ID),
    ));

    let error = args
        .validate_args()
        .expect_err("an image-artifact starting point on a host-local target must be refused");
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!(
            "--starting-point {IMAGE_ARTIFACT_STARTING_POINT_ID}"
        )),
        "{message}"
    );
    assert!(
        message.contains("requires a VM or devcontainer execution target"),
        "{message}"
    );
    assert!(
        message.contains("--sandbox-profile vm (or --sandbox-profile devcontainer)"),
        "{message}"
    );

    append_test_log(
        &log,
        "image-artifact starting point refused on local target",
    );
}

#[test]
#[serial_test::parallel(env)]
fn image_artifact_starting_point_is_accepted_by_both_image_backed_targets() {
    let log = create_test_log("image-artifact-starting-point-accepted-on-image-targets");
    let _failure_log = FailureLog(log.clone());

    for (sandbox_type, expected) in [
        ("vm", ExecutionTarget::Vm),
        ("devcontainer", ExecutionTarget::Devcontainer),
    ] {
        let mut args = execution_target_args(true, sandbox_type, "auto", "auto");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new(IMAGE_ARTIFACT_STARTING_POINT_ID),
        ));
        args.validate_args()
            .unwrap_or_else(|error| panic!("{sandbox_type} must accept it: {error:#}"));
        assert_eq!(args.execution_target(), expected);
    }

    append_test_log(
        &log,
        "image-artifact starting point accepted by vm and devcontainer",
    );
}

/// The over-refusal guard: `--starting-point` MODE values drive host-local
/// workspace provisioning (`resolve_starting_point_record` in
/// `agent/workspace.rs` handles `auto`/`clean`/`dirty`), so they must keep
/// working on a host-local target.
#[test]
#[serial_test::parallel(env)]
fn starting_point_modes_and_snapshot_ids_stay_accepted_on_local_targets() {
    let log = create_test_log("starting-point-modes-accepted-on-local-target");
    let _failure_log = FailureLog(log.clone());

    for mode in [
        StartingPointMode::Auto,
        StartingPointMode::Clean,
        StartingPointMode::Dirty,
        StartingPointMode::Specific(ah_domain_types::starting_point::StartingPointId::new(
            "sp-host-19af3c-7",
        )),
    ] {
        let mut args = execution_target_args(true, "local", "auto", "auto");
        args.starting_point = Some(mode.clone());
        args.validate_args()
            .unwrap_or_else(|error| panic!("{mode:?} must stay accepted locally: {error:#}"));
        assert_eq!(args.execution_target(), ExecutionTarget::LocalSandbox);
    }

    append_test_log(&log, "MODE selectors and snapshot ids not over-refused");
}

#[test]
#[serial_test::parallel(env)]
fn non_local_sandbox_type_with_no_sandbox_is_refused_before_launch() {
    let log = create_test_log("non-local-sandbox-type-without-sandbox-refused");
    let _failure_log = FailureLog(log.clone());

    // `--sandbox-type vm` now selects the `vm` profile by itself (it no longer
    // needs `--sandbox`), so the contradiction that remains is selecting it
    // beside `--no-sandbox`: refused, not run on the host.
    let mut args = capture_test_args("claude", &["--sandbox-type", "vm", "--no-sandbox"]);
    args.sandbox_config = Some(std::sync::Arc::new(Default::default()));
    let error = args.resolve_sandbox(&[]).expect_err("two selections must be refused");
    let message = format!("{error:#}");
    assert!(message.contains("sandbox_keys_conflict"), "{message}");
    assert!(message.contains("--no-sandbox"), "{message}");

    // Alone, it selects the VM target.
    let mut args = capture_test_args("claude", &["--sandbox-type", "vm"]);
    args.sandbox_config = Some(std::sync::Arc::new(Default::default()));
    args.resolve_sandbox(&[]).expect("resolves");
    assert_eq!(args.execution_target(), ExecutionTarget::Vm);

    append_test_log(&log, "a non-local sandbox type beside --no-sandbox refused");
}

#[tokio::test]
#[serial_test::serial(env, review_credential_env)]
async fn projected_credential_storage_resolves_across_private_ah_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    let log = create_test_log("projected-credential-storage-override");
    let projection_root = tempfile::tempdir().expect("projection root");
    let private_ah_home = tempfile::tempdir().expect("private AH_HOME");
    let storage_path = projection_root.path().join("credentials");
    let mut projected_config = ah_credentials::CredentialsConfig::default()
        .with_base_config_dir(projection_root.path().to_path_buf());
    projected_config.storage_path = Some(storage_path.clone());

    let mut account =
        ah_credentials::Account::new("review-selected".to_string(), AgentSoftware::Claude);
    account.add_alias("review-selected-alias".to_string());
    let mut registry = ah_credentials::types::AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&projected_config, &registry)
        .await
        .expect("save projected registry");
    ah_credentials::storage::write_credential_file(
        &projected_config,
        &account.name,
        &account.agent,
        account.encrypted,
        br#"{"claudeAiOauth":{"accessToken":"projected-marker"}}"#,
    )
    .await
    .expect("write projected credential");

    let _ah_home = EnvVarGuard::set_path("AH_HOME", private_ah_home.path());
    let _storage_override = EnvVarGuard::set_path(CREDENTIALS_STORAGE_OVERRIDE_ENV, &storage_path);
    let mut args = vm_orch_test_args("local", "auto", "auto");
    args.account = Some("review-selected-alias".to_string());
    args.non_interactive = true;

    let loaded_config = args.load_credentials_config().unwrap_or_else(|error| {
        panic!(
            "load projected config failed: {error:#}; test log: {} ({} bytes)",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        )
    });
    assert_eq!(
        loaded_config.storage_path.as_deref(),
        Some(storage_path.as_path()),
        "internal storage override must win over private AH_HOME; test log: {}",
        log.display()
    );

    let resolved = args.resolve_credentials(None).await.unwrap_or_else(|error| {
        panic!(
            "resolve projected account failed: {error:#}; test log: {} ({} bytes)",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        )
    });
    match resolved {
        ResolvedCredentials::Account(resolved_account) => {
            assert_eq!(resolved_account.name, account.name);
            assert_eq!(resolved_account.aliases, account.aliases);
        }
        ResolvedCredentials::EnvironmentFallback => panic!(
            "projected explicit account must not fall back to ambient credentials; test log: {}",
            log.display()
        ),
    }

    let current = StoredAccountCredentialMaterial {
        credentials: serde_json::json!({"claudeAiOauth": {"accessToken": "projected-marker"}}),
        origin: StoredAccountCredentialOrigin::Registry,
        credential_path: ah_credentials::storage::credential_file_path(
            &loaded_config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .expect("projected credential path"),
    };
    assert!(
        args.read_external_host_credentials_if_fresher(&loaded_config, &account, &current,)
            .await
            .expect("projected store should suppress external refresh")
            .is_none(),
        "a staged account must remain authoritative over native host files; test log: {}",
        log.display()
    );
}

#[test]
#[serial_test::parallel(env)]
fn remote_sandboxes_skip_host_workspace_preparation() {
    let vm = vm_orch_test_args("vm", "qemu", "linux");
    assert!(
        vm.skips_host_workspace_prep_for_remote_sandbox(),
        "VM sandbox cwd and starting point resolution happen in the guest"
    );

    let devcontainer = vm_orch_test_args("devcontainer", "auto", "linux");
    assert!(
        devcontainer.skips_host_workspace_prep_for_remote_sandbox(),
        "devcontainer sandbox cwd and starting point resolution happen in the container"
    );

    let local = vm_orch_test_args("local", "auto", "auto");
    assert!(
        !local.skips_host_workspace_prep_for_remote_sandbox(),
        "local sandbox should keep using host-side workspace preparation"
    );
}

#[test]
#[serial_test::parallel(env)]
fn devcontainer_lr2_fallback_fails_before_vm_provisioning() {
    let args = vm_orch_test_args("devcontainer", "devcontainer", "linux");

    let error = args
        .validate_lr2_fallback_supported()
        .expect_err("devcontainer launches require the daemon REST route");

    let message = error.to_string();
    assert!(
        message.contains("/api/v1/vm-sessions/launch")
            && message.contains("cannot boot devcontainers")
            && !message.contains("vm_provisioning supports"),
        "diagnostic should explain the missing daemon route without falling into VM-only provisioning, got: {message}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn qemu_lr2_fallback_fails_before_vm_provisioning() {
    let args = vm_orch_test_args("vm", "qemu", "linux");

    let error = args
        .validate_lr2_fallback_supported()
        .expect_err("qemu launches require the daemon REST route");

    let message = error.to_string();
    assert!(
        message.contains("/api/v1/vm-sessions/launch")
            && message.contains("cannot boot this VM backend")
            && !message.contains("vm_provisioning supports"),
        "diagnostic should explain the missing daemon route without falling into stale VM provisioning, got: {message}"
    );
}

#[test]
#[serial_test::serial(env)]
fn qemu_vm_orchestrator_is_not_hardcoded_as_unimplemented() {
    let _env = crate::test_env::EnvSnapshot::take();
    // The QEMU orchestrator creates its state directory under `$HOME`.
    let _profile = crate::test_env::TestUserProfile::enter_with_home();
    let args = vm_orch_test_args("vm", "qemu", "linux");

    match args.create_vm_orchestrator() {
        Ok(orch) => assert_eq!(orch.id(), "qemu"),
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("QEMU orchestrator not available"),
                "explicit qemu should report availability issues, not a hardcoded not-implemented gate; got: {message}"
            );
            assert!(
                !message.contains("not yet implemented"),
                "explicit qemu must not be rejected as unimplemented; got: {message}"
            );
        }
    }
}

/// `--vm-orchestrator gosti` selects the gosti `vm-harness` binding in the
/// in-process `create_vm_orchestrator` path. Construction is infallible
/// (per-host readiness is a runtime `NotAvailable`, not a construction
/// failure), so this always resolves to the gosti orchestrator.
#[test]
#[serial_test::parallel(env)]
fn gosti_vm_orchestrator_selects_the_gosti_binding() {
    let args = vm_orch_test_args("vm", "gosti", "linux");

    let orch = args
        .create_vm_orchestrator()
        .expect("gosti orchestrator construction is infallible");
    assert_eq!(
        orch.id(),
        "gosti",
        "--vm-orchestrator gosti must resolve to the gosti binding"
    );
}

/// The default sandbox VM backend is unchanged: an unset selection resolves
/// to QEMU on Linux, never gosti. `create_vm_orchestrator` for the default
/// `auto`/`qemu` tokens never yields a gosti orchestrator.
#[test]
#[serial_test::serial(env)]
fn default_vm_orchestrator_is_not_gosti() {
    let _env = crate::test_env::EnvSnapshot::take();
    // The QEMU orchestrator creates its state directory under `$HOME`.
    let _profile = crate::test_env::TestUserProfile::enter_with_home();
    for token in ["qemu", "auto"] {
        let args = vm_orch_test_args("vm", token, "linux");
        if let Ok(orch) = args.create_vm_orchestrator() {
            assert_ne!(
                orch.id(),
                "gosti",
                "default token '{token}' must never resolve to gosti; gosti is opt-in only"
            );
        }
    }
}

/// gosti must NOT claim the legacy Linux VM starting-point path — that stays
/// the QEMU/Tart contract. A regression here would wrongly route gosti
/// sessions through the legacy provisioning gate.
#[test]
#[serial_test::parallel(env)]
fn gosti_does_not_support_legacy_linux_vm_starting_points() {
    for guest in ["linux", "auto", "macos"] {
        assert!(
            !super::supports_legacy_linux_vm_starting_points("gosti", guest),
            "gosti must report no legacy Linux VM starting-point support (guest={guest})"
        );
    }
}

#[test]
#[serial_test::parallel(env)]
fn temporary_vm_cleanup_watchdog_args_target_hidden_vm_command() {
    let vm_id = "ah-agent-temporary-123".to_string();
    let args = temporary_vm_cleanup_watchdog_args(&vm_id, "qemu", 12345);
    let args: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();

    assert_eq!(
        args,
        vec![
            OsStr::new("vm"),
            OsStr::new("--orchestrator"),
            OsStr::new("qemu"),
            OsStr::new("cleanup-watchdog"),
            OsStr::new("ah-agent-temporary-123"),
            OsStr::new("--parent-pid"),
            OsStr::new("12345"),
        ],
        "temporary VM sessions must spawn the cleanup watchdog with the owning parent pid"
    );
}

#[test]
#[serial_test::parallel(env)]
fn collect_output_file_wire_path_rejects_workspace_escape() {
    let _log = create_test_log("collect-output-file-path-validation");

    assert_eq!(
        AgentStartArgs::collect_output_file_wire_path(Path::new("target/report.json"))
            .expect("valid relative path"),
        "target/report.json"
    );

    for path in [
        "",
        "/tmp/report.json",
        "../report.json",
        "target/../../report.json",
    ] {
        assert!(
            AgentStartArgs::collect_output_file_wire_path(Path::new(path)).is_err(),
            "path should be rejected: {path}"
        );
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn persist_collected_output_files_writes_under_cwd() {
    use base64::Engine as _;

    let _log = create_test_log("persist-collected-output-files");
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
    args.cwd = Some(tmp.path().to_path_buf());

    let output = AgentOutputFile {
        path: "target/ah-review/report.json".to_string(),
        content_base64: base64::engine::general_purpose::STANDARD
            .encode(br#"{"reviewer":"security","findings":[]}"#),
        error: None,
    };

    args.persist_collected_output_files(&[output])
        .await
        .expect("persist collected output");

    let written = std::fs::read_to_string(tmp.path().join("target/ah-review/report.json"))
        .expect("read persisted output");
    assert_eq!(written, r#"{"reviewer":"security","findings":[]}"#);
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn persist_collected_output_files_refuses_symlinked_leaf() {
    use base64::Engine as _;

    let _log = create_test_log("persist-collected-output-file-symlink-leaf");
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let outside_report = outside.path().join("report.json");
    std::fs::write(&outside_report, "outside").expect("write outside report");
    std::fs::create_dir_all(tmp.path().join("target/ah-review")).expect("create parent");
    std::os::unix::fs::symlink(
        &outside_report,
        tmp.path().join("target/ah-review/report.json"),
    )
    .expect("create symlinked report");

    let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
    args.cwd = Some(tmp.path().to_path_buf());
    let output = AgentOutputFile {
        path: "target/ah-review/report.json".to_string(),
        content_base64: base64::engine::general_purpose::STANDARD.encode(b"host overwrite"),
        error: None,
    };

    let err = args
        .persist_collected_output_files(&[output])
        .await
        .expect_err("symlinked output target must be rejected");

    assert!(
        err.to_string().contains("symlinked collected output"),
        "unexpected error: {err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&outside_report).expect("read outside report"),
        "outside",
        "collected output must not follow a workspace symlink into host files"
    );
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn persist_collected_output_files_refuses_symlinked_parent() {
    use base64::Engine as _;

    let _log = create_test_log("persist-collected-output-file-symlink-parent");
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    std::fs::create_dir_all(tmp.path().join("target")).expect("create target");
    std::os::unix::fs::symlink(outside.path(), tmp.path().join("target/ah-review"))
        .expect("create symlinked parent");

    let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
    args.cwd = Some(tmp.path().to_path_buf());
    let output = AgentOutputFile {
        path: "target/ah-review/report.json".to_string(),
        content_base64: base64::engine::general_purpose::STANDARD.encode(b"host overwrite"),
        error: None,
    };

    let err = args
        .persist_collected_output_files(&[output])
        .await
        .expect_err("symlinked output parent must be rejected");

    assert!(
        err.to_string().contains("symlinked directory '")
            || err.to_string().contains("non-directory '"),
        "unexpected error: {err:#}"
    );
    assert!(
        !outside.path().join("report.json").exists(),
        "collected output must not follow a workspace directory symlink into host files"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn vm_session_error_response_still_persists_collected_output_files() {
    use base64::Engine as _;

    let _log = create_test_log("persist-vm-session-error-output-files");
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut args = vm_orch_test_args("vm", "qemu", "linux");
    args.cwd = Some(tmp.path().to_path_buf());

    let response = vm_provisioning::VmSessionLaunchRestResponse {
        session_id: "vm-session-review".to_string(),
        executor_id: "review-vm".to_string(),
        status: "error".to_string(),
        bootstrap_jti: "review-jti".to_string(),
        detail: "transport closed after agent finished".to_string(),
        exit_code: None,
        stdout: None,
        stderr: None,
        output_files: vec![AgentOutputFile {
            path: "target/ah-review/report.json".to_string(),
            content_base64: base64::engine::general_purpose::STANDARD
                .encode(br#"{"verdict":"pass","blocking_issues":[]}"#),
            error: None,
        }],
    };

    args.persist_vm_session_launch_output_files(&response)
        .await
        .expect("persist collected output from launch response");

    let written = std::fs::read_to_string(tmp.path().join("target/ah-review/report.json"))
        .expect("read persisted output");
    assert_eq!(written, r#"{"verdict":"pass","blocking_issues":[]}"#);
}

#[test]
#[serial_test::parallel(env)]
fn remote_vm_session_launch_omits_host_cwd() {
    let host_cwd = PathBuf::from("/home/user/agent-harbor");

    let mut vm = vm_orch_test_args("vm", "qemu", "linux");
    vm.cwd = Some(host_cwd.clone());
    assert_eq!(
        vm.cwd_for_vm_session_rest_with_sources(None, None),
        None,
        "VM launches must not send host filesystem paths to the guest"
    );
    assert_eq!(
        vm.cwd_for_vm_session_rest_with_sources(Some("/home/agent/agent-harbor"), None)
            .as_deref(),
        Some("/home/agent/agent-harbor"),
        "VM launches can use an explicit guest cwd without leaking the host path"
    );

    let mut devcontainer = vm_orch_test_args("devcontainer", "auto", "linux");
    devcontainer.cwd = Some(host_cwd.clone());
    assert_eq!(
        devcontainer.cwd_for_vm_session_rest_with_sources(None, None),
        None,
        "devcontainer launches must not fall back to host filesystem paths"
    );
    assert_eq!(
        devcontainer
            .cwd_for_vm_session_rest_with_sources(None, Some("/home/agent/agent-harbor"))
            .as_deref(),
        Some("/home/agent/agent-harbor"),
        "devcontainer launches can use the image's guest WORKDIR"
    );
    assert_eq!(
        devcontainer
            .cwd_for_vm_session_rest_with_sources(
                Some("/workspace/from-recipe"),
                Some("/home/agent/agent-harbor")
            )
            .as_deref(),
        Some("/workspace/from-recipe"),
        "an explicit guest cwd override takes precedence over image metadata"
    );

    let mut local = vm_orch_test_args("local", "auto", "auto");
    local.cwd = Some(host_cwd.clone());
    assert_eq!(
        local.cwd_for_vm_session_rest_with_sources(None, None).as_deref(),
        Some(host_cwd.to_str().expect("utf8 cwd")),
        "local launches keep the host cwd"
    );
}

#[test]
#[serial_test::parallel(env)]
fn vm_recipe_guest_workdir_uses_project_build_root_without_host_path() {
    let root = tempfile::tempdir().expect("temp project root");
    let ah_dir = root.path().join(".ah");
    std::fs::create_dir_all(&ah_dir).expect("create .ah");
    std::fs::write(
        ah_dir.join("vm-recipe-linux.toml"),
        r#"
[recipe]
name = "demo"
description = "demo linux vm"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[stage.env]
AH_PROJECT_BUILD_ROOT = "/home/agent/demo"

[output]
tags = ["latest"]
"#,
    )
    .expect("write recipe");

    let mut vm = vm_orch_test_args("vm", "qemu", "linux");
    vm.cwd = Some(PathBuf::from("/Users/example/agent-harbor"));

    let guest_workdir = vm.vm_recipe_guest_workdir(root.path());
    assert_eq!(guest_workdir.as_deref(), Some("/home/agent/demo"));
    assert_eq!(
        vm.cwd_for_vm_session_rest_with_sources(None, guest_workdir.as_deref())
            .as_deref(),
        Some("/home/agent/demo"),
        "recipe-backed VM sessions should send the recipe's guest build root, not the host cwd"
    );
}

#[test]
#[serial_test::parallel(env)]
fn vm_session_runtime_env_uses_project_recipe_output_env() {
    let root = tempfile::tempdir().expect("temp project root");
    let ah_dir = root.path().join(".ah");
    std::fs::create_dir_all(&ah_dir).expect("create .ah");
    std::fs::write(
        ah_dir.join("vm-recipe-linux.toml"),
        r#"
[recipe]
name = "demo"
description = "demo linux vm"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[output]
tags = ["latest"]

[output.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "always"
"#,
    )
    .expect("write recipe");

    let vm = vm_orch_test_args("vm", "qemu", "linux");
    let env = vm.vm_session_runtime_env(root.path());

    assert_eq!(env.get("AH_NIX_DEVSHELL").map(String::as_str), Some("ci"));
    assert_eq!(
        env.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
        Some("always")
    );
}

#[test]
#[serial_test::parallel(env)]
fn devcontainer_session_runtime_env_uses_project_recipe_output_env() {
    let root = tempfile::tempdir().expect("temp project root");
    let ah_dir = root.path().join(".ah");
    std::fs::create_dir_all(&ah_dir).expect("create .ah");
    std::fs::write(
        ah_dir.join("devcontainer-recipe.toml"),
        r#"
[recipe]
name = "demo"
description = "demo linux devcontainer"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-nixos:latest"
family = "linux-nixos-24.11"
flavor = "nixos"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[output]
tags = ["latest"]

[output.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "always"
"#,
    )
    .expect("write recipe");

    let devcontainer = vm_orch_test_args("devcontainer", "devcontainer", "linux");
    let env = devcontainer.vm_session_runtime_env(root.path());

    assert_eq!(env.get("AH_NIX_DEVSHELL").map(String::as_str), Some("ci"));
    assert_eq!(
        env.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
        Some("always")
    );
}

/// Probe the host for a `tart` binary on PATH. Used to decide whether to
/// expect a successful Tart construction or an error from
/// `create_vm_orchestrator`.
fn host_has_tart() -> bool {
    std::process::Command::new("tart")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Probe the host for a `limactl` binary on PATH.
#[allow(dead_code)] // platform-gated helper; gating conditions evolve
fn host_has_lima() -> bool {
    std::process::Command::new("limactl")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Probe the host through the production QEMU/KVM availability contract.
#[allow(dead_code)] // platform-gated helper; gating conditions evolve
fn host_has_qemu_kvm() -> bool {
    ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new()
        .is_ok_and(|orchestrator| orchestrator.is_available())
}

/// `--vm-orchestrator` validation accepts the new `tart` value and
/// rejects unknown ones.
#[test]
#[serial_test::parallel(env)]
fn test_vm_orchestrator_validate_accepts_tart() {
    let args = vm_orch_test_args("vm", "tart", "auto");
    args.validate_args()
        .expect("--vm-orchestrator tart must be accepted by validate_args");

    let args = vm_orch_test_args("vm", "lima", "auto");
    args.validate_args().expect("--vm-orchestrator lima must still be accepted");

    let args = vm_orch_test_args("vm", "auto", "auto");
    args.validate_args().expect("--vm-orchestrator auto must still be accepted");

    // SC13/SC14: cloud + Kubernetes/Nomad adapters are now accepted
    // (they are constructed in create_vm_orchestrator).
    for orch in [
        "aws-ec2",
        "gcp-compute",
        "azure-vm",
        "oci-compute",
        "hetzner-cloud",
        "digitalocean",
        "ovh-cloud",
        "openstack",
        "kube-pod",
        "kubevirt",
        "nomad-job",
    ] {
        let args = vm_orch_test_args("vm", orch, "auto");
        args.validate_args()
            .unwrap_or_else(|e| panic!("--vm-orchestrator {orch} must be accepted: {e}"));
    }

    let args = vm_orch_test_args("vm", "definitely-not-a-backend", "auto");
    let err = args
        .validate_args()
        .expect_err("unknown --vm-orchestrator value must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("Unsupported --vm-orchestrator"),
        "unexpected error message: {msg}"
    );
    assert!(
        msg.contains("tart"),
        "rejection message must advertise tart as a supported value: {msg}"
    );
}

/// `--vm-guest-os` validation accepts `auto`, `macos`, `linux` and rejects
/// anything else.
#[test]
#[serial_test::parallel(env)]
fn test_vm_guest_os_validate_accepts_supported_values() {
    for guest in ["auto", "macos", "linux"] {
        let args = vm_orch_test_args("vm", "tart", guest);
        args.validate_args().unwrap_or_else(|e| {
            panic!("--vm-guest-os {guest} must be accepted: {e}");
        });
    }

    let args = vm_orch_test_args("vm", "tart", "freebsd");
    let err = args.validate_args().expect_err("unknown --vm-guest-os value must be rejected");
    assert!(
        err.to_string().contains("Unsupported --vm-guest-os"),
        "unexpected error: {err}"
    );
}

/// Explicit `--vm-orchestrator tart`: when Tart is installed the
/// orchestrator must be returned with a `tart-*` id; when Tart is not
/// installed the call must fail with a Tart-specific error message. No
/// other outcome is permitted.
#[test]
#[serial_test::parallel(env)]
fn test_create_vm_orchestrator_explicit_tart_macos_guest() {
    let args = vm_orch_test_args("vm", "tart", "macos");
    let result = args.create_vm_orchestrator();
    if host_has_tart() {
        match result {
            Ok(orch) => {
                assert_eq!(
                    orch.id(),
                    "tart-macos",
                    "--vm-orchestrator tart --vm-guest-os macos must select the \
                     macOS-guest Tart variant"
                );
            }
            Err(e) => panic!(
                "create_vm_orchestrator must succeed when --vm-orchestrator tart \
                 is requested and `tart` is on PATH: {}",
                e
            ),
        }
    } else {
        match result {
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("Tart"),
                    "error must mention Tart so the user knows what is missing: {msg}"
                );
            }
            Ok(orch) => panic!(
                "create_vm_orchestrator must fail when --vm-orchestrator tart \
                 is requested but `tart` is not on PATH; got orchestrator id={}",
                orch.id()
            ),
        }
    }
}

/// Explicit `--vm-orchestrator tart --vm-guest-os linux`: must produce the
/// Linux-ARM Tart variant when Tart is installed.
#[test]
#[serial_test::parallel(env)]
fn test_create_vm_orchestrator_explicit_tart_linux_guest() {
    let args = vm_orch_test_args("vm", "tart", "linux");
    let result = args.create_vm_orchestrator();
    if host_has_tart() {
        match result {
            Ok(orch) => {
                assert_eq!(
                    orch.id(),
                    "tart-linux-arm",
                    "--vm-orchestrator tart --vm-guest-os linux must select the \
                     Linux-ARM Tart variant"
                );
            }
            Err(e) => panic!(
                "create_vm_orchestrator must succeed when --vm-orchestrator tart \
                 + --vm-guest-os linux are requested and `tart` is on PATH: {}",
                e
            ),
        }
    } else {
        match result {
            Err(e) => {
                let msg = e.to_string();
                assert!(msg.contains("Tart"), "error must mention Tart: {msg}");
            }
            Ok(orch) => panic!(
                "create_vm_orchestrator must fail when `tart` is not on PATH; \
                 got orchestrator id={}",
                orch.id()
            ),
        }
    }
}

/// `--vm-orchestrator auto`: on macOS hosts with Tart available, the
/// macOS-guest auto path must prefer Tart over Lima (Dev-VM-Sessions.md
/// M1 — the only orchestrator that supports a macOS guest today). On
/// non-macOS hosts Tart's `is_available()` is always false; auto is
/// expected to fall through to other backends, so we instead assert
/// "if a tart-* orchestrator was returned, then we're on macOS with
/// tart available" — i.e. Tart is never returned where it shouldn't be.
#[test]
#[serial_test::parallel(env)]
fn test_create_vm_orchestrator_auto_prefers_tart_for_macos_guest() {
    let args = vm_orch_test_args("vm", "auto", "macos");
    let result = args.create_vm_orchestrator();

    #[cfg(target_os = "macos")]
    {
        if host_has_tart() {
            // sshpass is also required for `is_available()` to return
            // true; without it Tart's auto-detect probe declines and we
            // fall back to Lima. So the assertion is:
            //   - if both tart + sshpass present → must select tart
            //   - else if lima present → must select lima
            //   - else → must error (no backend available)
            let sshpass_ok = std::process::Command::new("sshpass")
                .arg("-V")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok();
            if sshpass_ok {
                match result {
                    Ok(orch) => {
                        assert!(
                            orch.id().starts_with("tart"),
                            "auto + macOS guest on macOS must prefer Tart over \
                             Lima when Tart is available; got id={}",
                            orch.id()
                        );
                    }
                    Err(e) => panic!(
                        "auto + macOS guest on macOS with tart+sshpass must \
                         succeed: {}",
                        e
                    ),
                }
            } else if host_has_lima() {
                // Tart's `is_available()` will return false without
                // sshpass; auto must fall back to Lima.
                match result {
                    Ok(orch) => {
                        assert_eq!(
                            orch.id(),
                            "lima",
                            "fallback must be Lima; got id={}",
                            orch.id()
                        );
                    }
                    Err(e) => panic!(
                        "auto on macOS must fall back to Lima when Tart is \
                         not fully available (sshpass missing): {}",
                        e
                    ),
                }
            }
        } else if host_has_lima() {
            match result {
                Ok(orch) => {
                    assert_eq!(
                        orch.id(),
                        "lima",
                        "without Tart the fallback must be Lima; got id={}",
                        orch.id()
                    );
                }
                Err(e) => panic!(
                    "auto on macOS without Tart must succeed when Lima is \
                     installed (fallback path): {}",
                    e
                ),
            }
        } else {
            // Neither orchestrator is installed — auto must report so.
            match result {
                Err(e) => {
                    let msg = e.to_string();
                    assert!(
                        msg.contains("no VM orchestrator available"),
                        "unexpected error: {msg}"
                    );
                }
                Ok(orch) => panic!(
                    "auto must fail when no VM orchestrator is installed; \
                     got orchestrator id={}",
                    orch.id()
                ),
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        // On non-macOS hosts neither Tart nor Lima is available; auto
        // must surface the "no VM orchestrator" error.
        match result {
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("no VM orchestrator available"),
                    "unexpected error: {msg}"
                );
            }
            Ok(orch) => panic!(
                "auto must fail off-macOS where no backend is wired in; \
                 got orchestrator id={}",
                orch.id()
            ),
        }
    }
}

/// `--vm-orchestrator auto --vm-guest-os linux` on macOS must continue to
/// pick Lima first (per the spec's "Lima still wins for Linux guests on
/// macOS hosts" caveat), only falling through to Tart's Linux-ARM
/// variant if Lima is absent.
#[test]
#[serial_test::parallel(env)]
fn test_create_vm_orchestrator_auto_prefers_lima_for_linux_guest_on_macos() {
    let args = vm_orch_test_args("vm", "auto", "linux");
    let result = args.create_vm_orchestrator();

    #[cfg(target_os = "macos")]
    {
        if host_has_lima() {
            match result {
                Ok(orch) => {
                    assert_eq!(
                        orch.id(),
                        "lima",
                        "auto + linux guest on macOS must prefer Lima; got id={}",
                        orch.id()
                    );
                }
                Err(e) => panic!(
                    "auto + linux guest on macOS must succeed when Lima is \
                     installed: {}",
                    e
                ),
            }
        } else if host_has_tart() {
            // Lima missing → fall back to Tart's Linux-ARM variant if
            // available.
            let sshpass_ok = std::process::Command::new("sshpass")
                .arg("-V")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok();
            if sshpass_ok {
                match result {
                    Ok(orch) => {
                        assert_eq!(
                            orch.id(),
                            "tart-linux-arm",
                            "fallback must be Tart Linux-ARM; got id={}",
                            orch.id()
                        );
                    }
                    Err(e) => panic!(
                        "auto + linux guest must fall back to Tart Linux-ARM \
                         when Lima is missing and Tart is fully installed: {}",
                        e
                    ),
                }
            }
        } else {
            match result {
                Err(e) => {
                    let msg = e.to_string();
                    assert!(
                        msg.contains("no VM orchestrator available"),
                        "unexpected error: {msg}"
                    );
                }
                Ok(orch) => panic!(
                    "auto must fail when neither Lima nor Tart is installed; \
                     got orchestrator id={}",
                    orch.id()
                ),
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(target_os = "linux")]
        {
            if host_has_qemu_kvm() {
                match result {
                    Ok(orch) => {
                        assert_eq!(
                            orch.id(),
                            "qemu",
                            "auto + linux guest on Linux must select QEMU/KVM; got id={}",
                            orch.id()
                        );
                    }
                    Err(e) => panic!(
                        "auto + linux guest on Linux must succeed when QEMU/KVM is installed: {}",
                        e
                    ),
                }
            } else {
                match result {
                    Err(e) => {
                        let msg = e.to_string();
                        assert!(
                            msg.contains("no VM orchestrator available"),
                            "unexpected error: {msg}"
                        );
                    }
                    Ok(orch) => panic!(
                        "auto must fail on Linux when QEMU/KVM is unavailable; \
                         got orchestrator id={}",
                        orch.id()
                    ),
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            match result {
                Err(e) => {
                    let msg = e.to_string();
                    assert!(
                        msg.contains("no VM orchestrator available"),
                        "unexpected error: {msg}"
                    );
                }
                Ok(orch) => panic!(
                    "auto must fail off macOS/Linux where no backend is wired in; \
                     got orchestrator id={}",
                    orch.id()
                ),
            }
        }
    }
}

/// Reproduce R6 with the production scrub and trusted lifecycle consumer. The
/// process-level sandbox regression additionally exercises run() and its helper.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial(env)]
fn r6_settlement_survives_the_launch_environment_scrub() {
    let _env = crate::test_env::EnvSnapshot::take();
    use crate::session_report::{load_report, reports_dir, start_report};
    use sandbox_core::process::workload_observation::WorkloadObservation;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report/r6");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(&root).unwrap();
    let log = root.join(format!("scrub-{}.log", uuid::Uuid::new_v4()));
    let originals: Vec<_> = INTERNAL_ENV_VARS
        .iter()
        .chain(["XDG_DATA_HOME"].iter())
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
    std::env::set_var("AH_HOME", dir.path().join("home"));
    std::env::set_var(
        "AH_DAEMON_DB_PATH",
        dir.path().join("database/daemon.sqlite"),
    );
    std::env::set_var("XDG_DATA_HOME", dir.path().join("fallback"));
    let store = reports_dir().unwrap();
    for id in ["survivor", "exec-failed", "preflight-failed"] {
        start_report(
            &store,
            id,
            "claude",
            "workers",
            &[],
            &Default::default(),
            &[],
        )
        .unwrap();
    }
    let guard = crate::session_settle::LaunchPreparation::new(
        Some(store.clone()),
        Some("preflight-failed".into()),
    );
    scrub_internal_env_vars();
    assert!(std::env::var_os("AH_HOME").is_none());
    let (observer, _) =
        crate::session_settle::sandbox_workload_observer(store.clone(), "survivor".into());
    observer(WorkloadObservation::Started);
    observer(WorkloadObservation::Survivor {
        pid: 42,
        name: "sleep".into(),
    });
    observer(WorkloadObservation::ObservedExit);
    let (observer, _) =
        crate::session_settle::sandbox_workload_observer(store.clone(), "exec-failed".into());
    observer(WorkloadObservation::NotStarted);
    drop(guard);
    let reports: Vec<_> = ["survivor", "exec-failed", "preflight-failed"]
        .iter()
        .map(|id| load_report(&store, id).unwrap())
        .collect();
    for (key, value) in originals {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    std::fs::write(&log, format!("{reports:#?}")).unwrap();
    for (report, kind) in
        reports.iter().zip(["background-job", "agent-not-started", "agent-not-started"])
    {
        assert!(
            report.annotations.iter().any(|note| note.kind == kind),
            "missing {kind}; log={}",
            log.display()
        );
    }
}

/// Proven pre-agent errors are AH's account in both concise reports and events.
#[test]
#[serial_test::parallel(env)]
fn r6_pre_agent_failure_has_trusted_provenance() {
    use ah_notification_routing::{FinishedRun, TerminalOutcome, finished_summary};
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report/r6");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(&root).unwrap();
    let mut report = crate::session_report::start_report(
        dir.path(),
        "not-started",
        "claude",
        "workers",
        &[],
        &Default::default(),
        &[],
    )
    .unwrap();
    report.state = crate::session_report::ReportState::Finished;
    report.outcome = Some("failed".into());
    report.failure = Some("sandbox setup failed".into());
    report.annotations =
        crate::session_settle::annotate(&crate::session_settle::SettleObservations {
            agent_never_started: true,
            ..Default::default()
        });
    let run = FinishedRun::session(
        "not-started",
        "claude",
        TerminalOutcome::Failed,
        std::time::Duration::ZERO,
    )
    .with_cause(report.failure.as_deref())
    .with_agent_harbor_cause(report.agent_never_started());
    let texts = [report.next_action(), finished_summary(&run)];
    let log = root.join(format!("provenance-{}.log", uuid::Uuid::new_v4()));
    std::fs::write(&log, texts.join("\n")).unwrap();
    for text in texts {
        assert!(
            text.contains("Agent Harbor failure: \"sandbox setup failed\""),
            "{}: {text}",
            log.display()
        );
        assert!(
            !text.contains("agent-supplied, unverified"),
            "{}: {text}",
            log.display()
        );
    }
}

/// How the [`VersionProbeAgent`] answers `detect_version`.
#[derive(Clone, Copy)]
enum VersionProbeBehaviour {
    Reports(&'static str),
    Fails,
    Hangs,
}

/// An agent executor whose only behaviour is its version probe, counting
/// how often it is asked.
struct VersionProbeAgent {
    behaviour: VersionProbeBehaviour,
    probes: std::sync::atomic::AtomicUsize,
}

impl VersionProbeAgent {
    fn new(behaviour: VersionProbeBehaviour) -> Self {
        Self {
            behaviour,
            probes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn probes(&self) -> usize {
        self.probes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl AgentExecutor for VersionProbeAgent {
    fn name(&self) -> &'static str {
        "version-probe-fake"
    }

    async fn detect_version(&self) -> ah_agents::AgentResult<ah_agents::AgentVersion> {
        self.probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.behaviour {
            VersionProbeBehaviour::Reports(version) => Ok(ah_agents::AgentVersion {
                version: version.to_string(),
                commit: None,
                release_date: None,
            }),
            VersionProbeBehaviour::Fails => Err(ah_agents::AgentError::VersionDetectionFailed(
                "no banner".to_string(),
            )),
            VersionProbeBehaviour::Hangs => std::future::pending().await,
        }
    }

    async fn prepare_launch(
        &self,
        _config: AgentLaunchConfig,
    ) -> ah_agents::AgentResult<tokio::process::Command> {
        Ok(tokio::process::Command::new("true"))
    }

    async fn get_user_api_key(&self) -> ah_agents::AgentResult<Option<String>> {
        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> ah_agents::AgentResult<PathBuf> {
        Ok(home_dir.to_path_buf())
    }

    async fn import_session(
        &self,
        _session_archive: &Path,
        _home_dir: &Path,
    ) -> ah_agents::AgentResult<()> {
        Ok(())
    }

    fn parse_output(
        &self,
        _raw_output: &[u8],
    ) -> ah_agents::AgentResult<Vec<ah_agents::AgentEvent>> {
        Ok(Vec::new())
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.to_path_buf()
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// The `--version` probe `ah agent start` makes before a Codex or Gemini CLI
/// launch (agent notification channel M4) is bounded and never fails the
/// launch: a hung binary is abandoned at the timeout and a failing one is
/// "unknown", and either way the hook launch carries no version — which the
/// adapters treat as unverified and degrade.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_agent_version_probe_is_bounded_and_failure_tolerant() {
    let timeout = std::time::Duration::from_millis(200);
    let hung = VersionProbeAgent::new(VersionProbeBehaviour::Hangs);
    let started = std::time::Instant::now();
    assert_eq!(probe_agent_version(&hung, timeout).await, None);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the probe must give up at its timeout, took {:?}",
        started.elapsed()
    );
    let failing = VersionProbeAgent::new(VersionProbeBehaviour::Fails);
    assert_eq!(probe_agent_version(&failing, timeout).await, None);
    let answering = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.162.1"));
    assert_eq!(
        probe_agent_version(&answering, timeout).await.as_deref(),
        Some("0.162.1")
    );

    let launch = notification_hook_launch(
        AgentSoftware::Codex,
        &failing,
        Some(PathBuf::from("/opt/ah/bin/ah")),
        None,
    )
    .await
    .expect("Codex has a hook contract, so a launch is requested");
    assert_eq!(launch.agent_version, None);
}

/// The daemon database the notification-binding tests hand a launch: a
/// fictional `/var/lib/ah/daemon.sqlite`, absolute on the platform the tests
/// run on. The binding makes its database absolute, and a rooted Unix path
/// is not absolute on Windows (it would gain the current drive), so a Unix
/// spelling would assert something else there.
fn fixture_daemon_database() -> PathBuf {
    PathBuf::from(ah_test_paths::platform_absolute(
        "/var/lib/ah/daemon.sqlite",
    ))
}

/// Only agents with a hook contract are probed, and only when there is an
/// `ah` binary for the hook to run; each request probes the agent once.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_notification_hook_launch_probes_only_hook_agents() {
    let agent = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.64.0"));
    let ah = Some(PathBuf::from("/opt/ah/bin/ah"));
    assert!(
        notification_hook_launch(AgentSoftware::Claude, &agent, ah.clone(), None)
            .await
            .is_none()
    );
    assert!(
        notification_hook_launch(AgentSoftware::Gemini, &agent, None, None)
            .await
            .is_none()
    );
    assert_eq!(
        agent.probes(),
        0,
        "nothing to install, so nothing is probed"
    );
    let binding = notification_hook_binding(Some("ses_01"), Ok(fixture_daemon_database()), "org_a");
    assert!(binding.is_some());
    let launch = notification_hook_launch(AgentSoftware::Gemini, &agent, ah, binding.clone())
        .await
        .expect("Gemini CLI has a hook contract");
    assert_eq!(launch.agent_version.as_deref(), Some("0.64.0"));
    assert_eq!(launch.ah_binary, PathBuf::from("/opt/ah/bin/ah"));
    assert_eq!(
        launch.binding, binding,
        "the session binding reaches the adapter"
    );
    assert_eq!(agent.probes(), 1);
}

/// A nested launch that inherited its parent's `AH_SESSION_ID` and was minted
/// a session of its own by sub-session reporting binds its notification
/// readers to its **own** session: binding before adopting the minted id would
/// have the child's hook drain, and its monitor stream, the parent's queue.
#[test]
#[serial_test::parallel(env)]
fn a_nested_launch_binds_its_notification_readers_to_its_own_session() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut args =
        Wrapper::parse_from(["cmd", "--agent", "codex", "--session-id", "ses_parent"]).args;
    let config = AgentLaunchConfig::new("/home/agent").env("AH_SESSION_ID", "ses_child");
    let binding = args
        .bind_launch_session(&config, Ok(fixture_daemon_database()), "org_a")
        .expect("bindable");
    assert_eq!(binding.session_id(), "ses_child");
    assert_eq!(args.session_id.as_deref(), Some("ses_child"));

    let mut top_level =
        Wrapper::parse_from(["cmd", "--agent", "codex", "--session-id", "ses_top"]).args;
    let binding = top_level
        .bind_launch_session(
            &AgentLaunchConfig::new("/home/agent"),
            Ok(fixture_daemon_database()),
            "org_a",
        )
        .expect("bindable");
    assert_eq!(
        binding.session_id(),
        "ses_top",
        "a top-level launch keeps its own id"
    );
}

/// Agent notification channel M9: the first-response `ah agent notifications`
/// bootstrap is resolved only for a session whose traffic passes an LLM API
/// proxy and whose agent's background stream-watching tool the capability
/// record verifies for the version it reports. Nothing else is probed: an
/// unproxied launch, or an agent with no verified stream tool, costs no
/// `--version` run. The spec carries the session binding, the bound command and
/// a ledger in the session's capture directory, and a version the hook probe
/// already read is reused rather than probed again.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_monitor_bootstrap_is_resolved_only_for_a_proxied_verified_stream_agent() {
    use ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE;
    let ah = Some(PathBuf::from("/opt/ah/bin/ah"));
    let scratch = tempfile::tempdir().expect("scratch");
    let database = daemon_database_holding(scratch.path(), "ses_m9", "org_a").await;
    let binding =
        notification_hook_binding(Some("ses_m9"), Ok(database.clone()), "org_a").expect("bindable");
    let claude = VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272"));

    for (agent, proxied) in [(AgentSoftware::Claude, false), (AgentSoftware::Codex, true)] {
        assert!(
            monitor_bootstrap_for_launch(
                agent,
                &claude,
                ah.clone(),
                Some(&binding),
                proxied,
                None,
                None,
            )
            .await
            .is_none(),
            "{agent:?} proxied={proxied} gets no bootstrap"
        );
    }
    assert_eq!(
        claude.probes(),
        0,
        "a launch the bootstrap cannot apply to probes nothing"
    );

    let (spec, launch) = monitor_bootstrap_for_launch(
        AgentSoftware::Claude,
        &claude,
        ah.clone(),
        Some(&binding),
        true,
        None,
        None,
    )
    .await
    .expect("claude-code 2.1.272 behind a proxy is bootstrapped");
    assert_eq!(claude.probes(), 1);
    assert_eq!(spec.validate(), Ok(()));
    assert_eq!(spec.agent, "claude_code");
    assert_eq!(spec.agent_version, "2.1.272");
    assert_eq!(spec.session_id, "ses_m9");
    assert_eq!(
        spec.org_id, "org_a",
        "the proxy reads the session's presence in the organization the launcher authenticated"
    );
    let pinned = spec
        .conversation
        .as_ref()
        .and_then(|conversation| conversation.pinned_id.clone())
        .expect("a conversation id is pinned for Claude Code");
    assert!(uuid::Uuid::parse_str(&pinned).is_ok(), "{pinned}");
    assert_eq!(
        launch.conversation_id.as_deref(),
        Some(pinned.as_str()),
        "the adapter starts the conversation the proxy will recognise"
    );
    assert_eq!(launch.command, spec.command);
    assert_eq!(launch.permission_tool.as_deref(), Some("Bash"));
    assert_eq!(spec.tool.name, "Monitor");
    assert_eq!(spec.database, Some(database));
    assert!(
        spec.command.contains("--session=ses_m9")
            && spec.command.contains(&format!("--database={}", binding.database().display()))
            && spec
                .command
                .starts_with("AH_SESSION_ID=ses_m9 /opt/ah/bin/ah agent notifications"),
        "{}",
        spec.command
    );
    let ledger = spec.ledger.as_ref().expect("a ledger");
    assert!(
        ledger.ends_with(SYNTHESIZED_TURN_LEDGER_FILE),
        "{}",
        ledger.display()
    );
    assert_eq!(
        ledger.parent(),
        Some(
            crate::agent_launchers::request_capture_out_dir(AgentSoftware::Claude, "ses_m9")
                .as_path()
        ),
        "the ledger sits in the session's capture directory, beside its other capture records"
    );

    let reused = monitor_bootstrap_for_launch(
        AgentSoftware::Claude,
        &claude,
        ah.clone(),
        Some(&binding),
        true,
        Some(Some("2.1.272".to_string())),
        None,
    )
    .await
    .expect("reused");
    assert_eq!(claude.probes(), 1, "an already-probed version is reused");
    assert_ne!(
        reused.0.conversation, spec.conversation,
        "every launch pins a conversation id of its own"
    );

    for behaviour in [
        VersionProbeBehaviour::Reports("2.1.139"),
        VersionProbeBehaviour::Reports("2.1.333"),
        VersionProbeBehaviour::Fails,
    ] {
        let agent = VersionProbeAgent::new(behaviour);
        assert!(
            monitor_bootstrap_for_launch(
                AgentSoftware::Claude,
                &agent,
                ah.clone(),
                Some(&binding),
                true,
                None,
                None
            )
            .await
            .is_none(),
            "a version outside the verified range, or none, degrades"
        );
    }
    assert!(
        monitor_bootstrap_for_launch(AgentSoftware::Claude, &claude, ah, None, true, None, None)
            .await
            .is_none(),
        "without a session binding the command could not name its session"
    );
}

/// A migrated daemon database at `dir/daemon.sqlite` holding the session
/// `session` in organization `org`, for the monitor bootstrap's session check
/// ([`bootstrapped_monitor_cannot_resolve`]).
async fn daemon_database_holding(dir: &Path, session: &str, org: &str) -> PathBuf {
    let database = dir.join("daemon.sqlite");
    let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
        .await
        .expect("migrate the daemon database");
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) \
         VALUES (?, 'running', '2026-11-13T00:00:00.000Z', ?)",
    )
    .bind(session)
    .bind(org)
    .execute(db.pool())
    .await
    .expect("record the session");
    database
}

/// The monitor bootstrap is armed only for a session its bound `ah agent
/// monitor` can read: one with a record in the binding's database inside the
/// binding's organization (`specs/Agent-Notification-Channel.md` § "Proxy
/// first-response monitor bootstrap", "The session resolves"). The live
/// failure behind it: a recorded launch that registered no session row was
/// bootstrapped, and its monitor failed at once with "no session … in this
/// organization", which the agent reported and re-armed (issue
/// `2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session`).
///
/// Declined: no database at all; a database with no such session; the session
/// recorded in another organization (the monitor reads inside the binding's).
/// Armed: the session in the binding's organization; and a database this
/// process cannot read as a file (an enclosing sandbox's `/dev/null` over it,
/// here a directory), which proves nothing. Fails if the check is removed
/// (the declined cases get a bootstrap) or made stricter than the monitor's
/// own lookup (an armed case loses it).
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_monitor_bootstrap_is_armed_only_for_a_session_its_monitor_can_read() {
    let ah = Some(PathBuf::from("/opt/ah/bin/ah"));
    let claude = VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272"));
    let scratch = tempfile::tempdir().expect("scratch");
    let database = daemon_database_holding(scratch.path(), "ses_registered", "org_a").await;
    let hidden = scratch.path().join("hidden.sqlite");
    std::fs::create_dir(&hidden).expect("a database path that is not a file here");
    let missing = scratch.path().join("missing.sqlite");

    for (session, database, org, armed, case) in [
        (
            "ses_registered",
            &database,
            "org_a",
            true,
            "the session, in its organization",
        ),
        (
            "ses_unregistered",
            &database,
            "org_a",
            false,
            "no such session",
        ),
        (
            "ses_registered",
            &database,
            "org_b",
            false,
            "the session, in another organization",
        ),
        (
            "ses_registered",
            &missing,
            "org_a",
            false,
            "no daemon database",
        ),
        (
            "ses_registered",
            &hidden,
            "org_a",
            true,
            "a database hidden here",
        ),
    ] {
        let binding =
            notification_hook_binding(Some(session), Ok(database.clone()), org).expect("bindable");
        assert_eq!(
            bootstrapped_monitor_cannot_resolve(&binding).await.is_none(),
            armed,
            "{case}: the session check"
        );
        let bootstrap = monitor_bootstrap_for_launch(
            AgentSoftware::Claude,
            &claude,
            ah.clone(),
            Some(&binding),
            true,
            Some(Some("2.1.272".to_string())),
            None,
        )
        .await;
        assert_eq!(bootstrap.is_some(), armed, "{case}: the bootstrap");
    }
    let unregistered = notification_hook_binding(Some("ses_unregistered"), Ok(database), "org_a")
        .expect("bindable");
    let reason = bootstrapped_monitor_cannot_resolve(&unregistered).await.expect("declined");
    assert!(
        reason.contains("ses_unregistered") && reason.contains("org_a"),
        "the log names the session and the organization: {reason}"
    );
}

/// Agent Notification Channel M5: the Active Proxy note is resolved for a
/// proxied `proxy-inject` session (its delivery) and a `native-stream` session
/// (Claude Code in its verified range: the fallback until its own monitor
/// attaches, the two sharing reader positions), never for a `native-hook`
/// session (Codex in its verified range). A version outside a verified range degrades to
/// `proxy-inject`, an agent with no verified row is `proxy-inject` without a
/// probe, and the spec names the session, the daemon database and a ledger in
/// the session's capture directory.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_proxy_note_is_resolved_for_proxy_inject_and_native_stream_sessions_only() {
    use ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE;
    let binding = notification_hook_binding(Some("ses_m5"), Ok(fixture_daemon_database()), "org_a")
        .expect("bindable");

    let codex = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.162.1"));
    assert!(
        proxy_note_for_launch(AgentSoftware::Codex, &codex, Some(&binding), true, None)
            .await
            .is_none(),
        "Codex 0.162.1 is served by its hook, so it gets no note"
    );
    assert_eq!(codex.probes(), 1, "the tier depends on the version");
    // A native-stream session gets the note as its fallback until its own
    // monitor attaches (the bootstrap needs a request that offers the tool).
    let claude = VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272"));
    let fallback =
        proxy_note_for_launch(AgentSoftware::Claude, &claude, Some(&binding), true, None)
            .await
            .expect("a native-stream session gets the note as its fallback");
    assert_eq!(fallback.agent, "claude_code");

    let unverified = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.162.0"));
    let spec = proxy_note_for_launch(
        AgentSoftware::Codex,
        &unverified,
        Some(&binding),
        true,
        None,
    )
    .await
    .expect("a Codex outside its verified hook range falls back to proxy-inject");
    assert_eq!(spec.validate(), Ok(()));
    assert_eq!(spec.agent, "codex");
    assert_eq!(spec.agent_version.as_deref(), Some("0.162.0"));
    assert_eq!(spec.session_id, "ses_m5");
    assert_eq!(spec.database, fixture_daemon_database());
    let ledger = spec.ledger.as_ref().expect("a ledger");
    assert!(
        ledger.ends_with(SYNTHESIZED_TURN_LEDGER_FILE),
        "{}",
        ledger.display()
    );
    assert_eq!(
        ledger.parent(),
        Some(
            crate::agent_launchers::request_capture_out_dir(AgentSoftware::Codex, "ses_m5")
                .as_path()
        )
    );

    let failed_probe = VersionProbeAgent::new(VersionProbeBehaviour::Fails);
    assert!(
        proxy_note_for_launch(
            AgentSoftware::Claude,
            &failed_probe,
            Some(&binding),
            true,
            None
        )
        .await
        .is_some(),
        "an unreported version degrades the verified stream tool to proxy-inject"
    );

    let goose = VersionProbeAgent::new(VersionProbeBehaviour::Reports("1.0.0"));
    let spec = proxy_note_for_launch(AgentSoftware::Goose, &goose, Some(&binding), true, None)
        .await
        .expect("Goose has no native tier");
    assert_eq!(spec.agent, "goose");
    assert_eq!(
        goose.probes(),
        0,
        "an agent with no verified row is not probed"
    );

    let reused = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.162.1"));
    assert!(
        proxy_note_for_launch(
            AgentSoftware::Codex,
            &reused,
            Some(&binding),
            true,
            Some(Some("0.162.0".to_string()))
        )
        .await
        .is_some(),
        "an already-probed version decides the tier"
    );
    assert_eq!(reused.probes(), 0, "and is not probed again");

    assert!(
        proxy_note_for_launch(AgentSoftware::Goose, &goose, Some(&binding), false, None)
            .await
            .is_none(),
        "unproxied, nothing can add a note"
    );
    assert!(
        proxy_note_for_launch(AgentSoftware::Goose, &goose, None, true, None)
            .await
            .is_none(),
        "without a session binding the proxy could not find the queue"
    );
}

/// The hook is bound to the launch's session and to the daemon database
/// resolved before the internal scrub, made absolute because the hook runs in
/// the agent's working directory; anything that cannot be bound leaves the
/// hook unbound (its environment fallback) instead of failing the launch.
#[test]
#[serial_test::parallel(env)]
fn the_notification_hook_binding_names_the_session_and_an_absolute_database() {
    let binding = notification_hook_binding(
        Some("ses_01"),
        Ok(PathBuf::from(ah_test_paths::platform_absolute(
            "/custom/ah-home/daemon.sqlite",
        ))),
        "org_a",
    )
    .expect("bound");
    assert_eq!(binding.session_id(), "ses_01");
    assert_eq!(
        binding.database(),
        std::path::Path::new(&ah_test_paths::platform_absolute(
            "/custom/ah-home/daemon.sqlite"
        ))
    );
    assert_eq!(
        binding.tenant(),
        Some("org_a"),
        "the launch's organization is bound for the environment form"
    );

    let relative = notification_hook_binding(
        Some("ses_01"),
        Ok(PathBuf::from("rel/daemon.sqlite")),
        "org_a",
    )
    .expect("a relative database is made absolute, not refused");
    assert!(relative.database().is_absolute(), "{relative:?}");
    assert!(relative.database().ends_with("rel/daemon.sqlite"));

    assert_eq!(
        notification_hook_binding(None, Ok(PathBuf::from("/db.sqlite")), "org_a"),
        None,
        "no session, nothing to bind"
    );
    assert_eq!(
        notification_hook_binding(Some("ses_01"), Err(anyhow::anyhow!("no home")), "org_a"),
        None
    );
    assert_eq!(
        notification_hook_binding(Some("ses\n01"), Ok(PathBuf::from("/db.sqlite")), "org_a"),
        None,
        "an id that is not one is refused"
    );
    assert_eq!(
        notification_hook_binding(Some("ses_01"), Ok(PathBuf::from("/db.sqlite")), "org\nb"),
        None,
        "an organization that is not an id is refused"
    );
}

/// A sandboxed launch binds the hook to a live drain endpoint scoped to the
/// binding's own session and organization: the socket the binding names
/// exists and answers for exactly that session, and the endpoint is gone once
/// the launch drops it. No binding, no endpoint.
///
/// Fails if `bind_notification_drain_endpoint` stops adding the socket to the
/// binding (the statically sandboxed hook falls back to the denied database
/// write) or scopes the endpoint to anything but the binding's session.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag unit
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_sandboxed_launch_binds_the_hook_to_a_session_scoped_drain_endpoint() {
    use crate::notification_drain::{DrainResponse, request_drain};

    assert!(matches!(
        bind_notification_drain_endpoint(None),
        (None, None)
    ));

    let scratch = tempfile::tempdir().expect("tempdir");
    let binding = notification_hook_binding(
        Some("ses_01"),
        Ok(scratch.path().join("absent-daemon.sqlite")),
        "org_a",
    );
    let (bound, endpoint) = bind_notification_drain_endpoint(binding);
    let bound = bound.expect("the binding survives");
    let endpoint = endpoint.expect("an endpoint is bound");
    assert_eq!(bound.endpoint(), Some(endpoint.socket_path()));
    assert_eq!(bound.session_id(), "ses_01");
    // The database does not exist, so the endpoint — reached through the path
    // the binding names — refuses, naming the database it is scoped to.
    match request_drain(bound.endpoint().expect("endpoint")).await {
        Ok(DrainResponse::Refused { reason }) => {
            assert!(reason.contains("absent-daemon.sqlite"), "{reason}");
        }
        other => panic!("the bound endpoint must answer for its own scope: {other:?}"),
    }
    let dir = endpoint.socket_dir().to_path_buf();
    drop(endpoint);
    assert!(!dir.exists(), "the endpoint is torn down with the launch");
}

/// Agent Notification Channel M5: a proxy note whose transparent-capture
/// proxy runs in the local sandbox is pointed at a live drain endpoint scoped
/// to the note's session, organization and database, for the `proxy-inject`
/// reader — never the hook's — and the endpoint is gone once the launch drops
/// it.
///
/// Fails if `bind_proxy_note_drain_endpoint` stops putting the socket into the
/// spec (the sandboxed proxy falls back to the denied database write) or binds
/// the endpoint for another reader or scope.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag unit
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_sandboxed_proxy_note_is_bound_to_its_own_drain_endpoint() {
    use crate::notification_drain::{
        DrainOp, DrainReader, DrainRequest, DrainResponse, ENV_NOTIFICATION_PROXY_DRAIN_SOCKET,
        exchange,
    };
    let scratch = tempfile::tempdir().expect("tempdir");
    let mut spec = ah_domain_types::proxy_note::ProxyNoteSpec {
        agent: "goose".into(),
        agent_version: None,
        session_id: "ses_m5".into(),
        org_id: "org_a".into(),
        database: scratch.path().join("absent-daemon.sqlite"),
        ledger: None,
        endpoint: None,
    };
    let endpoint = bind_proxy_note_drain_endpoint(&mut spec).expect("an endpoint is bound");
    assert_eq!(spec.endpoint.as_deref(), Some(endpoint.socket_path()));
    assert_eq!(spec.validate(), Ok(()));
    assert_eq!(endpoint.reader(), DrainReader::ProxyInject);
    assert_eq!(
        endpoint.handoff_environment()[0].0,
        ENV_NOTIFICATION_PROXY_DRAIN_SOCKET,
        "handed down under the note's variable, not the hook's"
    );
    let peek = DrainRequest::phase(DrainOp::Peek, None, None);
    match exchange(spec.endpoint.as_deref().expect("endpoint"), &peek).await {
        Ok(DrainResponse::Refused { reason }) => {
            assert!(reason.contains("absent-daemon.sqlite"), "{reason}");
        }
        other => panic!("the bound endpoint must answer for its own scope: {other:?}"),
    }
    let dir = endpoint.socket_dir().to_path_buf();
    drop(endpoint);
    assert!(!dir.exists(), "the endpoint is torn down with the launch");
}

/// Agent Notification Channel M5: the session's own monitor, inside this
/// launch's local sandbox, is given a live monitor endpoint scoped to the
/// binding's session, organization and database, for the `monitor` reader —
/// never the note's or the hook's — handed down under its own variable. And a
/// note is handed only to a session whose monitor can record: never inside
/// this launch's own Linux sandbox without that endpoint, and elsewhere only
/// when this process (whose privileges the agent inherits) can write the
/// database.
///
/// Fails if `bind_monitor_drain_endpoint` binds for another reader or scope,
/// or if `own_monitor_can_record` answers "yes" for a monitor that could
/// record neither through an endpoint nor in the database (the note would
/// then deliver every event that monitor streams).
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag unit
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_sandboxed_sessions_monitor_is_bound_to_its_own_endpoint() {
    use crate::notification_drain::{
        DrainOp, DrainReader, DrainRequest, DrainResponse, ENV_NOTIFICATION_MONITOR_SOCKET,
        exchange,
    };
    let scratch = tempfile::tempdir().expect("tempdir");
    let database = scratch.path().join("absent-daemon.sqlite");
    let binding = ah_agents::notification_capability::HookBinding::new("ses_m5", database.clone())
        .and_then(|binding| binding.with_tenant("org_a"))
        .expect("binding");
    let endpoint = bind_monitor_drain_endpoint(&binding).expect("an endpoint is bound");
    assert_eq!(endpoint.reader(), DrainReader::Monitor);
    assert_eq!(
        endpoint.handoff_environment(),
        [
            (
                ENV_NOTIFICATION_MONITOR_SOCKET,
                endpoint.socket_path().to_string_lossy().into_owned()
            ),
            (
                crate::notification_drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
                "ses_m5".to_string()
            ),
        ]
    );
    let record = DrainRequest::monitor(DrainOp::RecordDelivery, Some(0));
    match exchange(endpoint.socket_path(), &record).await {
        Ok(DrainResponse::Refused { reason }) => {
            assert!(reason.contains("absent-daemon.sqlite"), "{reason}");
        }
        other => panic!("the bound endpoint must answer for its own scope: {other:?}"),
    }
    let dir = endpoint.socket_dir().to_path_buf();
    drop(endpoint);
    assert!(!dir.exists(), "the endpoint is torn down with the launch");

    // Without an endpoint: never in this launch's own Linux sandbox; else
    // as this process can write the database.
    let writable = scratch.path().join("daemon.sqlite");
    drop(
        sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&writable)
                    .create_if_missing(true),
            )
            .await
            .expect("create a database"),
    );
    assert!(!own_monitor_can_record(true, &writable).await);
    assert!(own_monitor_can_record(false, &writable).await);
}

/// The sandbox environment keeps the session's tenant — the notification
/// queue's in-session readers resolve the session within it — and admits a
/// notification-hook binding only as an explicit entry from the adapter,
/// never one inherited from an enclosing launch.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn the_sandbox_env_keeps_the_tenant_and_only_this_launchs_hook_binding() {
    use ah_agents::notification_capability::{
        BOUND_DATABASE_ENV, BOUND_ENDPOINT_ENV, BOUND_SESSION_ENV, BOUND_TENANT_ENV,
    };
    let parent = vec![
        ("AH_TENANT_ID".to_string(), "org_b".to_string()),
        (BOUND_TENANT_ENV.to_string(), "org_parent".to_string()),
        (BOUND_SESSION_ENV.to_string(), "ses_parent".to_string()),
        (
            BOUND_DATABASE_ENV.to_string(),
            "/parent/daemon.sqlite".to_string(),
        ),
        (
            BOUND_ENDPOINT_ENV.to_string(),
            "/run/parent/drain.sock".to_string(),
        ),
    ];
    let inherited: BTreeMap<_, _> =
        build_sandbox_process_environment(parent.clone(), std::iter::empty())
            .into_iter()
            .collect();
    assert_eq!(
        inherited.get("AH_TENANT_ID").map(String::as_str),
        Some("org_b")
    );
    assert!(!inherited.contains_key(BOUND_SESSION_ENV), "{inherited:?}");
    assert!(!inherited.contains_key(BOUND_DATABASE_ENV), "{inherited:?}");
    assert!(!inherited.contains_key(BOUND_TENANT_ENV), "{inherited:?}");
    assert!(!inherited.contains_key(BOUND_ENDPOINT_ENV), "{inherited:?}");

    let explicit: BTreeMap<_, _> = build_sandbox_process_environment(
        parent,
        vec![
            (BOUND_SESSION_ENV.to_string(), Some("ses_child".to_string())),
            (
                BOUND_DATABASE_ENV.to_string(),
                Some("/child/daemon.sqlite".to_string()),
            ),
            (
                BOUND_ENDPOINT_ENV.to_string(),
                Some("/run/child/drain.sock".to_string()),
            ),
        ],
    )
    .into_iter()
    .collect();
    assert_eq!(
        explicit.get(BOUND_SESSION_ENV).map(String::as_str),
        Some("ses_child")
    );
    assert_eq!(
        explicit.get(BOUND_DATABASE_ENV).map(String::as_str),
        Some("/child/daemon.sqlite")
    );
    assert_eq!(
        explicit.get(BOUND_ENDPOINT_ENV).map(String::as_str),
        Some("/run/child/drain.sock")
    );
}

// -----------------------------------------------------------------------
// Host-Home Launch Composition HL2: arguments after `--` reach the agent.
//
// These drive the real `AgentStartArgs::build_agent_config` and each real
// adapter's `prepare_launch`, which builds the agent `Command` without spawning
// it, so no agent CLI has to be installed and no provider is contacted. No mock
// stands in for either layer. The one test double is the credential: fake,
// non-secret API keys passed through `--agent-flags KEY=VALUE` so the adapters'
// launch-time auth checks pass inside an isolated, empty home.
// -----------------------------------------------------------------------

/// One HL2 case: the agent, the model option its CLI documents, and the fake
/// credential its `prepare_launch` needs in an empty home.
struct PassthroughCase {
    agent: AgentSoftware,
    model_spellings: &'static [&'static str],
    fake_credential: &'static str,
}

const PASSTHROUGH_CASES: &[PassthroughCase] = &[
    PassthroughCase {
        agent: AgentSoftware::Claude,
        model_spellings: &["--model"],
        fake_credential: "ANTHROPIC_API_KEY=test-key-not-a-real-credential",
    },
    PassthroughCase {
        agent: AgentSoftware::Codex,
        model_spellings: &["--model", "-m"],
        fake_credential: "OPENAI_API_KEY=test-key-not-a-real-credential",
    },
    PassthroughCase {
        agent: AgentSoftware::Gemini,
        model_spellings: &["--model", "-m"],
        fake_credential: "GEMINI_API_KEY=test-key-not-a-real-credential",
    },
    PassthroughCase {
        agent: AgentSoftware::Grok,
        model_spellings: &["--model", "-m"],
        fake_credential: "XAI_API_KEY=test-key-not-a-real-credential",
    },
    PassthroughCase {
        agent: AgentSoftware::Opencode,
        model_spellings: &["--model", "-m"],
        fake_credential: "OPENAI_API_KEY=test-key-not-a-real-credential",
    },
];

/// Build `agent`'s launch through the real config builder and adapter, and
/// return the prepared argv.
///
/// `ah_flags` are `ah agent start` flags; `passthrough` is what a direct
/// launcher received after `--`. Non-interactive with a prompt, because that
/// is the mode in which every listed adapter passes a model at all (interactive
/// Grok passes none), and because it routes Claude, Codex and Gemini through
/// their Unix `sh -c '… "$@" < prompt'` stdin wrapper, which the arguments must
/// survive as separate elements.
async fn prepared_passthrough_argv(
    agent: AgentSoftware,
    fake_credential: &str,
    ah_flags: &[&str],
    passthrough: &[&str],
) -> Vec<String> {
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let home = tempfile::tempdir().expect("temp HOME");
    let work = tempfile::tempdir().expect("temp cwd");
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", home.path());
    let cwd = work.path().to_str().expect("utf-8 cwd").to_string();
    let mut argv = vec![
        "cmd",
        "--agent",
        agent.cli_arg(),
        "--home-isolation",
        "isolated",
        "--working-copy",
        "in-place",
        "--cwd",
        &cwd,
        "--prompt",
        "hello",
        "--non-interactive",
        "--agent-flags",
        fake_credential,
    ];
    argv.extend_from_slice(ah_flags);
    let mut wrapper = Wrapper::parse_from(argv);
    wrapper.args.passthrough_args = passthrough.iter().map(|arg| (*arg).to_string()).collect();

    let config = wrapper
        .args
        .build_agent_config(agent, &ResolvedCredentials::EnvironmentFallback)
        .await
        .unwrap_or_else(|error| panic!("{agent:?}: config builds: {error:#}"));
    let executor = ah_agents::agent_by_name(agent.cli_arg())
        .unwrap_or_else(|| panic!("{agent:?}: adapter is compiled in"));
    let cmd = executor
        .prepare_launch(config)
        .await
        .unwrap_or_else(|error| panic!("{agent:?}: launch prepares: {error}"));
    cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
}

/// Every model argument in `argv`, as `(option, value)`, for the spellings
/// given. Counted independently of `ah_agents::passthrough_args`, the code
/// under test, so the assertion cannot share its blind spots.
fn model_arguments<'a>(argv: &'a [String], spellings: &[&str]) -> Vec<(&'a str, &'a str)> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index].as_str();
        if arg == "--" {
            break;
        }
        if spellings.contains(&arg) {
            found.push((arg, argv.get(index + 1).map(String::as_str).unwrap_or("")));
            index += 1;
        } else if let Some((option, value)) = arg.split_once('=') {
            if spellings.contains(&option) {
                found.push((option, value));
            }
        }
        index += 1;
    }
    found
}

/// HL2: a `--model` given after `--` is the only model argument the agent
/// receives — whether Agent Harbor would otherwise have added its policy
/// default or an explicit `--model` of its own.
///
/// Fails on the pre-HL2 code twice over: the passthrough `--model` never
/// reached the argv at all, and Agent Harbor's own model argument did.
#[tokio::test]
#[serial_test::serial(env)]
async fn passthrough_model_argument_suppresses_policy_model() {
    let _env = crate::test_env::EnvSnapshot::take();
    for case in PASSTHROUGH_CASES {
        for spelling in case.model_spellings {
            for ah_flags in [&[][..], &["--model", "ah-explicit-model"][..]] {
                let passthrough = [*spelling, "operator-model", "--verbose"];
                let argv = prepared_passthrough_argv(
                    case.agent,
                    case.fake_credential,
                    ah_flags,
                    &passthrough,
                )
                .await;
                assert_eq!(
                    model_arguments(&argv, case.model_spellings),
                    vec![(*spelling, "operator-model")],
                    "{:?} with AH flags {ah_flags:?}: the operator's model must be the only \
                     model argument; argv: {argv:?}",
                    case.agent
                );
                assert!(
                    argv.windows(passthrough.len()).any(|window| window == passthrough),
                    "{:?}: passthrough arguments must appear verbatim and in order; argv: {argv:?}",
                    case.agent
                );
            }
        }

        // The inline `--model=value` form is the same choice.
        let argv = prepared_passthrough_argv(
            case.agent,
            case.fake_credential,
            &["--model", "ah-explicit-model"],
            &["--model=operator-model"],
        )
        .await;
        assert_eq!(
            model_arguments(&argv, case.model_spellings),
            vec![("--model", "operator-model")],
            "{:?}: `--model=value` after `--` must suppress Agent Harbor's model; argv: {argv:?}",
            case.agent
        );
    }
}

/// HL2 negative control: passthrough arguments that choose no model leave
/// Agent Harbor's explicit `--model` in place, and a `--model` that follows an
/// inner `--` is a positional for the agent, not a model choice.
///
/// Without this, `passthrough_model_argument_suppresses_policy_model` would
/// also pass if model injection were simply broken.
#[tokio::test]
#[serial_test::serial(env)]
async fn passthrough_without_model_keeps_agent_harbor_model() {
    let _env = crate::test_env::EnvSnapshot::take();
    for case in PASSTHROUGH_CASES {
        for passthrough in [
            &["--verbose"][..],
            &["--", "--model", "positional-text"][..],
        ] {
            let argv = prepared_passthrough_argv(
                case.agent,
                case.fake_credential,
                &["--model", "ah-explicit-model"],
                passthrough,
            )
            .await;
            let models = model_arguments(&argv, case.model_spellings);
            assert_eq!(
                models.len(),
                1,
                "{:?} with passthrough {passthrough:?}: Agent Harbor's model must still be \
                 passed exactly once; argv: {argv:?}",
                case.agent
            );
            assert!(
                models[0].1.ends_with("ah-explicit-model"),
                "{:?}: the model passed must be Agent Harbor's; argv: {argv:?}",
                case.agent
            );
        }
    }
}

/// HL2: passthrough arguments reach the agent's argv as single, unmodified
/// elements — including the shapes the old join-and-split path mangled — and
/// none of them becomes an environment variable. `--agent-flags` keeps its
/// `KEY=VALUE` environment behaviour alongside.
#[tokio::test]
#[serial_test::serial(env)]
async fn passthrough_args_reach_argv_verbatim_and_never_the_environment() {
    let _env = crate::test_env::EnvSnapshot::take();
    let passthrough = [
        "--permission-mode",
        "plan",
        "--flag=value",
        "HL2_PASSTHROUGH_PROBE=from-passthrough",
        "two words",
        "quote\"d 'arg'",
        "--",
        "after-inner-separator",
    ];
    for case in PASSTHROUGH_CASES {
        use super::super::account_resolution::ResolvedCredentials;

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let home = tempfile::tempdir().expect("temp HOME");
        let work = tempfile::tempdir().expect("temp cwd");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", home.path());
        let mut wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            case.agent.cli_arg(),
            "--home-isolation",
            "isolated",
            "--working-copy",
            "in-place",
            "--cwd",
            work.path().to_str().expect("utf-8 cwd"),
            "--prompt",
            "hello",
            "--non-interactive",
            "--agent-flags",
            case.fake_credential,
        ]);
        wrapper.args.passthrough_args = passthrough.iter().map(|arg| (*arg).to_string()).collect();
        let config = wrapper
            .args
            .build_agent_config(case.agent, &ResolvedCredentials::EnvironmentFallback)
            .await
            .expect("config builds");

        // `--agent-flags KEY=VALUE` is still an environment variable…
        let (credential_key, _) = case.fake_credential.split_once('=').unwrap();
        assert!(
            config.env_vars.iter().any(|(key, _)| key == credential_key),
            "{:?}: --agent-flags KEY=VALUE must still set the environment",
            case.agent
        );
        // …but nothing after `--` is, in any of the shapes that used to be.
        for (key, _) in &config.env_vars {
            assert!(
                key != "HL2_PASSTHROUGH_PROBE" && !key.starts_with('-'),
                "{:?}: passthrough token exported as environment variable {key:?}",
                case.agent
            );
        }

        let executor = ah_agents::agent_by_name(case.agent.cli_arg()).expect("adapter");
        let cmd = executor.prepare_launch(config).await.expect("launch prepares");
        let argv: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert!(
            argv.windows(passthrough.len()).any(|window| window == passthrough),
            "{:?}: passthrough arguments must appear verbatim, contiguous and in order; \
             argv: {argv:?}",
            case.agent
        );
    }
}

/// HL8: each of the six host-home agents' permission-bypass argument, as
/// specs/CLI/direct-launchers.md §"Permission posture" names it. `None` is
/// OpenCode, for which Agent Harbor adds none; `--auto` is the operator's own
/// spelling, which must still arrive exactly once.
const PERMISSION_POSTURE_CASES: &[(AgentSoftware, &str, Option<&str>, &str)] = &[
    (
        AgentSoftware::Claude,
        "--dangerously-skip-permissions",
        Some("--dangerously-skip-permissions"),
        "ANTHROPIC_API_KEY=test-key-not-a-real-credential",
    ),
    (
        AgentSoftware::Codex,
        "--dangerously-bypass-approvals-and-sandbox",
        Some("--dangerously-bypass-approvals-and-sandbox"),
        "OPENAI_API_KEY=test-key-not-a-real-credential",
    ),
    (
        AgentSoftware::AntiGravity,
        "--dangerously-skip-permissions",
        Some("--dangerously-skip-permissions"),
        "GEMINI_API_KEY=test-key-not-a-real-credential",
    ),
    (
        AgentSoftware::Grok,
        "--always-approve",
        Some("--always-approve"),
        "XAI_API_KEY=test-key-not-a-real-credential",
    ),
    (
        AgentSoftware::Amp,
        "--dangerously-allow-all",
        Some("--dangerously-allow-all"),
        "AMP_API_KEY=test-key-not-a-real-credential",
    ),
    (
        AgentSoftware::Opencode,
        "--auto",
        None,
        "OPENAI_API_KEY=test-key-not-a-real-credential",
    ),
];

/// How many argv elements before the first bare `--` spell `flag`, as
/// `--flag` or `--flag=value`. Counted here rather than with
/// `ah_agents::passthrough_args`, the code under test.
fn flag_occurrences(argv: &[String], flag: &str) -> usize {
    let inline = format!("{flag}=");
    argv.iter()
        .take_while(|arg| arg.as_str() != "--")
        .filter(|arg| arg.as_str() == flag || arg.starts_with(&inline))
        .count()
}

/// HL8: a direct launch, which always runs without Agent Harbor's own
/// permission prompts (owner decision 2026-10-16), carries each agent's
/// permission-bypass argument exactly once: Agent Harbor's copy when the
/// arguments after `--` omit it, and only the operator's when they already
/// supply it, as `--flag` or `--flag=value`. OpenCode gets none from Agent
/// Harbor, and the operator's `--auto` arrives once.
///
/// Fails with the de-duplication removed from any adapter (the flag appears
/// twice for that agent).
#[tokio::test]
#[serial_test::serial(env)]
async fn unsandboxed_launch_permission_posture_matches_spec() {
    let _env = crate::test_env::EnvSnapshot::take();
    for (agent, flag, ah_bypass, fake_credential) in PERMISSION_POSTURE_CASES {
        let argv = prepared_passthrough_argv(*agent, fake_credential, &[], &["--verbose"]).await;
        assert_eq!(
            flag_occurrences(&argv, flag),
            usize::from(ah_bypass.is_some()),
            "{agent:?} without the flag after `--`: Agent Harbor's bypass must appear \
             {} time(s); argv: {argv:?}",
            usize::from(ah_bypass.is_some()),
        );

        for operator in [flag.to_string(), format!("{flag}=true")] {
            let passthrough = [operator.as_str(), "--verbose"];
            let argv = prepared_passthrough_argv(*agent, fake_credential, &[], &passthrough).await;
            assert_eq!(
                flag_occurrences(&argv, flag),
                1,
                "{agent:?} with {operator:?} after `--`: the bypass must appear exactly once; \
                 argv: {argv:?}"
            );
            assert!(
                argv.windows(passthrough.len()).any(|window| window == passthrough),
                "{agent:?}: the operator's spelling must be the one that reaches the agent; \
                 argv: {argv:?}"
            );
        }
    }
}

/// Self-Hosted-Fleet M6: `--split` only places the attachment `--attach`
/// makes, and `--attach` needs a server target; both are refused before
/// anything is sent anywhere. The binary-level counterpart is
/// `test_agent_start_split_without_attach_is_refused`
/// (`tests/session_attach_placement_m6.rs`).
#[test]
#[serial_test::parallel(env)]
fn test_attach_flag_rules_are_enforced() {
    use crate::session_attach_placement::AttachSplit;
    let err = AgentStartArgs::validate_attach_flags(false, Some(AttachSplit::None), true)
        .expect_err("--split without --attach");
    assert!(err.to_string().contains("pass --attach too"), "{err}");
    let err = AgentStartArgs::validate_attach_flags(false, Some(AttachSplit::Vertical), false)
        .expect_err("--split without --attach, local");
    assert!(err.to_string().contains("pass --attach too"), "{err}");
    let err = AgentStartArgs::validate_attach_flags(true, None, false)
        .expect_err("--attach without a server");
    assert!(err.to_string().contains("--attach needs a server"), "{err}");
    AgentStartArgs::validate_attach_flags(true, Some(AttachSplit::Auto), true)
        .expect("--attach --split with a server");
    AgentStartArgs::validate_attach_flags(true, None, true).expect("--attach with a server");
    AgentStartArgs::validate_attach_flags(false, None, false).expect("neither flag");
}

/// A shared-scope credential must not be displaced by a fresher host file.
///
/// `CredentialKind::LongLivedIssuedToken` is a `claude setup-token` and its
/// peers: minted once, reused for months, and documented as "exempt from
/// per-executor lineage and refresh orchestration; shareable until expiry".
/// The host's own `~/.claude/.credentials.json` is normally a
/// `RotatingToken`, which the same enum documents as "must never be shared
/// live: each executor owns its own lineage".
///
/// Before this guard existed, `read_external_host_credentials_if_fresher`
/// compared only FRESHNESS, so the rotating host credential won whenever it
/// had been refreshed more recently — which is always, because refreshing is
/// what rotating tokens do. The imported token was then projected into every
/// AH-managed home, so one agent's refresh invalidated the token every other
/// agent was holding. Measured on this workstation: eleven concurrent Claude
/// Code processes resolved to one credentials file (inode 19028914), and that
/// file rotated roughly every five minutes.
///
/// `an_unclassified_account_still_imports_a_fresher_host_credential` below is
/// this test's POSITIVE CONTROL: it uses the same fixture and only drops the
/// recorded kind, and it must IMPORT. Without it, this test would pass if the
/// fixture failed any of the four earlier filters (shape compatibility,
/// account attribution, freshness, or byte-equality) and would prove nothing.
#[tokio::test]
#[serial_test::serial(env, review_credential_env)]
async fn a_setup_token_account_ignores_a_fresher_host_credential() {
    let _env = crate::test_env::EnvSnapshot::take();
    let fixture = host_credential_precedence_fixture("setup-token-account").await;
    let account = fixture
        .account
        .clone()
        .with_credential_kind(ah_credentials::kind::CredentialKind::LongLivedIssuedToken);

    let imported = fixture
        .args
        .read_external_host_credentials_if_fresher(&fixture.config, &account, &fixture.current)
        .await
        .expect("host credential probe must not error");

    assert!(
        imported.is_none(),
        "a long-lived issued token must stay authoritative over a fresher host \
         rotating credential, but the host file was imported: {:?}",
        imported.map(|material| material.credential_path)
    );
}

/// The positive control for the test above, and the compatibility guarantee.
///
/// An account with NO recorded `credential_kind` keeps the previous
/// freshness-only behaviour: the guard must not silently suppress an import
/// the operator may still depend on. This also proves the fixture can reach
/// the import at all, so the sibling test's `is_none()` is attributable to
/// the recorded kind rather than to a fixture that never qualified.
#[tokio::test]
#[serial_test::serial(env, review_credential_env)]
async fn an_unclassified_account_still_imports_a_fresher_host_credential() {
    let _env = crate::test_env::EnvSnapshot::take();
    let fixture = host_credential_precedence_fixture("unclassified-account").await;
    assert!(
        fixture.account.credential_kind.is_none(),
        "the control's account must carry no recorded kind"
    );

    let imported = fixture
        .args
        .read_external_host_credentials_if_fresher(
            &fixture.config,
            &fixture.account,
            &fixture.current,
        )
        .await
        .expect("host credential probe must not error");

    let imported = imported.expect(
        "an unclassified account must still import a fresher host credential; if this is None \
         the fixture never qualified and the sibling test proves nothing",
    );
    assert_eq!(
        imported.credentials["claudeAiOauth"]["accessToken"],
        serde_json::json!("host-rotating-marker"),
        "the imported credential must be the host file's"
    );
}

struct HostCredentialPrecedenceFixture {
    args: AgentStartArgs,
    config: ah_credentials::CredentialsConfig,
    account: ah_credentials::Account,
    current: StoredAccountCredentialMaterial,
    _real_home: tempfile::TempDir,
    _config_root: tempfile::TempDir,
    _no_storage_override: EnvVarGuard,
    _test_home: EnvVarGuard,
}

/// One registry account plus a host credential that is newer by the field the
/// code actually compares.
///
/// Freshness is expressed through `claudeAiOauth.expiresAt`, which
/// `credential_logical_freshness` consults BEFORE falling back to file mtime,
/// so the ordering is deterministic rather than a race between two writes.
///
/// `_AH_INTERNAL_CREDENTIALS_STORAGE_PATH` is REMOVED rather than set empty:
/// the early-out tests `var_os(..).is_some()`, so an empty value would
/// short-circuit before the credential-kind guard and make every test here
/// vacuous.
async fn host_credential_precedence_fixture(name: &str) -> HostCredentialPrecedenceFixture {
    let real_home = tempfile::tempdir().expect("fake real home");
    let host_claude = real_home.path().join(".claude");
    std::fs::create_dir_all(&host_claude).expect("host .claude dir");
    std::fs::write(
        host_claude.join(".credentials.json"),
        br#"{"claudeAiOauth":{"accessToken":"host-rotating-marker","refreshToken":"host-refresh","expiresAt":9000000000000}}"#,
    )
    .expect("write host credential");

    let config_root = tempfile::tempdir().expect("config root");
    let config = ah_credentials::CredentialsConfig::default()
        .with_base_config_dir(config_root.path().to_path_buf());

    let account = ah_credentials::Account::new(name.to_string(), AgentSoftware::Claude);
    let mut registry = ah_credentials::types::AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    ah_credentials::storage::write_credential_file(
        &config,
        &account.name,
        &account.agent,
        account.encrypted,
        br#"{"claudeAiOauth":{"accessToken":"vault-setup-token","expiresAt":1000000000000}}"#,
    )
    .await
    .expect("write registry credential");

    let current = StoredAccountCredentialMaterial {
        credentials: serde_json::json!({
            "claudeAiOauth": {"accessToken": "vault-setup-token", "expiresAt": 1000000000000i64}
        }),
        origin: StoredAccountCredentialOrigin::Registry,
        credential_path: ah_credentials::storage::credential_file_path(
            &config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .expect("registry credential path"),
    };

    let no_storage_override = EnvVarGuard::remove(CREDENTIALS_STORAGE_OVERRIDE_ENV);
    let test_home = EnvVarGuard::set_path(ah_core::user_home::AH_TEST_HOME_ENV, real_home.path());

    let mut args = vm_orch_test_args("local", "auto", "auto");
    args.account = Some(account.name.clone());
    args.non_interactive = true;

    HostCredentialPrecedenceFixture {
        args,
        config,
        account,
        current,
        _real_home: real_home,
        _config_root: config_root,
        _no_storage_override: no_storage_override,
        _test_home: test_home,
    }
}

/// Agent Notification Channel M6: `tui_inject_for_launch` arms TUI injection
/// only for a session whose traffic passes no proxy and that no native tier
/// reaches — Claude Code 2.1.272 next-turn, Codex 0.154.0 (its hook
/// unverified) steering — and declines, with a reason, a proxied session, a
/// verified hook (Codex 0.162.1), a non-interactive launch, an unverified or
/// unreported version and an agent with no TUI row (which is not probed). A
/// decline is still a decision for the session, so the recorder never takes
/// one from the agent; only a launch without a session binding has none.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_tui_injection_decision_serves_only_sessions_nothing_else_reaches() {
    use ah_domain_types::tui_inject::InjectionBoundary;
    let binding = notification_hook_binding(Some("ses_m6"), Ok(fixture_daemon_database()), "org_a")
        .expect("bindable");
    let binding = &binding;
    async fn decide(
        agent: AgentSoftware,
        probe: &VersionProbeAgent,
        binding: &ah_agents::notification_capability::HookBinding,
        proxied: bool,
        interactive: bool,
    ) -> ah_domain_types::tui_inject::TuiInjectDecision {
        tui_inject_for_launch(
            agent,
            probe,
            Some(binding),
            proxied,
            interactive,
            true,
            None,
        )
        .await
        .expect("a launch with a session binding always gets a decision")
    }

    let claude = VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272"));
    let decision = decide(AgentSoftware::Claude, &claude, binding, false, true).await;
    assert_eq!(decision.boundary, Some(InjectionBoundary::NextTurn));
    assert_eq!(decision.session_id, "ses_m6");
    assert_eq!(decision.agent, "claude_code");
    assert_eq!(decision.agent_version.as_deref(), Some("2.1.272"));
    assert_eq!(decision.validate(), Ok(()));

    let codex = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.154.0"));
    assert_eq!(
        decide(AgentSoftware::Codex, &codex, binding, false, true).await.boundary,
        Some(InjectionBoundary::MidTurnSteer),
        "Codex outside its hook range steers"
    );

    for (label, agent, probe, proxied, interactive) in [
        (
            "proxied",
            AgentSoftware::Claude,
            VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272")),
            true,
            true,
        ),
        (
            "hooked",
            AgentSoftware::Codex,
            VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.162.1")),
            false,
            true,
        ),
        (
            "non-interactive",
            AgentSoftware::Claude,
            VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272")),
            false,
            false,
        ),
        (
            "unverified",
            AgentSoftware::Claude,
            VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.139")),
            false,
            true,
        ),
        (
            "unreported",
            AgentSoftware::Claude,
            VersionProbeAgent::new(VersionProbeBehaviour::Fails),
            false,
            true,
        ),
    ] {
        let decision = decide(agent, &probe, binding, proxied, interactive).await;
        assert_eq!(decision.boundary, None, "{label}: declined");
        assert!(
            decision.reason.as_deref().is_some_and(|reason| !reason.is_empty()),
            "{label}: the decline says why"
        );
    }

    let amp = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.0.1792022479"));
    assert_eq!(
        decide(AgentSoftware::Amp, &amp, binding, false, true).await.boundary,
        None
    );
    assert_eq!(amp.probes(), 0, "an agent with no TUI row is not probed");

    // A hook-signalled agent (Goose 1.50.1) is armed only in a managed home:
    // its turn hooks are never written into the operator's own.
    let goose = VersionProbeAgent::new(VersionProbeBehaviour::Reports("1.50.1"));
    assert_eq!(
        decide(AgentSoftware::Goose, &goose, binding, false, true).await.boundary,
        Some(InjectionBoundary::NextTurn)
    );
    let host_home = tui_inject_for_launch(
        AgentSoftware::Goose,
        &goose,
        Some(binding),
        false,
        true,
        false,
        None,
    )
    .await
    .expect("a decision");
    assert_eq!(
        host_home.boundary, None,
        "no hooks on the operator's home, no injection"
    );
    assert!(
        host_home
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("managed home"))
    );
    let claude_host_home = tui_inject_for_launch(
        AgentSoftware::Claude,
        &claude,
        Some(binding),
        false,
        true,
        false,
        None,
    )
    .await
    .expect("a decision");
    assert_eq!(
        claude_host_home.boundary,
        Some(InjectionBoundary::NextTurn),
        "Claude Code's hooks reach its process through --settings on any home"
    );

    let reused = VersionProbeAgent::new(VersionProbeBehaviour::Reports("0.162.1"));
    assert_eq!(
        tui_inject_for_launch(
            AgentSoftware::Codex,
            &reused,
            Some(binding),
            false,
            true,
            true,
            Some(Some("0.154.0".to_string()))
        )
        .await
        .expect("a decision")
        .boundary,
        Some(InjectionBoundary::MidTurnSteer),
        "an already-probed version decides the tier"
    );
    assert_eq!(reused.probes(), 0, "and is not probed again");

    assert!(
        tui_inject_for_launch(
            AgentSoftware::Claude,
            &claude,
            None,
            false,
            true,
            true,
            None
        )
        .await
        .is_none(),
        "without a session binding there is no session to decide for"
    );
}

/// The decision reaches the recorder over its IPC socket: a real
/// `ah_recorder::ipc::IpcServer` receives exactly the serialized decision,
/// and `send_tui_inject_decision` reports the recorder's answer; with no
/// recorder socket nothing is sent.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_tui_injection_decision_is_handed_to_the_recorder_over_its_ipc_socket() {
    use ah_domain_types::tui_inject::{DECISION_PROTOCOL, InjectionBoundary, TuiInjectDecision};
    let scratch = tempfile::tempdir().expect("tempdir");
    let socket = scratch.path().join("recorder.sock");
    let (_server, mut commands) = ah_recorder::ipc::IpcServer::start(
        ah_recorder::ipc::IpcServerConfig {
            daemon_spawner: None,
            socket_path: socket.clone(),
        },
        std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
    )
    .await
    .expect("start the recorder IPC server");
    let decision = TuiInjectDecision {
        protocol: DECISION_PROTOCOL,
        session_id: "ses_m6".into(),
        agent: "claude_code".into(),
        agent_version: Some("2.1.272".into()),
        boundary: Some(InjectionBoundary::NextTurn),
        reason: None,
        idle_backstop: None,
    };
    let recorder = tokio::spawn(async move {
        let mut seen = Vec::new();
        for answer in [true, false] {
            match commands.recv().await {
                Some(ah_recorder::ipc::IpcCommand::TuiInjection {
                    decision,
                    response_tx,
                }) => {
                    seen.push(decision);
                    let _ = response_tx.send(if answer {
                        ah_recorder::ipc::Response::success(0, 0, 0)
                    } else {
                        ah_recorder::ipc::Response::error("already decided".into())
                    });
                }
                other => panic!("expected a TUI injection decision, got {other:?}"),
            }
        }
        seen
    });
    assert!(send_tui_inject_decision(&decision, Some(socket.clone())).await);
    assert!(
        !send_tui_inject_decision(&decision, Some(socket.clone())).await,
        "a refusal is reported"
    );
    let seen = recorder.await.expect("join");
    assert_eq!(
        seen.iter()
            .map(|bytes| TuiInjectDecision::from_bytes(bytes).expect("a decision"))
            .collect::<Vec<_>>(),
        vec![decision.clone(), decision.clone()]
    );
    assert!(
        !send_tui_inject_decision(&decision, None).await,
        "with no recorder nothing is sent"
    );
}

/// SDS5: a sandboxed session keeps its capability token, and reaches the
/// daemon's token-only session listener only through a slirp uplink, as a
/// per-port exception at the slirp host address. A non-loopback or
/// non-HTTP listener URL is never opened, and without a token nothing is
/// passed.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn sandboxed_sessions_reach_only_the_session_listener_with_their_token() {
    use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV};
    let token = "invented-session-token";
    let listener = "http://127.0.0.1:41733/api/v1";

    let with_uplink = sandbox_daemon_session_access(Some(token), Some(listener), true);
    assert_eq!(with_uplink.host_loopback_port, Some(41733));
    assert_eq!(
        with_uplink.env,
        vec![
            (SESSION_TOKEN_ENV.to_string(), token.to_string()),
            (
                SESSION_URL_ENV.to_string(),
                format!("http://{}:41733/api/v1", sandbox_core::SLIRP_HOST_ADDR)
            ),
        ]
    );

    let without_uplink = sandbox_daemon_session_access(Some(token), Some(listener), false);
    assert_eq!(without_uplink.host_loopback_port, None);
    assert_eq!(
        without_uplink.env,
        vec![(SESSION_TOKEN_ENV.to_string(), token.to_string())]
    );

    for not_opened in [
        "http://192.0.2.10:41733/api/v1",
        "https://127.0.0.1:41733/api/v1",
        "http://127.0.0.1/api/v1",
        "not a url",
    ] {
        let access = sandbox_daemon_session_access(Some(token), Some(not_opened), true);
        assert_eq!(access.host_loopback_port, None, "{not_opened}");
        assert!(
            access.env.iter().all(|(key, _)| key != SESSION_URL_ENV),
            "{not_opened}"
        );
    }

    assert_eq!(
        sandbox_daemon_session_access(None, Some(listener), true),
        SandboxDaemonSessionAccess::default()
    );
    assert_eq!(
        sandbox_daemon_session_access(Some("  "), Some(listener), true),
        SandboxDaemonSessionAccess::default()
    );
}

/// Necessary services (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7):
/// every capture route upstream and custom backend on the host's loopback is
/// rewritten to the slirp host address and its port named, exactly those
/// ports; a remote route, a route after the wrapper's `--` (the agent's own
/// arguments) and every other argument are left alone, and without an
/// uplink nothing is rewritten or opened.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn capture_route_upstreams_on_the_host_loopback_cross_the_sandbox_at_their_ports() {
    let slirp = sandbox_core::SLIRP_HOST_ADDR;
    let launch = || -> Vec<String> {
        [
            "/bin/llm-api-proxy",
            "raw-tls-mitm-launch",
            "--out-dir",
            "/tmp/capture",
            "--route",
            "api.anthropic.com=http://127.0.0.1:41001",
            "--route",
            "127.0.0.1=http://127.0.0.1:41001",
            "--route",
            "api.openai.com=http://localhost:41002/v1,backend=http://127.0.0.1:41003",
            "--route",
            "chatgpt.com=https://chatgpt.com",
            "--route",
            "blackholed.example=http://127.0.0.1:9",
            "--",
            "/bin/agent",
            "--route",
            "api.example=http://127.0.0.1:41999",
        ]
        .map(str::to_string)
        .to_vec()
    };

    let mut args = launch();
    let ports = sandbox_capture_route_access(&mut args, true);
    assert_eq!(ports, vec![41001, 41002, 41003, 9]);
    let expected: Vec<String> = [
        "/bin/llm-api-proxy".to_string(),
        "raw-tls-mitm-launch".to_string(),
        "--out-dir".to_string(),
        "/tmp/capture".to_string(),
        "--route".to_string(),
        format!("api.anthropic.com=http://{slirp}:41001"),
        "--route".to_string(),
        // The source host is the agent's side and stays loopback.
        format!("127.0.0.1=http://{slirp}:41001"),
        "--route".to_string(),
        format!("api.openai.com=http://{slirp}:41002/v1,backend=http://{slirp}:41003"),
        "--route".to_string(),
        "chatgpt.com=https://chatgpt.com".to_string(),
        "--route".to_string(),
        format!("blackholed.example=http://{slirp}:9"),
        "--".to_string(),
        "/bin/agent".to_string(),
        "--route".to_string(),
        "api.example=http://127.0.0.1:41999".to_string(),
    ]
    .to_vec();
    assert_eq!(args, expected);

    let mut without_uplink = launch();
    assert!(sandbox_capture_route_access(&mut without_uplink, false).is_empty());
    assert_eq!(without_uplink, launch());

    let mut not_wrapped: Vec<String> = [
        "/bin/agent",
        "--route",
        "api.example=http://127.0.0.1:41999",
    ]
    .map(str::to_string)
    .to_vec();
    assert!(sandbox_capture_route_access(&mut not_wrapped, true).is_empty());
    assert_eq!(not_wrapped[2], "api.example=http://127.0.0.1:41999");
}

/// Necessary services (§7): the session's REST server is its session
/// listener as the sandbox reaches it. A launch's `AH_SDK_BASE_URL` on the
/// host's loopback (the main REST port) is replaced by it; one naming
/// another server is left alone; with no reachable listener there is none.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn the_sdk_base_url_of_a_sandboxed_session_is_its_session_listener() {
    let listener = format!("http://{}:41733/api/v1", sandbox_core::SLIRP_HOST_ADDR);
    for main_port in [
        "http://127.0.0.1:3001/api/v1",
        "http://localhost:3001/api/v1",
        "http://[::1]:3001/api/v1",
    ] {
        assert_eq!(
            sandbox_sdk_base_url(Some(main_port), Some(&listener)).as_deref(),
            Some(listener.as_str()),
            "{main_port}"
        );
    }
    assert_eq!(
        sandbox_sdk_base_url(None, Some(&listener)).as_deref(),
        Some(listener.as_str())
    );
    assert_eq!(
        sandbox_sdk_base_url(Some("https://hub.example.test/api/v1"), Some(&listener)),
        None,
        "a remote server is not this host's REST server"
    );
    assert_eq!(
        sandbox_sdk_base_url(Some("http://127.0.0.1:3001/api/v1"), None),
        None,
        "the main port is never the way in"
    );
}

/// Account Limits Dashboard AL2c: a sandboxed capture wrapper's limit-ingest
/// listener crosses the Linux sandbox only as `AH_DAEMON_SESSION_URL` does
/// (SDS5): with a slirp uplink, a loopback `http` URL is rewritten to the
/// slirp host address and its port becomes a per-port exception, the token
/// riding along unchanged; without an uplink, or for any other URL, both
/// variables are dropped, so the wrapper records nothing rather than
/// reaching a host it was not allowed to.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn the_ingest_url_crosses_the_linux_sandbox_only_through_a_slirp_uplink() {
    use ah_rest_api_contract::{ACCOUNT_LIMITS_INGEST_TOKEN_ENV, ACCOUNT_LIMITS_INGEST_URL_ENV};
    let token = "invented-ingest-token-al2c";
    let env_with = |url: &str| {
        vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            (ACCOUNT_LIMITS_INGEST_URL_ENV.to_string(), url.to_string()),
            (
                ACCOUNT_LIMITS_INGEST_TOKEN_ENV.to_string(),
                token.to_string(),
            ),
        ]
    };

    let mut env = env_with("http://127.0.0.1:41733/api/v1");
    assert_eq!(carry_limit_ingest_into_sandbox(&mut env, true), Some(41733));
    assert_eq!(
        env,
        vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            (
                ACCOUNT_LIMITS_INGEST_URL_ENV.to_string(),
                format!("http://{}:41733/api/v1", sandbox_core::SLIRP_HOST_ADDR)
            ),
            (
                ACCOUNT_LIMITS_INGEST_TOKEN_ENV.to_string(),
                token.to_string()
            ),
        ]
    );

    let only_path = vec![("PATH".to_string(), "/usr/bin".to_string())];
    let mut env = env_with("http://127.0.0.1:41733/api/v1");
    assert_eq!(carry_limit_ingest_into_sandbox(&mut env, false), None);
    assert_eq!(env, only_path, "no uplink: both variables are dropped");

    for not_opened in [
        "http://192.0.2.10:41733/api/v1",
        "https://127.0.0.1:41733/api/v1",
        "http://127.0.0.1/api/v1",
        "not a url",
    ] {
        let mut env = env_with(not_opened);
        assert_eq!(
            carry_limit_ingest_into_sandbox(&mut env, true),
            None,
            "{not_opened}"
        );
        assert_eq!(env, only_path, "{not_opened}");
    }

    let mut untouched = only_path.clone();
    assert_eq!(carry_limit_ingest_into_sandbox(&mut untouched, true), None);
    assert_eq!(
        untouched, only_path,
        "a launch that records nothing is unchanged"
    );
}

/// Account Limits Dashboard AL2c, the default network posture: a default
/// `ah claude` launch (no `--allow-network`) whose agent's LLM endpoint is
/// its provider's default gets the restricted slirp uplink from the egress
/// planner, so the ingest listener crosses as its per-port exception there
/// too, not only under `--allow-network`. The plan is the one
/// `sandbox_egress_plan` produces from the hosts `llm_endpoint_egress_hosts`
/// derives, as the sandbox arm computes it. The integration test runs with
/// `--allow-network` (a hermetic fixture provider cannot pass the default
/// DNS allowlist), so this cell is what pins the default posture's half;
/// that a per-port exception is reachable through the restricted uplink is
/// `remote_llm_proxy_e2e.rs`'s `e2e_remote_proxy_works_under_default_linux_sandbox`.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn the_ingest_url_crosses_the_default_posture_sandbox() {
    use ah_rest_api_contract::{ACCOUNT_LIMITS_INGEST_TOKEN_ENV, ACCOUNT_LIMITS_INGEST_URL_ENV};
    let hosts = llm_endpoint_egress_hosts(None, &[], AgentSoftware::Claude);
    assert!(
        !hosts.is_empty(),
        "premise: the default provider host is known"
    );
    let plan = sandbox_egress_plan(false, false, &[], &hosts);
    let mut env = vec![
        (
            ACCOUNT_LIMITS_INGEST_URL_ENV.to_string(),
            "http://127.0.0.1:41733/api/v1".to_string(),
        ),
        (
            ACCOUNT_LIMITS_INGEST_TOKEN_ENV.to_string(),
            "invented-ingest-token-al2c".to_string(),
        ),
    ];
    assert_eq!(
        carry_limit_ingest_into_sandbox(&mut env, plan.allow_internet),
        Some(41733),
        "the default posture carries the listener as a per-port exception"
    );
    assert_eq!(
        env[0].1,
        format!("http://{}:41733/api/v1", sandbox_core::SLIRP_HOST_ADDR)
    );
}

/// Account Limits Dashboard AL2: `ah agent start` stamps this device's id on
/// the `/prepare-session` binding of a stored-account launch the daemon
/// registry tracks, so the proxy's passive limit recorder attributes the
/// session's limit headers to this device
/// (`specs/Account-Limits-Dashboard.md` § Rank 1). Without the registry row
/// the binding has no database to write to, and carries no device id.
///
/// The expected id is derived independently from this host's enrollment
/// state directory with `ah_device_id`, the derivation every other recorder
/// of this device uses (the `accounts.toml` import, `ah servers`). The
/// binding is also checked in its wire form, since the proxy reads it from
/// the request body. No mock: the real argument parser, the real stored
/// account (an invented key) and the real binding builder.
///
/// @tag ah-cli
/// @tag unit
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn proxy_session_binding_carries_this_devices_id_for_limit_recording() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    let _log = create_test_log("proxy-binding-device-id");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

    let account = ah_credentials::Account::new(
        "al2-device".to_string(),
        ah_credentials::AgentSoftware::Codex,
    );
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &serde_json::json!({ "OPENAI_API_KEY": "sk-invented-al2-device-fixture" }),
        None,
        None,
    )
    .await
    .expect("stored account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut args = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "al2-device",
        "--prompt",
        "hello",
        "--non-interactive",
    ])
    .args;
    let resolved = ResolvedCredentials::Account(Box::new(account));
    let materials = args
        .proxy_credential_materials(&ah_agents::codex(), AgentSoftware::Codex, &resolved, None)
        .await
        .expect("proxy materials of the stored account");

    let config = crate::config::load_config(None, None, None).expect("configuration loads");
    let state_dir =
        crate::enroll::paths::EnrollmentPaths::resolve_for_host(&config.resolved_json, None, None)
            .expect("enrollment paths resolve")
            .state_dir;
    let expected = ah_device_id::DeviceIdentity::for_host(&state_dir)
        .expect("device identity")
        .resolve()
        .expect("device id resolves")
        .as_str()
        .to_string();
    assert_eq!(expected.len(), 32, "a device id is 32 hex digits");

    // Not tracked by the daemon registry: nothing to record into.
    let untracked = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(untracked.device_id, None);
    assert_eq!(untracked.database, None);

    // AL9: an untracked launch still names the daemon database once it
    // exists, so the proxy's cached reset fallback can read the account
    // limits store; it records nothing (no device id) and persists no
    // ledger (no session id).
    let daemon_database = temp_dir.path().join("daemon-untracked.sqlite");
    args.launch_affinity.daemon_database = Some(daemon_database.clone());
    let not_created = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(
        not_created.database, None,
        "no database file, nothing to read"
    );
    std::fs::write(&daemon_database, b"").expect("create the daemon database file");
    let untracked = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(
        untracked.database.as_deref(),
        Some(daemon_database.as_path())
    );
    assert_eq!(untracked.device_id, None);
    assert_eq!(untracked.session_id, None);

    args.launch_affinity.registry = Some(SessionRegistryRef {
        database: temp_dir.path().join("daemon.sqlite"),
        session_id: "ses-al2-device-fixture".to_string(),
    });
    let binding = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(binding.device_id.as_deref(), Some(expected.as_str()));
    assert_eq!(binding.associated_account.as_deref(), Some("al2-device"));
    assert_eq!(
        binding.session_id.as_deref(),
        Some("ses-al2-device-fixture")
    );

    let wire = serde_json::to_value(&binding).expect("the binding serializes");
    assert_eq!(wire["device_id"], serde_json::json!(expected));
    let decoded: llm_api_proxy::rate_limit_wait::SessionAccountBinding =
        serde_json::from_value(wire.clone()).expect("the proxy decodes the binding");
    assert_eq!(decoded.device_id.as_deref(), Some(expected.as_str()));

    // The id is stable: a second launch of this device stamps the same id.
    let again = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(again.device_id, binding.device_id);

    // AL26: without a breakage outbox lease (the consent gate is off) the
    // binding carries no outbox coordinates.
    assert_eq!(binding.breakage_outbox, None);
    assert!(wire.get("breakage_outbox").is_none(), "{wire}");
}

/// Account Limits Dashboard AL26 (closes AL22's deviation 4): a launch that
/// holds a breakage outbox lease (the consent gate is on) hands its
/// prepared proxy session the lease's coordinates in the `/prepare-session`
/// binding, only when the session records limits (a device id); the token is
/// not printed by the binding's `Debug`, and the proxy decodes it. A launch
/// the daemon registry does not track (no device id) gets none, lease or
/// not. All values are invented.
///
/// @tag ah-cli
/// @tag unit
#[tokio::test]
#[serial_test::serial(env, custom_llm_api_env)]
async fn test_al26_the_prepared_session_binding_carries_the_breakage_outbox_only_with_a_recorder() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    const TOKEN: &str = "invented-al26-gui-token-6b1f";
    let _log = create_test_log("proxy-binding-breakage-outbox");
    let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());
    let account = ah_credentials::Account::new(
        "al26-device".to_string(),
        ah_credentials::AgentSoftware::Codex,
    );
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &account,
        &serde_json::json!({ "OPENAI_API_KEY": "sk-invented-al26-device-fixture" }),
        None,
        None,
    )
    .await
    .expect("stored account credentials should be written");

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut args = Wrapper::parse_from([
        "cmd",
        "--agent",
        "codex",
        "--account",
        "al26-device",
        "--prompt",
        "hello",
        "--non-interactive",
    ])
    .args;
    let resolved = ResolvedCredentials::Account(Box::new(account));
    let materials = args
        .proxy_credential_materials(&ah_agents::codex(), AgentSoftware::Codex, &resolved, None)
        .await
        .expect("proxy materials of the stored account");
    args.launch_affinity.breakage_outbox_lease = Some(
        crate::breakage_reports_cmd::BreakageOutboxLease::fixture("http://127.0.0.1:4711", TOKEN),
    );

    // Untracked: no device id, so no recorder and no coordinates.
    let untracked = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(untracked.device_id, None);
    assert_eq!(untracked.breakage_outbox, None);

    args.launch_affinity.registry = Some(SessionRegistryRef {
        database: temp_dir.path().join("daemon.sqlite"),
        session_id: "ses-al26-device-fixture".to_string(),
    });
    let binding = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert!(binding.device_id.is_some());
    let coordinates = binding.breakage_outbox.clone().expect("the lease's coordinates");
    assert_eq!(coordinates.base_url, "http://127.0.0.1:4711");
    assert_eq!(coordinates.token, TOKEN);
    assert!(
        !format!("{binding:?}").contains(TOKEN),
        "the binding's Debug never prints the token"
    );
    let wire = serde_json::to_value(&binding).expect("the binding serializes");
    let decoded: llm_api_proxy::rate_limit_wait::SessionAccountBinding =
        serde_json::from_value(wire).expect("the proxy decodes the binding");
    assert_eq!(decoded.breakage_outbox, Some(coordinates.clone()));

    // The review's security finding: `/prepare-session` is plain HTTP, so
    // the coordinates go only to a proxy on this host. A proxy URL naming
    // another machine (documentation addresses and an invented name), or not
    // plain loopback http, gets the binding without them; a loopback proxy
    // gets them.
    for remote in [
        "http://192.0.2.10:18080",
        "http://proxy.example.invalid:18080",
        "https://127.0.0.1:18080",
        "http://[2001:db8::1]:18080",
        "not a url",
    ] {
        assert!(
            !AgentStartArgs::proxy_may_report_breakage(remote),
            "{remote}"
        );
        let binding = args
            .proxy_session_account_binding_for(remote, &materials, &resolved, None)
            .expect("a stored-account launch has a binding");
        assert_eq!(binding.breakage_outbox, None, "{remote}");
        assert!(
            binding.device_id.is_some(),
            "{remote}: the rest of the binding stays"
        );
    }
    for local in [
        "http://127.0.0.1:18080",
        "http://localhost:18080/",
        "http://[::1]:18080",
    ] {
        assert!(AgentStartArgs::proxy_may_report_breakage(local), "{local}");
        let binding = args
            .proxy_session_account_binding_for(local, &materials, &resolved, None)
            .expect("a stored-account launch has a binding");
        assert_eq!(
            binding.breakage_outbox.as_ref(),
            Some(&coordinates),
            "{local}"
        );
    }

    // Negative control: no lease (the gate is off), no coordinates.
    args.launch_affinity.breakage_outbox_lease = None;
    let binding = args
        .proxy_session_account_binding(&materials, &resolved, None)
        .expect("a stored-account launch has a binding");
    assert_eq!(binding.breakage_outbox, None);
}

/// Account Limits Dashboard AL2b: the account the capture wrapper's limit
/// recorder attributes a launch's traffic to is the stored account whose
/// credential the launch projected into the agent's home
/// ([`AgentStartArgs::build_agent_config_projecting`]). An account the launch
/// SELECTED — no `--account`, as on the operator's ordinary launches — is
/// projected and reported like a named one, for Claude and for Codex, and
/// so is a `--home-isolation host` launch's account, which HL5 projects into
/// an AH-owned projection home. An implicit account whose credential is
/// unreadable is not: its agent falls back to the environment's credential,
/// which must not be attributed to the account. All accounts and credentials are invented.
#[tokio::test]
#[serial_test::serial(env, remote_credential_home)]
async fn the_limit_recorder_is_given_the_projected_account_selected_or_named() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let _log = create_test_log("al2b-projected-account");
    let ah_home = tempfile::TempDir::new().expect("temp AH_HOME");
    let host_home = tempfile::TempDir::new().expect("temp host HOME");
    let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
    let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

    let stored = |name: &str, agent: ah_credentials::AgentSoftware| {
        ah_credentials::Account::new(name.to_string(), agent)
    };
    let claude = stored("work-selected-al2b", ah_credentials::AgentSoftware::Claude);
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &claude,
        &serde_json::json!({ "claudeAiOauth": {
            "accessToken": "invented-al2b-access",
            "refreshToken": "invented-al2b-refresh",
            "expiresAt": 4_102_444_800_000_u64,
            "scopes": ["user:inference"],
            "subscriptionType": "max"
        }}),
        None,
        None,
    )
    .await
    .expect("write the Claude fixture credential");
    let codex = stored("work-codex-al2b", ah_credentials::AgentSoftware::Codex);
    ah_credentials::storage::write_account_credentials(
        &ah_credentials::CredentialsConfig::default(),
        &codex,
        &serde_json::json!({ "OPENAI_API_KEY": "invented-al2b-codex-key" }),
        None,
        None,
    )
    .await
    .expect("write the Codex fixture credential");
    let launch = |agent: &str, extra: &[&str]| {
        let mut argv = vec![
            "cmd",
            "--agent",
            agent,
            "--prompt",
            "hello",
            "--non-interactive",
        ];
        argv.extend_from_slice(extra);
        Wrapper::parse_from(argv).args
    };
    let projected =
        |args: AgentStartArgs, agent: AgentSoftware, account: &ah_credentials::Account| {
            let account = account.clone();
            async move {
                args.build_agent_config_projecting(
                    agent,
                    &ResolvedCredentials::Account(Box::new(account)),
                )
                .await
                .expect("the config builds")
                .1
            }
        };

    // ---- selected (no --account) and named: the account is reported ----
    assert_eq!(
        projected(launch("claude", &[]), AgentSoftware::Claude, &claude)
            .await
            .as_deref(),
        Some("work-selected-al2b"),
        "a selected Claude account is the recorder's account"
    );
    assert_eq!(
        projected(
            launch("claude", &["--account", "work-selected-al2b"]),
            AgentSoftware::Claude,
            &claude
        )
        .await
        .as_deref(),
        Some("work-selected-al2b"),
        "a named Claude account likewise"
    );
    assert_eq!(
        projected(launch("codex", &[]), AgentSoftware::Codex, &codex).await.as_deref(),
        Some("work-codex-al2b"),
        "a selected Codex account is the recorder's account"
    );

    // ---- nothing projected: nothing to attribute ----
    assert_eq!(
        projected(
            launch("claude", &["--home-isolation", "host"]),
            AgentSoftware::Claude,
            &claude
        )
        .await
        .as_deref(),
        Some("work-selected-al2b"),
        "a host-home launch projects the selected account into its AH-owned projection \
         home (HL5), and its traffic carries that account"
    );
    AgentStartArgs::release_host_home_projections_of_this_process().await;
    let unreadable = stored(
        "work-unreadable-al2b",
        ah_credentials::AgentSoftware::Claude,
    );
    assert_eq!(
        projected(launch("claude", &[]), AgentSoftware::Claude, &unreadable).await,
        None,
        "an implicit account without a readable credential falls back to the environment's \
         credential, which is not the account's"
    );
    let (_, environment) = launch("claude", &[])
        .build_agent_config_projecting(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .expect("the config builds");
    assert_eq!(
        environment, None,
        "an environment-credential launch projects nothing"
    );
}

// ---------------------------------------------------------------------------
// HL5: stored accounts with the host HOME
// (`specs/Credentials-Management.md` § "Stored accounts with the host HOME")
// ---------------------------------------------------------------------------

/// The account each HL5 case selects, and the marker its credential carries.
/// None of these is a real credential.
const HL5_CLAUDE_OAUTH_TOKEN: &str = "sk-ant-oat01-hl5-account-oauth-marker";
const HL5_CLAUDE_SETUP_TOKEN: &str = "sk-ant-oat01-hl5-account-setup-marker";
const HL5_CODEX_ACCESS_TOKEN: &str = "hl5-account-codex-access-marker";
const HL5_CODEX_API_KEY: &str = "sk-hl5-account-codex-key-marker";
const HL5_GROK_API_KEY: &str = "xai-hl5-account-grok-key-marker";
/// What every ambient credential variable holds in the precedence test.
const HL5_AMBIENT: &str = "hl5-ambient-caller-credential";

/// One HL5 launch case: the agent, the account it selects, and how the
/// account's credential must reach the agent.
#[derive(Clone, Copy, Debug)]
struct Hl5Case {
    agent: AgentSoftware,
    account: &'static str,
    /// The variable carrying the account's credential to the agent and the
    /// value it must hold; `None` for a carrier that is a config directory.
    env_carrier: Option<(&'static str, &'static str)>,
    /// The config-directory variable naming the projection home's agent
    /// directory (`CODEX_HOME`, `GROK_HOME`), if any.
    dir_carrier: Option<&'static str>,
}

const HL5_CASES: &[Hl5Case] = &[
    Hl5Case {
        agent: AgentSoftware::Claude,
        account: "hl5-claude-oauth",
        env_carrier: Some(("ANTHROPIC_AUTH_TOKEN", HL5_CLAUDE_OAUTH_TOKEN)),
        dir_carrier: None,
    },
    Hl5Case {
        agent: AgentSoftware::Claude,
        account: "hl5-claude-setup",
        env_carrier: Some(("CLAUDE_CODE_OAUTH_TOKEN", HL5_CLAUDE_SETUP_TOKEN)),
        dir_carrier: None,
    },
    Hl5Case {
        agent: AgentSoftware::Codex,
        account: "hl5-codex-chatgpt",
        env_carrier: None,
        dir_carrier: Some("CODEX_HOME"),
    },
    Hl5Case {
        agent: AgentSoftware::Codex,
        account: "hl5-codex-key",
        env_carrier: Some(("OPENAI_API_KEY", HL5_CODEX_API_KEY)),
        dir_carrier: Some("CODEX_HOME"),
    },
    Hl5Case {
        agent: AgentSoftware::Grok,
        account: "hl5-grok-key",
        env_carrier: Some(("XAI_API_KEY", HL5_GROK_API_KEY)),
        dir_carrier: Some("GROK_HOME"),
    },
];

/// The stored credential of each HL5 account. Two accounts per agent, so a
/// fresher host file can never be attributed to one of them by default.
fn hl5_accounts() -> Vec<(&'static str, AgentSoftware, serde_json::Value)> {
    vec![
        (
            "hl5-claude-oauth",
            AgentSoftware::Claude,
            serde_json::json!({"claudeAiOauth": {
                "accessToken": HL5_CLAUDE_OAUTH_TOKEN,
                "refreshToken": "sk-ant-ort01-hl5-account-refresh",
                "expiresAt": 4_102_444_800_000_u64,
                "scopes": ["user:inference"],
                "subscriptionType": "max"
            }}),
        ),
        (
            "hl5-claude-setup",
            AgentSoftware::Claude,
            serde_json::json!({
                "CLAUDE_CODE_OAUTH_TOKEN": HL5_CLAUDE_SETUP_TOKEN,
                "token_kind": "setup-token"
            }),
        ),
        (
            "hl5-codex-chatgpt",
            AgentSoftware::Codex,
            serde_json::json!({
                "auth_mode": "chatgpt",
                "OPENAI_API_KEY": null,
                "tokens": {
                    "access_token": HL5_CODEX_ACCESS_TOKEN,
                    "id_token": "hl5-account-codex-id",
                    "refresh_token": "hl5-account-codex-refresh",
                    "account_id": "hl5-account"
                },
                "last_refresh": "2026-10-01T00:00:00Z"
            }),
        ),
        (
            "hl5-codex-key",
            AgentSoftware::Codex,
            serde_json::json!({"auth_mode": "apikey", "OPENAI_API_KEY": HL5_CODEX_API_KEY}),
        ),
        (
            "hl5-grok-key",
            AgentSoftware::Grok,
            serde_json::json!({"api_key": HL5_GROK_API_KEY, "credential_source": "XAI_API_KEY"}),
        ),
        (
            "hl5-grok-other",
            AgentSoftware::Grok,
            serde_json::json!({"api_key": "xai-hl5-other-account", "credential_source": "XAI_API_KEY"}),
        ),
    ]
}

/// A temporary real HOME holding the agents' own (fake) host logins, and a
/// temporary `AH_HOME` holding the HL5 stored accounts.
struct Hl5Fixture {
    home: tempfile::TempDir,
    ah_home: tempfile::TempDir,
    work: tempfile::TempDir,
    _guards: Vec<EnvVarGuard>,
}

impl Hl5Fixture {
    async fn new() -> Self {
        Self::with_accounts(hl5_accounts(), &[]).await
    }

    /// The fixture with `accounts` in the registry and `host_files` (relative
    /// path, contents) added to the agents' own logins in the HOME.
    async fn with_accounts(
        accounts: Vec<(&'static str, AgentSoftware, serde_json::Value)>,
        host_files: &[(&str, &str)],
    ) -> Self {
        let home = tempfile::tempdir().expect("temp real HOME");
        let ah_home = tempfile::tempdir().expect("temp AH_HOME");
        let work = tempfile::tempdir().expect("temp working directory");
        let guards = vec![
            EnvVarGuard::set_path("_AH_TEST_HOME", home.path()),
            EnvVarGuard::set_path("HOME", home.path()),
            EnvVarGuard::set_path("AH_HOME", ah_home.path()),
            EnvVarGuard::remove("CODEX_HOME"),
            EnvVarGuard::remove("GROK_HOME"),
            EnvVarGuard::remove("AH_CLAUDE_CREDENTIALS_JSON_FILE"),
            EnvVarGuard::remove(CREDENTIALS_STORAGE_OVERRIDE_ENV),
            EnvVarGuard::remove("OPENAI_BASE_URL"),
            EnvVarGuard::remove("OPENAI_API_BASE"),
            EnvVarGuard::remove("CODEX_API_BASE"),
            EnvVarGuard::remove("ANTHROPIC_BASE_URL"),
            EnvVarGuard::remove("XDG_DATA_HOME"),
            EnvVarGuard::remove("XDG_CONFIG_HOME"),
            EnvVarGuard::remove("XDG_STATE_HOME"),
            EnvVarGuard::remove("OPENCODE_AUTH_CONTENT"),
            EnvVarGuard::remove("AMP_API_KEY"),
        ];
        // The agents' own logins in the caller's HOME.
        for (relative, contents) in [
            (
                ".claude/.credentials.json",
                r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-hl5-host-login","refreshToken":"sk-ant-ort01-hl5-host","expiresAt":4102444800000,"scopes":["user:inference"]}}"#,
            ),
            (".claude.json", r#"{"hasCompletedOnboarding":true}"#),
            (
                ".codex/auth.json",
                r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"access_token":"hl5-host-codex-login","id_token":"i","refresh_token":"r","account_id":"hl5-host"}}"#,
            ),
            (".codex/config.toml", "model = \"hl5-host-model\"\n"),
            (
                ".grok/auth.json",
                r#"{"api_key":"xai-hl5-host-login","credential_source":"XAI_API_KEY"}"#,
            ),
        ]
        .into_iter()
        .chain(host_files.iter().copied())
        {
            let path = home.path().join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create host dir");
            std::fs::write(&path, contents).expect("write host login");
        }
        // The stored accounts, written after the host files so the registry
        // copy is never the older one.
        let config = ah_credentials::CredentialsConfig::default();
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        for (name, agent, credentials) in accounts {
            let account = ah_credentials::Account::new(name.to_string(), agent);
            ah_credentials::storage::write_account_credentials(
                &config,
                &account,
                &credentials,
                None,
                None,
            )
            .await
            .expect("write stored account credentials");
            registry.add_account(account).await.expect("register stored account");
        }
        registry.save().await.expect("save the account registry");
        Self {
            home,
            ah_home,
            work,
            _guards: guards,
        }
    }

    /// Every file under the agents' native paths in the temporary HOME, with
    /// its bytes; directories are listed too, so a created one shows.
    fn host_agent_state(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(path: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            let Ok(metadata) = std::fs::symlink_metadata(path) else {
                return;
            };
            if metadata.is_dir() {
                out.insert(path.to_path_buf(), None);
                for entry in std::fs::read_dir(path).expect("read dir").flatten() {
                    walk(&entry.path(), out);
                }
            } else {
                out.insert(
                    path.to_path_buf(),
                    Some(std::fs::read(path).expect("read file")),
                );
            }
        }
        let mut state = BTreeMap::new();
        for native in [
            ".claude",
            ".claude.json",
            ".codex",
            ".grok",
            ".config",
            ".local",
            ".gemini",
        ] {
            walk(&self.home.path().join(native), &mut state);
        }
        // The one thing a host-home non-interactive launch may put in the
        // real home: its transient stdin prompt file under
        // `<agent dir>/agent-harbor-prompts`, which the launch's wrapper
        // deletes (`write_prompt_stdin_file` in `ah_agents::claude` and
        // `ah_agents::codex`). It is no credential.
        let prompts = [".claude", ".codex"]
            .map(|dir| self.home.path().join(dir).join("agent-harbor-prompts"));
        state.retain(|path, _| !prompts.iter().any(|prompts| path.starts_with(prompts)));
        state
    }

    fn projection_root(&self) -> PathBuf {
        self.ah_home.path().join(host_home_projection::HOST_HOME_PROJECTIONS_DIR)
    }

    /// The projection homes under the temporary `AH_HOME`.
    fn projection_homes(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.projection_root())
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Run the real resolution, `build_agent_config` and the agent's adapter
    /// for `ah <agent> --home-isolation host [--account <account>]`.
    async fn launch(
        &self,
        agent: AgentSoftware,
        account: Option<&str>,
    ) -> (AgentLaunchConfig, tokio::process::Command) {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }
        let mut argv = vec![
            "cmd".to_string(),
            "--agent".to_string(),
            agent.cli_arg().to_string(),
            "--home-isolation".to_string(),
            "host".to_string(),
            "--working-copy".to_string(),
            "in-place".to_string(),
            "--cwd".to_string(),
            self.work.path().to_string_lossy().into_owned(),
            "--prompt".to_string(),
            "hello".to_string(),
            "--non-interactive".to_string(),
        ];
        if let Some(account) = account {
            argv.extend(["--account".to_string(), account.to_string()]);
        }
        let wrapper = Wrapper::parse_from(argv);
        let resolved = wrapper.args.resolve_credentials(None).await.expect("credentials resolve");
        let config = wrapper
            .args
            .build_agent_config(agent, &resolved)
            .await
            .unwrap_or_else(|error| panic!("{agent:?} {account:?}: config builds: {error:#}"));
        let executor = ah_agents::agent_by_name(agent.cli_arg()).expect("adapter");
        let cmd = executor
            .prepare_launch(config.clone())
            .await
            .unwrap_or_else(|error| panic!("{agent:?} {account:?}: launch prepares: {error}"));
        (config, cmd)
    }
}

/// What the agent process would see for `name`: the command's own setting
/// (`None` when it removes the variable), else the inherited value. Blank
/// counts as unset, as it does for the agent CLIs.
fn hl5_effective_env(cmd: &tokio::process::Command, name: &str) -> Option<String> {
    let value = match cmd.as_std().get_envs().find(|(key, _)| *key == OsStr::new(name)) {
        Some((_, value)) => value.map(|value| value.to_string_lossy().into_owned()),
        None => std::env::var(name).ok(),
    };
    value.filter(|value| !value.trim().is_empty())
}

/// The paths created, removed or rewritten between two
/// [`Hl5Fixture::host_agent_state`] snapshots.
fn hl5_changed_paths(
    before: &BTreeMap<PathBuf, Option<Vec<u8>>>,
    after: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> Vec<PathBuf> {
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(unix)]
fn hl5_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

/// HL5: a host-home `--account` launch of claude, codex and grok projects
/// the account into an AH-owned projection home and the agent's environment,
/// and leaves the temporary HOME's native credential paths byte-identical.
///
/// Before HL5 the launch refused (`--home-isolation host cannot use stored
/// credential account`), which fails every case at `build_agent_config`.
#[tokio::test]
#[serial_test::serial(env)]
async fn host_home_account_projection_never_writes_real_home() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("hl5-host-home-account-projection");
    let fixture = Hl5Fixture::new().await;
    let before = fixture.host_agent_state();

    for case in HL5_CASES {
        let (config, cmd) = fixture.launch(case.agent, Some(case.account)).await;
        let context = format!("{:?} account {}", case.agent, case.account);
        assert_eq!(
            config.home_dir,
            fixture.home.path(),
            "{context}: the agent keeps the caller's HOME"
        );

        let homes = fixture.projection_homes();
        assert_eq!(homes.len(), 1, "{context}: one projection home: {homes:?}");
        let projection = &homes[0];
        let credential = projection.join(AgentStartArgs::agent_home_credential_relative_path(
            case.agent,
        ));
        assert!(credential.is_file(), "{context}: projected credential file");

        if let Some((name, value)) = case.env_carrier {
            assert_eq!(
                hl5_effective_env(&cmd, name).as_deref(),
                Some(value),
                "{context}: the account reaches the agent through {name}"
            );
        }
        if let Some(name) = case.dir_carrier {
            let dir = hl5_effective_env(&cmd, name)
                .map(PathBuf::from)
                .unwrap_or_else(|| panic!("{context}: {name} names the projection"));
            assert_eq!(
                dir,
                credential.parent().expect("agent dir"),
                "{context}: {name} is the projection home's agent directory"
            );
            if case.agent == AgentSoftware::Codex {
                // Decision Q109: the account's `auth.json` is the projection's
                // own file, and every other entry links the caller's entry of
                // the same name (`config.toml` here, and whatever else an
                // earlier launch left in the caller's `~/.codex`). Off Unix
                // nothing is linked (`link_host_codex_config`).
                assert!(
                    !std::fs::symlink_metadata(dir.join("auth.json"))
                        .expect("projected auth.json")
                        .is_symlink(),
                    "{context}: the projected login is never a link"
                );
                let caller_codex = fixture.home.path().join(".codex");
                let mut linked = Vec::new();
                for entry in std::fs::read_dir(&dir).expect("read CODEX_HOME").flatten() {
                    let name = entry.file_name();
                    if name == "auth.json" {
                        continue;
                    }
                    assert_eq!(
                        std::fs::read_link(entry.path()).ok(),
                        Some(caller_codex.join(&name)),
                        "{context}: {} links the caller's",
                        entry.path().display()
                    );
                    linked.push(name);
                }
                assert_eq!(
                    linked.contains(&std::ffi::OsString::from("config.toml")),
                    cfg!(unix),
                    "{context}: the caller's config.toml is linked: {linked:?}"
                );
            }
        }
        if case.agent == AgentSoftware::Codex {
            let projected: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&credential).expect("read projection"))
                    .expect("projected JSON");
            let stored = hl5_accounts()
                .into_iter()
                .find(|(name, _, _)| *name == case.account)
                .map(|(_, _, credentials)| credentials)
                .expect("stored credentials");
            assert_eq!(projected, stored, "{context}: auth.json is the account's");
        }
        #[cfg(unix)]
        {
            for dir in [
                fixture.projection_root(),
                projection.clone(),
                credential.parent().expect("agent dir").to_path_buf(),
            ] {
                assert_eq!(
                    hl5_mode(&dir),
                    0o700,
                    "{context}: {} is 0700",
                    dir.display()
                );
            }
            assert_eq!(
                hl5_mode(&credential),
                0o600,
                "{context}: credential is 0600"
            );
        }

        let changed = hl5_changed_paths(&before, &fixture.host_agent_state());
        assert!(
            changed.is_empty(),
            "{context}: the caller's native agent paths changed during the launch: {changed:?}"
        );

        // The session ends: the projection home goes.
        AgentStartArgs::release_host_home_projections_of_this_process().await;
        assert!(
            fixture.projection_homes().is_empty(),
            "{context}: the projection home is removed when the session ends"
        );
        let changed = hl5_changed_paths(&before, &fixture.host_agent_state());
        assert!(changed.is_empty(), "{context}: after release: {changed:?}");
    }
}

/// HL6: what the agy, opencode and amp accounts of
/// `host_home_account_projection_covers_agy_opencode_amp` hold.
const HL6_OPENCODE_ANTHROPIC_KEY: &str = "sk-ant-api03-hl6-account-opencode-marker";
const HL6_OPENCODE_OPENAI_KEY: &str = "sk-hl6-account-opencode-openai-marker";
const HL6_AMP_KEY: &str = "sgamp_user_hl6-account-amp-marker";

fn hl6_accounts() -> Vec<(&'static str, AgentSoftware, serde_json::Value)> {
    vec![
        (
            // OpenCode's own `auth.json` shape.
            "hl6-opencode-native",
            AgentSoftware::Opencode,
            serde_json::json!({"anthropic": {"type": "api", "key": HL6_OPENCODE_ANTHROPIC_KEY}}),
        ),
        (
            // A provider key in the shape Agent Harbor's store also accepts.
            "hl6-opencode-key",
            AgentSoftware::Opencode,
            serde_json::json!({"OPENAI_API_KEY": HL6_OPENCODE_OPENAI_KEY}),
        ),
        (
            "hl6-opencode-oauth",
            AgentSoftware::Opencode,
            serde_json::json!({"anthropic": {
                "type": "oauth",
                "refresh": "hl6-account-opencode-refresh",
                "access": "hl6-account-opencode-access",
                "expires": 4_102_444_800_000_u64
            }}),
        ),
        (
            "hl6-amp",
            AgentSoftware::Amp,
            serde_json::json!({"apiKey@https://ampcode.com/": HL6_AMP_KEY}),
        ),
        (
            "hl6-amp-other",
            AgentSoftware::Amp,
            serde_json::json!({"AMP_API_KEY": "sgamp_user_hl6-other-account"}),
        ),
        (
            // agy's own `StoredToken` shape, as `ah credentials import agy`
            // stores it.
            "hl6-agy",
            AgentSoftware::AntiGravity,
            serde_json::json!({
                "auth_method": "consumer",
                "token": {
                    "access_token": "ya29.hl6-account-agy-marker",
                    "refresh_token": "1//hl6-account-agy-refresh",
                    "token_type": "Bearer",
                    "expiry": "2100-01-01T00:00:00Z"
                }
            }),
        ),
    ]
}

/// The agents' own (fake) logins in the HL6 fixture's HOME.
const HL6_HOST_FILES: &[(&str, &str)] = &[
    (
        ".local/share/opencode/auth.json",
        r#"{"openai":{"type":"api","key":"sk-hl6-host-login"}}"#,
    ),
    (
        ".local/share/amp/secrets.json",
        r#"{"apiKey@https://ampcode.com/":"sgamp_user_hl6-host-login"}"#,
    ),
    (
        ".gemini/antigravity-cli/antigravity-oauth-token",
        r#"{"auth_method":"consumer","token":{"access_token":"ya29.hl6-host-login","refresh_token":"r","token_type":"Bearer","expiry":"2100-01-01T00:00:00Z"}}"#,
    ),
    // agy state of the caller's, which the projection links.
    (
        ".gemini/antigravity-cli/installation_id",
        "hl12-host-install",
    ),
    (".gemini/config/projects/default.json", "{}"),
];

/// HL6: a host-home `--account` launch of opencode or amp carries the
/// account through a carrier the agent reads, agy runs with a mirrored HOME
/// (HL12, [`hl12_agy_host_home_projection`]), and an OpenCode OAuth login
/// (which OpenCode refreshes by rewriting `auth.json` under the real HOME) is
/// refused with the typed error naming the agent and the reason.
/// The temporary HOME's native paths stay byte-identical throughout.
///
/// - opencode: `OPENCODE_AUTH_CONTENT` holds the account as OpenCode's
///   `auth.json` content (OpenCode 1.19 `Auth.all` reads it instead of the
///   file), from a native-shaped and from a provider-key account; the key
///   variable of the account's provider is blanked against an exported one;
///   no model is named: OpenCode chooses from the account's provider itself.
/// - amp: `AMP_API_KEY` is the account's token, over an exported one.
/// - The same accounts in an isolated launch land where the agent reads them
///   in the managed home: OpenCode's `.local/share/opencode/auth.json` (its
///   `XDG_DATA_HOME`), and `AMP_API_KEY`; never `.credentials/<agent>.json`.
///
/// Before HL6 every host-home case was refused ("no credential carrier"),
/// and the isolated launch wrote `.credentials/opencode.json`, which
/// OpenCode never reads.
#[tokio::test]
#[serial_test::serial(env)]
async fn host_home_account_projection_covers_agy_opencode_amp() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("hl6-host-home-account-projection");
    let fixture = Hl5Fixture::with_accounts(hl6_accounts(), HL6_HOST_FILES).await;
    let _ambient = [
        EnvVarGuard::set("ANTHROPIC_API_KEY", HL5_AMBIENT),
        EnvVarGuard::set("OPENAI_API_KEY", HL5_AMBIENT),
        EnvVarGuard::set("AMP_API_KEY", HL5_AMBIENT),
        EnvVarGuard::remove("OPENCODE_CONFIG_CONTENT"),
        EnvVarGuard::remove("OPENCODE_MODEL"),
        EnvVarGuard::remove("OPENCODE_CONFIG"),
    ];
    let before = fixture.host_agent_state();

    // opencode and amp: projected through their carriers.
    for (account, provider, key) in [
        (
            "hl6-opencode-native",
            "anthropic",
            HL6_OPENCODE_ANTHROPIC_KEY,
        ),
        ("hl6-opencode-key", "openai", HL6_OPENCODE_OPENAI_KEY),
    ] {
        let (config, cmd) = fixture.launch(AgentSoftware::Opencode, Some(account)).await;
        let context = format!("opencode account {account}");
        assert_eq!(
            config.home_dir,
            fixture.home.path(),
            "{context}: caller's HOME"
        );
        let content: serde_json::Value = serde_json::from_str(
            &hl5_effective_env(&cmd, "OPENCODE_AUTH_CONTENT")
                .unwrap_or_else(|| panic!("{context}: OPENCODE_AUTH_CONTENT is set")),
        )
        .expect("OPENCODE_AUTH_CONTENT is JSON");
        assert_eq!(
            content,
            serde_json::json!({provider: {"type": "api", "key": key}}),
            "{context}: the account, as OpenCode's auth.json content"
        );
        let provider_var = ah_agents::opencode::provider_env_keys(provider)[0];
        assert_eq!(
            hl5_effective_env(&cmd, provider_var),
            None,
            "{context}: the exported {provider_var} is blanked beside the account"
        );
        assert_eq!(
            config.model, None,
            "{context}: Agent Harbor names no model for an account launch; OpenCode \
             chooses from the account's provider itself (specs/Model-Selection.md)"
        );
        let homes = fixture.projection_homes();
        assert_eq!(homes.len(), 1, "{context}: one projection home: {homes:?}");
        #[cfg(unix)]
        {
            let credential = homes[0].join(AgentStartArgs::agent_home_credential_relative_path(
                AgentSoftware::Opencode,
            ));
            assert_eq!(
                hl5_mode(&credential),
                0o600,
                "{context}: credential is 0600"
            );
            assert_eq!(hl5_mode(&homes[0]), 0o700, "{context}: projection is 0700");
        }
        assert!(
            hl5_changed_paths(&before, &fixture.host_agent_state()).is_empty(),
            "{context}: the caller's native agent paths changed"
        );
        AgentStartArgs::release_host_home_projections_of_this_process().await;
        assert!(fixture.projection_homes().is_empty(), "{context}: released");
    }
    {
        let (config, cmd) = fixture.launch(AgentSoftware::Amp, Some("hl6-amp")).await;
        assert_eq!(config.home_dir, fixture.home.path(), "amp: caller's HOME");
        assert_eq!(
            hl5_effective_env(&cmd, "AMP_API_KEY").as_deref(),
            Some(HL6_AMP_KEY),
            "amp: AMP_API_KEY is the account's token, not the exported one"
        );
        assert!(
            hl5_changed_paths(&before, &fixture.host_agent_state()).is_empty(),
            "amp: the caller's native agent paths changed"
        );
        AgentStartArgs::release_host_home_projections_of_this_process().await;
    }

    #[cfg(unix)]
    hl12_agy_host_home_projection(&fixture, &before).await;
    // agy's session state now lives in the caller's HOME, as it would after
    // any host-home agy launch.
    let before = fixture.host_agent_state();

    // An OpenCode OAuth login: the typed refusal, before anything is written.
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    for (agent, account, reason) in [(
        AgentSoftware::Opencode,
        "hl6-opencode-oauth",
        "OpenCode OAuth login",
    )] {
        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            agent.cli_arg(),
            "--home-isolation",
            "host",
            "--cwd",
            fixture.work.path().to_str().expect("utf-8"),
            "--prompt",
            "hello",
            "--non-interactive",
            "--account",
            account,
        ]);
        let resolved = wrapper.args.resolve_credentials(None).await.expect("credentials resolve");
        let error = wrapper
            .args
            .build_agent_config(agent, &resolved)
            .await
            .expect_err("the projection is refused");
        let refusal = error
            .downcast_ref::<host_home_projection::HostHomeProjectionRefusal>()
            .unwrap_or_else(|| panic!("{agent:?}: a typed refusal, got {error:#}"));
        assert_eq!(refusal.agent, agent);
        let message = error.to_string();
        assert!(
            message.contains(agent.display_name()) && message.contains(account),
            "{agent:?}: the refusal names the agent and the account: {message}"
        );
        assert!(message.contains(reason), "{agent:?}: the reason: {message}");
        assert!(
            fixture.projection_homes().is_empty(),
            "{agent:?}: nothing projected"
        );
        assert!(
            hl5_changed_paths(&before, &fixture.host_agent_state()).is_empty(),
            "{agent:?}: the caller's native agent paths changed"
        );
    }

    // The same accounts in an isolated launch.
    for (agent, account) in [
        (AgentSoftware::Opencode, "hl6-opencode-key"),
        (AgentSoftware::Amp, "hl6-amp"),
    ] {
        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            agent.cli_arg(),
            "--home-isolation",
            "isolated",
            "--working-copy",
            "in-place",
            "--cwd",
            fixture.work.path().to_str().expect("utf-8"),
            "--prompt",
            "hello",
            "--non-interactive",
            "--account",
            account,
        ]);
        let resolved = wrapper.args.resolve_credentials(None).await.expect("credentials resolve");
        let config = wrapper
            .args
            .build_agent_config(agent, &resolved)
            .await
            .unwrap_or_else(|error| panic!("{agent:?}: isolated config builds: {error:#}"));
        let managed = config.home_dir.clone();
        assert_ne!(managed, fixture.home.path(), "{agent:?}: a managed home");
        assert!(
            !managed.join(format!(".credentials/{}.json", agent.cli_arg())).exists(),
            "{agent:?}: nothing goes to the unread .credentials/<agent>.json"
        );
        let cmd = ah_agents::agent_by_name(agent.cli_arg())
            .expect("adapter")
            .prepare_launch(config)
            .await
            .unwrap_or_else(|error| panic!("{agent:?}: launch prepares: {error}"));
        match agent {
            AgentSoftware::Opencode => {
                let auth: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(managed.join(".local/share/opencode/auth.json"))
                        .expect("the managed home's OpenCode auth.json"),
                )
                .expect("auth.json is JSON");
                assert_eq!(
                    auth,
                    serde_json::json!({"openai": {"type": "api", "key": HL6_OPENCODE_OPENAI_KEY}}),
                    "opencode: the managed home's auth.json is the account's"
                );
                assert_eq!(
                    hl5_effective_env(&cmd, "XDG_DATA_HOME").map(PathBuf::from),
                    Some(managed.join(".local/share")),
                    "opencode reads the managed home's data directory"
                );
                assert_eq!(
                    hl5_effective_env(&cmd, "OPENCODE_AUTH_CONTENT"),
                    None,
                    "opencode: nothing overrides the managed auth.json"
                );
            }
            _ => assert_eq!(
                hl5_effective_env(&cmd, "AMP_API_KEY").as_deref(),
                Some(HL6_AMP_KEY),
                "amp: AMP_API_KEY is the account's token in an isolated launch too"
            ),
        }
    }
    assert!(
        hl5_changed_paths(&before, &fixture.host_agent_state()).is_empty(),
        "the caller's native agent paths changed"
    );
}

/// HL12: a host-home `--account` launch of agy (refused before HL12) runs agy
/// with a HOME of its own that mirrors the caller's: the caller's entries are
/// links, `.gemini` holds the account's two token files (0600) and fresh
/// keyring markers, and the caller's own agy login is not linked, read or
/// written. When the launch is released, a token agy rotated is re-imported
/// into the account, the state agy created is moved into the caller's HOME,
/// the caller's login is byte-identical and the projection is gone.
#[cfg(unix)]
async fn hl12_agy_host_home_projection(
    fixture: &Hl5Fixture,
    before: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) {
    let host = fixture.home.path();
    let host_login = host.join(".gemini/antigravity-cli/antigravity-oauth-token");
    let host_login_before = std::fs::read(&host_login).expect("the caller's agy login");
    let (config, cmd) = fixture.launch(AgentSoftware::AntiGravity, Some("hl6-agy")).await;
    assert_eq!(
        config.home_dir, host,
        "agy: the launch's home is the caller's"
    );
    let homes = fixture.projection_homes();
    assert_eq!(homes.len(), 1, "agy: one projection home: {homes:?}");
    let projection = &homes[0];
    let agy_home = projection.join("home");
    assert_eq!(
        hl5_effective_env(&cmd, "HOME").map(PathBuf::from),
        Some(agy_home.clone()),
        "agy runs with the projection's mirror of the caller's HOME"
    );
    assert_eq!(
        hl5_effective_env(&cmd, "GEMINI_DIR").map(PathBuf::from),
        Some(agy_home.join(".gemini")),
        "agy's GEMINI_DIR is its HOME's"
    );
    assert_eq!(
        std::fs::read_link(agy_home.join(".gemini")).ok(),
        Some(PathBuf::from("../.gemini")),
        "agy's .gemini is the projection's"
    );
    for (entry, target) in [
        (agy_home.join(".claude"), host.join(".claude")),
        (agy_home.join(".local"), host.join(".local")),
        (
            projection.join(".gemini/config"),
            host.join(".gemini/config"),
        ),
        (
            projection.join(".gemini/antigravity-cli/installation_id"),
            host.join(".gemini/antigravity-cli/installation_id"),
        ),
    ] {
        assert_eq!(
            std::fs::read_link(&entry).ok(),
            Some(target),
            "agy: {} links the caller's entry",
            entry.display()
        );
    }
    for login in [
        agy_home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        agy_home.join(".gemini/jetski-standalone-oauth-token"),
        // The data roots `agy --app_data_dir` names routinely (HL13).
        agy_home.join(".gemini/antigravity/antigravity-oauth-token"),
        agy_home.join(".gemini/antigravity-ide/antigravity-oauth-token"),
    ] {
        let metadata = std::fs::symlink_metadata(&login).expect("a projected token file");
        assert!(
            metadata.is_file(),
            "{} is the projection's own file",
            login.display()
        );
        assert_eq!(hl5_mode(&login), 0o600, "{} is 0600", login.display());
        let token: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&login).expect("read")).expect("json");
        assert_eq!(
            token["token"]["access_token"],
            "ya29.hl6-account-agy-marker",
            "{} holds the account's login",
            login.display()
        );
    }
    for marker in ah_agents::antigravity::projected_keyring_unavailable_marker_paths(&agy_home) {
        let age = std::fs::metadata(&marker)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .unwrap_or_else(|| panic!("{} exists", marker.display()));
        assert!(
            age < ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_TTL,
            "{} is fresh: agy stays off the OS keyring",
            marker.display()
        );
    }
    assert_eq!(hl5_mode(projection), 0o700, "agy: projection is 0700");
    assert_eq!(hl5_mode(&agy_home), 0o700, "agy: its HOME is 0700");
    assert!(
        hl5_changed_paths(before, &fixture.host_agent_state()).is_empty(),
        "agy: the caller's native agent paths changed while the projection is in use"
    );

    // agy rotates its token and writes conversation state, through its HOME.
    let rotated = serde_json::json!({
        "auth_method": "consumer",
        "token": {
            "access_token": "ya29.hl12-rotated-agy-marker",
            "refresh_token": "1//hl6-account-agy-refresh",
            "token_type": "Bearer",
            "expiry": "2101-01-01T00:00:00Z"
        }
    });
    std::fs::write(
        agy_home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        rotated.to_string(),
    )
    .expect("rotate the projected token");
    std::fs::create_dir_all(agy_home.join(".gemini/antigravity-cli/conversations"))
        .expect("agy state dir");
    std::fs::write(
        agy_home.join(".gemini/antigravity-cli/conversations/hl12.pb"),
        "hl12-conversation",
    )
    .expect("agy state");
    AgentStartArgs::release_host_home_projections_of_this_process().await;

    assert!(fixture.projection_homes().is_empty(), "agy: released");
    assert_eq!(
        std::fs::read(&host_login).expect("the caller's agy login"),
        host_login_before,
        "agy: the caller's own login is byte-identical"
    );
    assert_eq!(
        std::fs::read_to_string(host.join(".gemini/antigravity-cli/conversations/hl12.pb")).ok(),
        Some("hl12-conversation".to_string()),
        "agy: the state agy wrote is moved into the caller's HOME"
    );
    assert!(
        std::fs::read_to_string(host.join(".gemini/antigravity-cli/installation_id"))
            .is_ok_and(|id| id == "hl12-host-install"),
        "agy: the caller's linked state is untouched"
    );
    for cache in [".gemini/cache", ".gemini/antigravity-cli/cache"] {
        assert!(
            !host
                .join(cache)
                .join(ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_NAME)
                .exists(),
            "agy: no keyring marker reaches the caller's {cache}"
        );
    }
    let config = ah_credentials::CredentialsConfig::default();
    let account = ah_credentials::Account::new("hl6-agy".to_string(), AgentSoftware::AntiGravity);
    let stored = ah_credentials::storage::read_account_credentials(&config, &account, None)
        .await
        .expect("read the agy account");
    assert_eq!(
        stored, rotated,
        "agy: the token agy rotated is re-imported into the account"
    );
}

/// HL5: an ambient credential in the caller's environment, in every spelling
/// each agent accepts, does not displace the selected account.
#[tokio::test]
#[serial_test::serial(env)]
async fn host_home_projected_credential_wins_over_ambient_env() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("hl5-projected-credential-wins");
    let fixture = Hl5Fixture::new().await;
    const AMBIENT: [&str; 8] = [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY_FILE",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "XAI_API_KEY",
        "GROK_CODE_XAI_API_KEY",
    ];
    let _ambient: Vec<EnvVarGuard> =
        AMBIENT.iter().map(|name| EnvVarGuard::set(name, HL5_AMBIENT)).collect();

    for case in HL5_CASES {
        let (_config, cmd) = fixture.launch(case.agent, Some(case.account)).await;
        let context = format!("{:?} account {}", case.agent, case.account);
        if let Some((name, value)) = case.env_carrier {
            assert_eq!(
                hl5_effective_env(&cmd, name).as_deref(),
                Some(value),
                "{context}: {name} carries the selected account, not the ambient value"
            );
        }
        let competing: &[&str] = match case.agent {
            AgentSoftware::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_API_KEY_FILE",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ],
            AgentSoftware::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_API_KEY_FILE"],
            AgentSoftware::Grok => &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"],
            _ => &[],
        };
        for name in competing {
            let effective = hl5_effective_env(&cmd, name);
            match case.env_carrier {
                Some((carrier, value)) if carrier == *name => {
                    assert_eq!(effective.as_deref(), Some(value), "{context}: {name}")
                }
                _ => assert!(
                    effective.as_deref() != Some(HL5_AMBIENT)
                        && effective.as_deref().is_none_or(|value| {
                            value == HL5_CODEX_API_KEY && case.account == "hl5-codex-key"
                        }),
                    "{context}: the ambient {name} must not reach the agent beside the \
                     selected account (got {effective:?})"
                ),
            }
        }
        AgentStartArgs::release_host_home_projections_of_this_process().await;
    }
}

/// HL5: a refresh the agent writes into its projection is re-imported into
/// the registry when the session ends, as for an AH-managed home; a second
/// live launch of the same account keeps the shared projection home; and a
/// home whose launcher died is re-imported and removed by the next
/// host-home launch.
#[tokio::test]
#[serial_test::serial(env)]
async fn host_home_projection_reimports_refreshes_and_reclaims_abandoned_homes() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("hl5-projection-reimport");
    let fixture = Hl5Fixture::new().await;
    let config = ah_credentials::CredentialsConfig::default();
    let account =
        ah_credentials::Account::new("hl5-codex-chatgpt".to_string(), AgentSoftware::Codex);
    let refreshed = |marker: &str| {
        serde_json::json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "access_token": marker,
                "id_token": "hl5-account-codex-id",
                "refresh_token": format!("{marker}-refresh"),
                "account_id": "hl5-account"
            },
            "last_refresh": "2026-10-20T00:00:00Z"
        })
    };
    let stored = || async {
        ah_credentials::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("read registry")
    };

    // 1. The session ends after the agent refreshed: re-imported, removed.
    let (_config, cmd) = fixture.launch(AgentSoftware::Codex, Some(account.name.as_str())).await;
    let codex_home = PathBuf::from(hl5_effective_env(&cmd, "CODEX_HOME").expect("CODEX_HOME"));
    std::fs::write(
        codex_home.join("auth.json"),
        refreshed("hl5-refreshed-at-session-end").to_string(),
    )
    .expect("agent refresh");
    AgentStartArgs::release_host_home_projections_of_this_process().await;
    assert_eq!(stored().await, refreshed("hl5-refreshed-at-session-end"));
    assert!(fixture.projection_homes().is_empty());

    // 2. Another live launch shares the home: releasing this one re-imports
    // but keeps it; once that launcher is gone, the next host-home launch
    // reclaims it.
    let (_config, cmd) = fixture.launch(AgentSoftware::Codex, Some(account.name.as_str())).await;
    let codex_home = PathBuf::from(hl5_effective_env(&cmd, "CODEX_HOME").expect("CODEX_HOME"));
    let home = codex_home.parent().expect("projection home").to_path_buf();
    let mut other = std::process::Command::new("sleep").arg("30").spawn().expect("other launcher");
    std::fs::write(
        home.join(".agent-harbor/sessions").join(other.id().to_string()),
        "",
    )
    .expect("register the other launcher");
    let refreshed_while_shared = refreshed("hl5-refreshed-while-shared");
    let mut later = refreshed_while_shared.clone();
    later["last_refresh"] = serde_json::json!("2026-10-20T01:00:00Z");
    std::fs::write(codex_home.join("auth.json"), later.to_string()).expect("agent refresh");
    AgentStartArgs::release_host_home_projections_of_this_process().await;
    assert_eq!(stored().await, later, "re-imported although the home stays");
    assert!(home.is_dir(), "a live launch still uses the shared home");
    other.kill().expect("stop the other launcher");
    other.wait().expect("reap the other launcher");
    let mut abandoned = refreshed("hl5-refreshed-before-the-launcher-died");
    abandoned["last_refresh"] = serde_json::json!("2026-10-20T02:00:00Z");
    std::fs::write(codex_home.join("auth.json"), abandoned.to_string()).expect("agent refresh");
    AgentStartArgs::reclaim_abandoned_host_home_projections().await;
    assert_eq!(
        stored().await,
        abandoned,
        "an abandoned home's refresh is re-imported"
    );
    assert!(!home.exists(), "an abandoned home is removed");
}

/// The ACP client selects an account like every other mode (`specs/ACP.md`
/// § "Credentials", approved 2026-11-12 by Zahary Karadjov). `--agent acp`
/// bridged to Claude's adapter chooses among Claude's stored accounts without
/// a prompt (host HOME) or as `ah claude` does (isolated HOME), stays the ACP
/// client, and its bridged adapter gets the account's access token in
/// `ANTHROPIC_AUTH_TOKEN`: the caller's exported key and every other spelling
/// are blanked, the projected credential file is not named, and the refresh
/// token is nowhere in the environment. A bridged command that names no agent
/// Agent Harbor knows keeps its own login.
///
/// Fixtures, not mocks: the registry, the projection and the launch
/// configuration are the real ones, in a temporary HOME and `AH_HOME`; the
/// one stored account is invented and its token never expires, so nothing is
/// refreshed over the network.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_acp_client_selects_an_account_of_its_bridged_agent() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let _log = create_test_log("acp-client-bridged-account");
    let accounts = hl5_accounts()
        .into_iter()
        .filter(|(name, _, _)| *name == "hl5-claude-oauth")
        .collect();
    let fixture = Hl5Fixture::with_accounts(accounts, &[]).await;
    let _ambient = EnvVarGuard::set("ANTHROPIC_API_KEY", HL5_AMBIENT);
    let _bridge = EnvVarGuard::remove("AH_ACP_AGENT_CMD");
    let parse = |bridged: &str, isolation: &str| {
        Wrapper::parse_from([
            "cmd",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            bridged,
            "--home-isolation",
            isolation,
            "--working-copy",
            "in-place",
            "--cwd",
            fixture.work.path().to_str().expect("utf-8 cwd"),
            "--prompt",
            "hello",
        ])
    };

    for isolation in ["host", "isolated"] {
        let wrapper = parse("/opt/adapters/claude-agent-acp", isolation);
        assert_eq!(wrapper.args.credential_agent(), AgentSoftware::Claude);
        let resolved =
            wrapper.args.resolve_credentials(None).await.unwrap_or_else(|error| {
                panic!("{isolation}: resolves without a prompt: {error:#}")
            });
        let ResolvedCredentials::Account(chosen) = &resolved else {
            panic!("{isolation}: the ACP client chooses its bridged agent's stored account");
        };
        assert_eq!(chosen.name, "hl5-claude-oauth", "{isolation}");
        let (config, projected) = wrapper
            .args
            .build_agent_config_projecting(AgentSoftware::Acp, &resolved)
            .await
            .unwrap_or_else(|error| panic!("{isolation}: the account is projected: {error:#}"));
        assert_eq!(
            projected.as_deref(),
            Some("hl5-claude-oauth"),
            "{isolation}"
        );
        let config = wrapper
            .args
            .hand_selected_account_to_bridged_adapter(config)
            .await
            .unwrap_or_else(|error| panic!("{isolation}: the adapter gets the account: {error:#}"));
        let env: HashMap<&str, &str> = config
            .env_vars
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            env.get("ANTHROPIC_AUTH_TOKEN"),
            Some(&HL5_CLAUDE_OAUTH_TOKEN),
            "{isolation}: the bridged adapter carries the selected account's token: {env:?}"
        );
        for blanked in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_API_KEY_FILE",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert_eq!(
                env.get(blanked),
                Some(&""),
                "{isolation}: {blanked} is blanked so the caller's cannot displace the account"
            );
        }
        assert!(
            !env.contains_key("AH_CLAUDE_CREDENTIALS_JSON_FILE"),
            "{isolation}: the adapter is not pointed at a credential file it does not read"
        );
        assert!(
            config.env_vars.iter().all(|(_, value)| !value.contains("hl5-account-refresh")),
            "{isolation}: the refresh token never reaches the adapter"
        );
        AgentStartArgs::release_host_home_projections_of_this_process().await;
    }

    // A bridged command that names no agent: nothing to choose among, and the
    // bridged agent keeps its own login, as before.
    let wrapper = parse("/opt/adapters/mystery-acp", "host");
    assert_eq!(wrapper.args.credential_agent(), AgentSoftware::Acp);
    let resolved = wrapper.args.resolve_credentials(None).await.expect("resolves");
    assert!(
        matches!(resolved, ResolvedCredentials::EnvironmentFallback),
        "an unknown bridged agent keeps its own login"
    );
    drop(fixture);
}

/// HL5 (operator decision): a host-home launch without `--account` that has
/// active stored accounts for the agent picks one by the Multi-Account
/// Selection Policy without prompting (even when interactive), projects it
/// like an explicit `--account`, and a continuation's re-bound account (its
/// session affinity) wins over the policy's choice.
#[tokio::test]
#[serial_test::serial(env)]
async fn host_home_launch_without_account_auto_selects_and_honours_the_rebound_account() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let _log = create_test_log("hl5-host-home-auto-selection");
    let fixture = Hl5Fixture::new().await;
    let parse = || {
        Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--home-isolation",
            "host",
            "--working-copy",
            "in-place",
            "--cwd",
            fixture.work.path().to_str().expect("utf-8 cwd"),
            "--prompt",
            "hello",
        ])
    };

    // Interactive (no --non-interactive) and two active Claude accounts: the
    // picker would have run here; the policy chooses instead.
    let wrapper = parse();
    let resolved = wrapper.args.resolve_credentials(None).await.expect("resolves without a prompt");
    let ResolvedCredentials::Account(chosen) = &resolved else {
        panic!("a stored account is selected when the registry has active ones");
    };
    assert!(
        ["hl5-claude-oauth", "hl5-claude-setup"].contains(&chosen.name.as_str()),
        "chose {}",
        chosen.name
    );
    let config = wrapper
        .args
        .build_agent_config(AgentSoftware::Claude, &resolved)
        .await
        .expect("the chosen account is projected");
    assert_eq!(
        fixture.projection_homes().len(),
        1,
        "projected like --account"
    );
    assert_eq!(
        config.home_dir,
        fixture.home.path(),
        "the caller's HOME stays"
    );
    AgentStartArgs::release_host_home_projections_of_this_process().await;

    // A continuation re-bound to the account the policy did NOT choose keeps
    // it, every time.
    let policy_choice = chosen.name.clone();
    let (rebound, carrier, value) = if policy_choice == "hl5-claude-setup" {
        ("hl5-claude-oauth", "AH_CLAUDE_CREDENTIALS_JSON_FILE", None)
    } else {
        (
            "hl5-claude-setup",
            "CLAUDE_CODE_OAUTH_TOKEN",
            Some(HL5_CLAUDE_SETUP_TOKEN),
        )
    };
    for _ in 0..3 {
        let mut wrapper = parse();
        wrapper.args.launch_affinity.rebound_account = Some(rebound.to_string());
        let resolved = wrapper.args.resolve_credentials(None).await.expect("resolves");
        let ResolvedCredentials::Account(chosen) = &resolved else {
            panic!("the re-bound account is used");
        };
        assert_eq!(
            chosen.name, rebound,
            "session affinity wins over the policy's choice {policy_choice}"
        );
        let config = wrapper
            .args
            .build_agent_config(AgentSoftware::Claude, &resolved)
            .await
            .expect("the re-bound account is projected");
        assert!(
            config
                .env_vars
                .iter()
                .any(|(key, found)| key == carrier && value.is_none_or(|value| found == value)),
            "the re-bound account's credential reaches the agent through {carrier}"
        );
        AgentStartArgs::release_host_home_projections_of_this_process().await;
    }
}

/// HL5 safety check: auto-selection for a host-home launch without
/// `--account` never picks an account the launch cannot read. An encrypted
/// account (its credential needs a passphrase the launch does not have) is
/// skipped for the next usable one; with only encrypted accounts the agent
/// keeps its host login; an explicit `--account` still names it.
#[tokio::test]
#[serial_test::serial(env)]
async fn host_home_auto_selection_skips_accounts_that_need_a_passphrase() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let _log = create_test_log("hl5-host-home-skips-encrypted");
    let home = tempfile::tempdir().expect("temp HOME");
    let ah_home = tempfile::tempdir().expect("temp AH_HOME");
    let _guards = [
        EnvVarGuard::set_path("_AH_TEST_HOME", home.path()),
        EnvVarGuard::set_path("HOME", home.path()),
        EnvVarGuard::set_path("AH_HOME", ah_home.path()),
        EnvVarGuard::remove(CREDENTIALS_STORAGE_OVERRIDE_ENV),
    ];
    let config = ah_credentials::CredentialsConfig::default();
    let credentials = serde_json::json!({
        "CLAUDE_CODE_OAUTH_TOKEN": HL5_CLAUDE_SETUP_TOKEN,
        "token_kind": "setup-token"
    });
    let store = |name: &str, encrypted: bool| {
        let config = config.clone();
        let credentials = credentials.clone();
        let name = name.to_string();
        async move {
            let mut account = ah_credentials::Account::new(name, AgentSoftware::Claude);
            account.encrypted = encrypted;
            ah_credentials::storage::write_account_credentials(
                &config,
                &account,
                &credentials,
                encrypted.then_some("hl5-test-passphrase"),
                None,
            )
            .await
            .expect("write credentials");
            account
        }
    };
    let parse = |account: Option<&str>| {
        let mut argv = vec![
            "cmd",
            "--agent",
            "claude",
            "--home-isolation",
            "host",
            "--prompt",
            "hello",
        ];
        if let Some(account) = account {
            argv.extend(["--account", account]);
        }
        Wrapper::parse_from(argv)
    };

    // Only an encrypted account: the host login, not a failing launch.
    let locked = store("hl5-locked", true).await;
    let registry = ah_credentials::AccountRegistry::new(config.clone());
    registry.add_account(locked).await.expect("register");
    registry.save().await.expect("save");
    let resolved = parse(None).args.resolve_credentials(None).await.expect("resolves");
    assert!(
        matches!(resolved, ResolvedCredentials::EnvironmentFallback),
        "an encrypted account is never auto-selected"
    );

    // An encrypted and a usable account: the usable one, every time.
    let usable = store("hl5-usable", false).await;
    registry.add_account(usable).await.expect("register");
    registry.save().await.expect("save");
    for _ in 0..3 {
        let resolved = parse(None).args.resolve_credentials(None).await.expect("resolves");
        let ResolvedCredentials::Account(chosen) = &resolved else {
            panic!("the usable account is selected");
        };
        assert_eq!(chosen.name, "hl5-usable");
    }

    // An explicit --account still names the encrypted account.
    let resolved = parse(Some("hl5-locked"))
        .args
        .resolve_credentials(None)
        .await
        .expect("resolves");
    let ResolvedCredentials::Account(chosen) = &resolved else {
        panic!("an explicit account is resolved as given");
    };
    assert_eq!(chosen.name, "hl5-locked");
}

/// Milestone S4 of `specs/Agent-Safety-Prompts.md`: the exec-time veto's own
/// switches reach a sandboxed agent, and the session's state directory does
/// not.
///
/// The two halves are one test because they are one decision. The veto is
/// useless inside the sandbox unless `AH_SAFETY_EXEC_VETO` crosses — the shim
/// arms itself from that variable alone — and the gate is meaningless if
/// `AH_SESSION_STATE_DIR` crosses, because the agent would then be able to
/// write the evidence the gate reads (`specs/Agent-Safety-Prompts.md`
/// § "Who may write the evidence"). A change that admitted the second while
/// admitting the first would look like a fix and be a fail-open.
///
/// Linux-only, as `build_sandbox_process_environment` is: the local sandbox
/// launch it builds the environment for exists only there.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn the_exec_veto_switches_cross_into_the_sandbox_and_the_state_directory_does_not() {
    let parent = vec![
        (
            ah_command_trace_proto::exec_veto::EXEC_VETO_ENV.to_string(),
            "1".to_string(),
        ),
        (
            ah_command_trace_proto::exec_veto::EXEC_VETO_TIMEOUT_ENV.to_string(),
            "15000".to_string(),
        ),
        (
            "AH_CMDTRACE_SOCKET".to_string(),
            "/run/user/1000/ah/trace-abc/cmdtrace.sock".to_string(),
        ),
        (
            ah_tui::session_safety::SESSION_STATE_DIR_ENV.to_string(),
            "/home/u/.ah/sessions/ses_1.safety".to_string(),
        ),
        // The daemon's safety-action controller shares the `AH_SAFETY_`
        // prefix and this one is a FLEET SECRET (the descriptor sealing
        // root, `crate::daemon::runtime`). It must not cross, which is why
        // the allowlist names the safety path's four variables instead of
        // matching the prefix.
        (
            "AH_SAFETY_DESCRIPTOR_KEY".to_string(),
            "a-fleet-secret".to_string(),
        ),
        (
            "AH_SAFETY_ACTION_STORE_DIR".to_string(),
            "/var/lib/ah/safety-action-store".to_string(),
        ),
        ("PATH".to_string(), "/usr/bin".to_string()),
    ];
    let environment: BTreeMap<_, _> = build_sandbox_process_environment(parent, std::iter::empty())
        .into_iter()
        .collect();

    for carried in [
        ah_command_trace_proto::exec_veto::EXEC_VETO_ENV,
        ah_command_trace_proto::exec_veto::EXEC_VETO_TIMEOUT_ENV,
        "AH_CMDTRACE_SOCKET",
    ] {
        assert!(
            environment.contains_key(carried),
            "{carried} must reach a sandboxed agent, or the shim inside the sandbox never asks \
             the veto anything and an accepted safety prompt runs unprotected",
        );
    }
    assert!(
        !environment.contains_key(ah_tui::session_safety::SESSION_STATE_DIR_ENV),
        "{} must NOT reach a sandboxed agent: the gate's third condition rests on the agent \
         never learning the path it would have to forge",
        ah_tui::session_safety::SESSION_STATE_DIR_ENV,
    );
    for leaked in ["AH_SAFETY_DESCRIPTOR_KEY", "AH_SAFETY_ACTION_STORE_DIR"] {
        assert!(
            !environment.contains_key(leaked),
            "{leaked} belongs to the daemon's safety-action controller, not to this path, and \
             the first is a fleet secret: an agent can read its own environment, so the \
             sandbox's allowlist must name the safety path's variables rather than match the \
             `AH_SAFETY_` prefix"
        );
    }
}

/// Milestone S4 of `specs/Agent-Safety-Prompts.md`, deliverables (a) and (b):
/// **a positive sandbox record is never written for a session whose veto is
/// inert inside the sandbox.**
///
/// Both directions over one report and one probe, so the only thing that
/// changes between them is the in-sandbox veto measurement. Without this rule,
/// the launcher-side probe landing on its own would be a fail-open: the gate
/// would see "sandboxed" and accept, and the command it accepted would run
/// with the sandbox as its only check, because the recorder's own self-test
/// measures the veto on the agent's ENVIRONMENT and not in its mount
/// namespace.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn a_positive_sandbox_record_needs_the_veto_live_inside_the_sandbox() {
    use ah_recorder::enforcement_self_test::{EnforcementSelfTest, REFUSAL_PREFIX};
    use ah_recorder::filesystem_sandbox::FilesystemSandboxProbe;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let host_home = dir.path().join("home");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&host_home).expect("home");
    let probe = FilesystemSandboxProbe::prepare(&scratch, &host_home, "/bin/sh")
        .expect("prepare the probe");
    // A report a genuinely sealed sandbox produces: the probe's directory was
    // visible, its one write was refused as read-only, and both `/` and the
    // mount covering the host's home carry `ro`.
    let report = format!(
        "home_probe_visible\tyes\nhome_write\tdenied\nhome_write_error\tRead-only file \
         system\nmount\t/\tro\nmount\t{}\tro,noatime\ndone\tyes\n",
        host_home.display()
    );

    let canary = EnforcementSelfTest::prepare(&scratch, "/bin/sh").expect("prepare the canary");
    // Veto live: a refusal line came back and the canary survived.
    let live = canary.judge(
        &format!("{REFUSAL_PREFIX}rm -f -- x — refused by the session's removal policy"),
        Some(1),
        false,
    );
    assert!(live.veto_live, "{}", live.summary());
    let accepted = sandbox_verdict_to_record(&probe, &report, false, None, &live);
    assert!(
        accepted.sandboxed,
        "a sealed sandbox with the veto live inside it must be recorded as sandboxed: {}",
        accepted.summary()
    );

    // Veto NOT live: nothing refused the canary, and it survived anyway —
    // which says something other than the veto stopped it, or nothing did.
    let inert = canary.judge("", Some(0), false);
    assert!(!inert.veto_live, "{}", inert.summary());
    let refused = sandbox_verdict_to_record(&probe, &report, false, None, &inert);
    assert!(
        !refused.sandboxed,
        "the SAME sealed-sandbox report must NOT be recorded as sandboxed when the veto is \
         inert inside it: {}",
        refused.summary()
    );
    assert!(
        refused.reason.contains("NOT live inside this sandbox"),
        "the refusal must say why, so a reader of the record can tell it from a probe that \
         failed outright: {}",
        refused.reason
    );
    probe.clean_up();
}

/// Milestone S4 of `specs/Agent-Safety-Prompts.md`: `--sandbox-mode` defaults
/// to `dynamic`, so adding the flag changed no existing launch.
///
/// The default is the whole reason the flag could land at all. The static
/// posture seals `$HOME`, which an interactive agent keeping state under it
/// cannot work with, so the posture had to become a choice rather than a new
/// default — and auto-acceptance being reachable on a static-posture launch
/// and nowhere else stays visible as a property of the posture (see the
/// spec's § on the posture). A change of this default would silently reseal
/// every `ah agent start --sandbox`, which is why it is pinned here rather
/// than left to the `default_value` attribute.
#[test]
#[serial_test::parallel(env)]
fn the_sandbox_posture_flag_defaults_to_dynamic_and_takes_static_by_name() {
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }

    let mut default = Wrapper::parse_from(["cmd", "--agent", "claude"]).args;
    assert_eq!(default.sandbox_overrides.mode, None, "no flag, no override");
    set_test_sandbox(&mut default, "local");
    assert_eq!(
        default.sandbox_mode(),
        crate::sandbox::SandboxModeArg::Dynamic,
        "`ah agent start` must still build the dynamic posture when nothing asks for another, \
         or every existing sandboxed launch changes behaviour"
    );
    assert_ne!(
        ah_config_types::sandbox::SandboxMode::from(default.sandbox_mode()),
        ah_config_types::sandbox::SandboxMode::Static,
        "the posture the default converts to must not be the sealed one: \
         `create_sandbox_from_args_with_cgroup_root` takes `static_mode` from this conversion"
    );

    // `--sandbox-mode` (the REST server's spelling) is `--mode`.
    let mut chosen =
        Wrapper::parse_from(["cmd", "--agent", "claude", "--sandbox-mode", "static"]).args;
    assert_eq!(
        chosen.sandbox_overrides.mode,
        Some(crate::sandbox::SandboxModeArg::Static)
    );
    chosen.sandbox_config = Some(std::sync::Arc::new(Default::default()));
    chosen.resolve_sandbox(&[]).expect("resolves");
    assert_eq!(
        chosen.sandbox_mode(),
        crate::sandbox::SandboxModeArg::Static,
        "the sealed posture the safety-prompt gate's sandbox condition needs has to be \
         reachable by name"
    );
}

/// `--allowed-tools` takes one JSON array; anything else is a usage error and
/// never "no list" (which would launch the agent with every tool).
#[test]
#[serial_test::parallel(env)]
fn allowed_tools_parse_as_one_json_array_or_are_refused() {
    assert_eq!(
        parse_allowed_tools(r#"["Read","Edit(./report/**)"]"#).expect("a list").0,
        vec!["Read".to_string(), "Edit(./report/**)".to_string()]
    );
    assert_eq!(
        parse_allowed_tools("[]").expect("the empty list").0,
        Vec::<String>::new()
    );
    for bad in ["Read", r#"{"a":1}"#, r#"["Read", ""]"#, r#"[1]"#, ""] {
        assert!(parse_allowed_tools(bad).is_err(), "{bad:?} was accepted");
    }
    let args = capture_test_args(
        "claude",
        &[
            "--allowed-tools",
            r#"["Read","Grep"]"#,
            "--read-only-workspace",
        ],
    );
    assert_eq!(
        args.allowed_tools.map(|list| list.0),
        Some(vec!["Read".to_string(), "Grep".to_string()])
    );
    assert!(args.read_only_workspace);
}

/// A sandboxed agent reaches a provider on the host's loopback at the slirp
/// host address; any other endpoint is unchanged.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn a_sandboxed_launch_dials_a_loopback_llm_endpoint_at_the_slirp_host() {
    let host = sandbox_core::SLIRP_HOST_ADDR.to_string();
    assert_eq!(
        sandbox_reachable_llm_api("http://127.0.0.1:4100/"),
        format!("http://{host}:4100/")
    );
    assert_eq!(
        sandbox_reachable_llm_api("http://localhost:4100/v1"),
        format!("http://{host}:4100/v1")
    );
    for unchanged in [
        "https://api.anthropic.com/",
        "http://127.0.0.1/",
        "not a url",
    ] {
        assert_eq!(sandbox_reachable_llm_api(unchanged), unchanged);
    }
}

/// Continuous snapshots are opt-in for every agent, not only Claude Code
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots are
/// opt-in"): a launch hands its agent a snapshot command only when
/// `--fs-snapshots` names a provider, never for `disable`, `auto` or no flag,
/// and never under the orchestrator's `--continuous-snapshots off`. The
/// turn-boundary activity command is handed over in every case, and the agent
/// is told the decision in `AH_CONTINUOUS_SNAPSHOTS`.
///
/// Each agent that installs a snapshot hook keys it on `snapshot_cmd` alone:
/// Claude Code's `PostToolUse` hook, OpenCode's
/// `.opencode/plugin/ah-snapshot.ts`, Muse's hooks and ACP's
/// `ACP_SNAPSHOT_CMD`. `tests/fs_snapshot_leak_zfs.rs` drives Claude Code and
/// OpenCode end to end; Muse and ACP are covered here only. The configured
/// `fs-snapshots` opt-in is process state the `ah` entry point sets, so the
/// configuration-file cases are in that end-to-end file as well; this unit
/// test process never sets it, so the configuration cannot decide a case
/// here.
#[tokio::test]
#[serial_test::serial(env)]
async fn only_a_named_provider_hands_any_agent_a_snapshot_command() {
    let _env = crate::test_env::EnvSnapshot::take();
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    assert_eq!(
        crate::continuous_snapshots::configured_fs_snapshots(),
        None,
        "this test assumes no configured fs-snapshots selector in the unit-test process"
    );
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let log = create_test_log("only_a_named_provider_hands_any_agent_a_snapshot_command");
    let _failure_log = FailureLog(log.clone());
    let _home = EnvVarGuard::set_path("AH_HOME", home.path());
    let _real_home = EnvVarGuard::set_path("_AH_TEST_HOME", home.path());
    let _db = EnvVarGuard::set_path("AH_DAEMON_DB_PATH", &home.path().join("daemon.db"));
    let cwd = work.path().to_string_lossy().into_owned();

    // (launch arguments, the provider the snapshot hook must name, if any)
    let cases: [(&[&str], Option<&str>); 6] = [
        (&["--fs-snapshots", "disable"], None),
        (&[], None),
        (&["--fs-snapshots", "auto"], None),
        (&["--fs-snapshots", "zfs"], Some("zfs")),
        (&["--fs-snapshots", "git"], Some("git")),
        (
            &["--fs-snapshots", "zfs", "--continuous-snapshots", "off"],
            None,
        ),
    ];
    for agent in [
        AgentSoftware::Claude,
        AgentSoftware::Opencode,
        AgentSoftware::Muse,
        AgentSoftware::Acp,
    ] {
        for (launch_args, expected_provider) in cases {
            let mut argv = vec![
                "cmd",
                "--agent",
                agent.cli_arg(),
                "--home-isolation",
                "host",
                "--working-copy",
                "in-place",
                "--cwd",
                &cwd,
                "--prompt",
                "edit a file",
            ];
            argv.extend(launch_args);
            let args = Wrapper::parse_from(&argv).args;
            let config = args
                .build_agent_config(agent, &ResolvedCredentials::EnvironmentFallback)
                .await
                .unwrap_or_else(|error| panic!("{agent:?} {launch_args:?}: {error:#}"));
            let continuous: Vec<&str> = config
                .env_vars
                .iter()
                .filter(|(key, _)| key == crate::continuous_snapshots::CONTINUOUS_SNAPSHOTS_ENV)
                .map(|(_, value)| value.as_str())
                .collect();
            let line = format!(
                "{agent:?} {launch_args:?}: snapshot_cmd={:?} activity_cmd={:?} \
                 AH_CONTINUOUS_SNAPSHOTS={continuous:?}\n",
                config.snapshot_cmd, config.activity_cmd
            );
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()))
                .unwrap();
            match expected_provider {
                None => assert_eq!(config.snapshot_cmd, None, "no snapshot command: {line}"),
                Some(provider) => assert!(
                    config.snapshot_cmd.as_deref().is_some_and(|cmd| cmd
                        .contains(&format!(" agent fs snapshot --fs-snapshots {provider}"))),
                    "the snapshot command must name its provider: {line}"
                ),
            }
            assert_eq!(
                continuous,
                [if expected_provider.is_some() {
                    "on"
                } else {
                    "off"
                }],
                "the agent must be told the decision exactly once: {line}"
            );
            assert!(
                config.activity_cmd.as_deref().is_some_and(|cmd| {
                    cmd.contains(" agent fs snapshot") && !cmd.contains("--fs-snapshots")
                }),
                "the activity command must be handed over in every case: {line}"
            );
        }
    }
}

/// A launch that resumes a conversation in place (a live agent upgrade) keeps
/// that conversation's id in the bootstrap spec, instead of a fresh one: the
/// proxy tells the session's own conversation by it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_resumed_conversation_keeps_its_id_in_the_monitor_bootstrap() {
    let ah = Some(PathBuf::from("/opt/ah/bin/ah"));
    let scratch = tempfile::tempdir().expect("scratch");
    let database = daemon_database_holding(scratch.path(), "ses_m9", "org_a").await;
    let binding =
        notification_hook_binding(Some("ses_m9"), Ok(database), "org_a").expect("bindable");
    let claude = VersionProbeAgent::new(VersionProbeBehaviour::Reports("2.1.272"));
    let resumed = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f".to_string();
    let (_, launch) = monitor_bootstrap_for_launch(
        AgentSoftware::Claude,
        &claude,
        ah,
        Some(&binding),
        true,
        None,
        Some(resumed.clone()),
    )
    .await
    .expect("bootstrapped");
    assert_eq!(launch.conversation_id.as_deref(), Some(resumed.as_str()));
}

/// Issue 2026-11-14 (an executor-launched session's browser network ignores
/// the Extras clamp): a sandboxed launch whose sandbox gives the browser no
/// network (an Extras clamp, an egress allowlist, no network at all) tells
/// the daemon, which reads the stored request. AQ6 review: it does so
/// whatever the launch asked for, since a launch whose `--allow-network`
/// disagrees with the stored request (which says the network) would
/// otherwise leave the browser with the public network its agent lacks.
/// Only a launch whose sandbox has the public network, or whose browser
/// session is the direct one it started with its own network, reports
/// nothing.
#[test]
fn an_executor_launch_narrows_its_browser_network_when_its_sandbox_has_less() {
    let clamped = direct_browser_session_network(false, &[]);
    let allowlisted = direct_browser_session_network(true, &["mcp.example.invalid".to_string()]);
    let full = direct_browser_session_network(true, &[]);
    assert!(executor_session_must_narrow_browser_network(clamped, false));
    assert!(executor_session_must_narrow_browser_network(
        allowlisted,
        false
    ));
    assert!(!executor_session_must_narrow_browser_network(full, false));
    // The direct session this launch started already has its sandbox's
    // network.
    assert!(!executor_session_must_narrow_browser_network(clamped, true));
}

/// AQ6 review: a direct launch's browser gets the public network only when
/// its sandbox reaches the public network; a sandbox without the network, or
/// whose network an egress allowlist restricts, gives its browser none.
#[test]
fn a_direct_launchs_browser_network_is_never_wider_than_its_sandbox() {
    assert!(direct_browser_session_network(true, &[]));
    assert!(!direct_browser_session_network(false, &[]));
    assert!(!direct_browser_session_network(
        true,
        &["mcp.example.invalid".to_string()]
    ));
}

/// The launcher pins the conversation a Claude Code launch names itself,
/// started (`--session-id`, the Manager's proxy-fed baseline), resumed in
/// place, or forked under an id the fork names (`--fork-session
/// --session-id F`, the baseline's forks), and a new one for a fork that
/// names none or any other agent.
#[test]
fn a_launch_keeps_the_conversation_its_arguments_name() {
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
    assert_eq!(
        launch_own_conversation(AgentSoftware::Claude, &args(&["--session-id", ID])).as_deref(),
        Some(ID)
    );
    assert_eq!(
        launch_own_conversation(AgentSoftware::Claude, &args(&["--resume", ID])).as_deref(),
        Some(ID)
    );
    assert_eq!(
        launch_own_conversation(
            AgentSoftware::Claude,
            &args(&["--resume", ID, "--fork-session"])
        ),
        None
    );
    const FORK: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";
    assert_eq!(
        launch_own_conversation(
            AgentSoftware::Claude,
            &args(&["--resume", ID, "--fork-session", "--session-id", FORK])
        )
        .as_deref(),
        Some(FORK),
        "a fork's own id is pinned, not a new one"
    );
    assert_eq!(
        launch_own_conversation(AgentSoftware::Codex, &args(&["--session-id", ID])),
        None
    );
}

/// The Manager's fork launch, as the executor renders it from a
/// `managerFeed` setting that names the fork's conversation F (the feed spec
/// in `--manager-feed`, Claude Code's own arguments after `--`, which the
/// `ah claude` launcher hands on as `passthrough_args`): the launcher accepts
/// it and pins F as the conversation it runs under. A fork spec naming F
/// whose arguments fork under another id, or under none, is refused; a spec
/// naming no F (a host from before forks named theirs) and no spec pass as
/// before. The executor's own test
/// (`task_executor_manager_feed_fork_names_its_own_conversation`) checks that
/// it renders exactly these arguments.
#[test]
fn a_manager_fork_launch_pins_the_conversation_its_spec_names() {
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    const FORK: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";
    const OTHER: &str = "5b1f3c1e-0000-4000-8000-000000000001";
    let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
    let spec = ah_domain_types::manager_feed::ManagerFeedSpec::from_json(&format!(
        r#"{{"role":"fork","baseline_conversation":"{ID}","fork_conversation":"{FORK}","state_dir":"/var/lib/ah/feed/c"}}"#
    ))
    .expect("the fork's feed spec");
    let spec = &spec;
    let passthrough = args(&[
        "--resume",
        ID,
        "--fork-session",
        "--session-id",
        FORK,
        "--strict-mcp-config",
    ]);
    assert!(manager_feed_fork_check(Some(spec), &passthrough).is_ok());
    assert_eq!(
        launch_own_conversation(AgentSoftware::Claude, &passthrough).as_deref(),
        Some(FORK),
        "the launcher pins F, not a random id"
    );

    for passthrough in [
        args(&["--resume", ID, "--fork-session", "--session-id", OTHER]),
        args(&["--resume", ID, "--fork-session"]),
        args(&["--resume", ID]),
    ] {
        let error = manager_feed_fork_check(Some(spec), &passthrough).expect_err("refused");
        assert!(error.to_string().contains(FORK), "{error}");
    }

    let unnamed = ah_domain_types::manager_feed::ManagerFeedSpec::from_json(&format!(
        r#"{{"role":"fork","baseline_conversation":"{ID}","state_dir":"/var/lib/ah/feed/c"}}"#
    ))
    .expect("spec");
    assert!(
        manager_feed_fork_check(Some(&unnamed), &args(&["--resume", ID, "--fork-session"])).is_ok()
    );
    assert!(manager_feed_fork_check(None, &args(&["--resume", ID])).is_ok());
}

/// The Manager's feed stage reads Anthropic Messages only and runs in the
/// capture proxy of a launch on this host, so a launch that names one is
/// refused for any other agent, for a launch handed to a server, and for one
/// in a devcontainer or VM, none of which could carry it.
#[test]
fn a_manager_feed_is_for_a_local_claude_code_launch_only() {
    let spec = ah_domain_types::manager_feed::ManagerFeedSpec::from_json(
        r#"{"role":"baseline","baseline_conversation":"4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f","state_dir":"/var/lib/ah/feed/c"}"#,
    )
    .expect("spec");
    assert!(
        manager_feed_launch_check(AgentSoftware::Claude, None, Some(&spec), false, false).is_ok()
    );
    assert!(manager_feed_launch_check(AgentSoftware::Claude, None, None, true, true).is_ok());
    assert!(manager_feed_launch_check(AgentSoftware::Codex, None, None, false, false).is_ok());
    for other in [
        AgentSoftware::Codex,
        AgentSoftware::Acp,
        AgentSoftware::Goose,
    ] {
        let error =
            manager_feed_launch_check(other, None, Some(&spec), false, false).expect_err("refused");
        assert!(error.to_string().contains("Claude Code"), "{error}");
    }
    assert!(
        manager_feed_launch_check(AgentSoftware::Claude, None, Some(&spec), true, false).is_err()
    );
    assert!(
        manager_feed_launch_check(AgentSoftware::Claude, None, Some(&spec), false, true).is_err()
    );
}

/// The prefix-normalization stage's rules are agy's (FM-AREQ37), and it runs
/// in the capture proxy of a launch on this host: a launch that names one is
/// refused for any other agent, for a launch handed to a server, and for one
/// in a devcontainer or VM.
#[test]
fn a_prefix_normalization_is_for_a_local_agy_launch_only() {
    let spec =
        ah_domain_types::prefix_normalization::PrefixNormalizationSpec::agy_in_process_fork();
    assert!(
        prefix_normalization_launch_check(
            AgentSoftware::AntiGravity,
            None,
            Some(&spec),
            false,
            false
        )
        .is_ok()
    );
    assert!(
        prefix_normalization_launch_check(AgentSoftware::Claude, None, None, true, true).is_ok()
    );
    for other in [
        AgentSoftware::Claude,
        AgentSoftware::Acp,
        AgentSoftware::Antigravity,
    ] {
        let error = prefix_normalization_launch_check(other, None, Some(&spec), false, false)
            .expect_err("refused");
        assert!(error.to_string().contains("agy"), "{error}");
    }
    assert!(
        prefix_normalization_launch_check(
            AgentSoftware::AntiGravity,
            None,
            Some(&spec),
            true,
            false
        )
        .is_err()
    );
    assert!(
        prefix_normalization_launch_check(
            AgentSoftware::AntiGravity,
            None,
            Some(&spec),
            false,
            true
        )
        .is_err()
    );
}

/// The long-lived ACP host's launches (inbox6, 2026-11-16): claude-code-acp
/// is `--agent acp --acp-agent-cmd <claude adapter>` with a `--manager-feed`
/// of role `host`, which is accepted for that launch only; roles `baseline`
/// and `fork` stay `--agent claude` only. agy is `--agent acp --acp-agent-cmd
/// 'agy acp …'` with `--prefix-normalization`, recognised through the adapter
/// mapping, as a native `--agent agy` is.
#[test]
fn the_acp_host_launches_carry_their_stages() {
    use ah_domain_types::manager_feed::ManagerFeedSpec;
    let host = ManagerFeedSpec::from_json(r#"{"role":"host","state_dir":"/var/lib/ah/feed/h"}"#)
        .expect("host spec");
    let baseline = ManagerFeedSpec::from_json(
        r#"{"role":"baseline","baseline_conversation":"4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f","state_dir":"/var/lib/ah/feed/c"}"#,
    )
    .expect("baseline spec");
    for adapter in [
        "claude-code-acp",
        "/nix/store/x/bin/claude-agent-acp --flag",
    ] {
        assert!(
            manager_feed_launch_check(AgentSoftware::Acp, Some(adapter), Some(&host), false, false)
                .is_ok(),
            "{adapter}"
        );
        // Only role host is for the ACP client.
        assert!(
            manager_feed_launch_check(
                AgentSoftware::Acp,
                Some(adapter),
                Some(&baseline),
                false,
                false
            )
            .is_err(),
            "{adapter}"
        );
    }
    // Role host is for claude-code-acp only: not a native Claude Code launch,
    // another adapter or no adapter at all.
    for (agent, adapter) in [
        (AgentSoftware::Claude, None),
        (AgentSoftware::Acp, None),
        (AgentSoftware::Acp, Some("codex-acp")),
        (AgentSoftware::Acp, Some("agy acp")),
    ] {
        let error = manager_feed_launch_check(agent, adapter, Some(&host), false, false)
            .expect_err("refused");
        assert!(error.to_string().contains("claude-code-acp"), "{error}");
    }
    assert!(
        manager_feed_launch_check(
            AgentSoftware::Acp,
            Some("claude-code-acp"),
            Some(&host),
            true,
            false
        )
        .is_err()
    );
    assert!(
        manager_feed_launch_check(
            AgentSoftware::Acp,
            Some("claude-code-acp"),
            Some(&host),
            false,
            true
        )
        .is_err()
    );

    let spec =
        ah_domain_types::prefix_normalization::PrefixNormalizationSpec::agy_in_process_fork();
    let agy = "agy acp --disable-telemetry --log-file /tmp/agy-acp.log";
    assert!(
        prefix_normalization_launch_check(AgentSoftware::Acp, Some(agy), Some(&spec), false, false)
            .is_ok()
    );
    assert!(
        prefix_normalization_launch_check(
            AgentSoftware::Acp,
            Some("/nix/store/x/bin/agy acp"),
            Some(&spec),
            false,
            false
        )
        .is_ok()
    );
    assert!(
        prefix_normalization_launch_check(
            AgentSoftware::Acp,
            Some("claude-code-acp"),
            Some(&spec),
            false,
            false
        )
        .is_err()
    );
    assert!(
        prefix_normalization_launch_check(AgentSoftware::Acp, Some(agy), Some(&spec), true, false)
            .is_err()
    );
}

/// `ah agent start --prefix-normalization <json>` takes the spec validated,
/// and refuses one that names no rule or an unknown one at parse time.
#[test]
fn the_prefix_normalization_flag_parses_a_validated_spec() {
    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let parsed = Cli::try_parse_from([
        "ah",
        "--agent",
        "agy",
        "--prefix-normalization",
        r#"{"rules":["agy_conversation_id","agy_fork_notice"]}"#,
    ])
    .expect("parses");
    assert_eq!(
        parsed.args.prefix_normalization,
        Some(ah_domain_types::prefix_normalization::PrefixNormalizationSpec::agy_in_process_fork())
    );
    for bad in [r#"{"rules":[]}"#, r#"{"rules":["codex_item_id"]}"#, "{"] {
        assert!(
            Cli::try_parse_from(["ah", "--agent", "agy", "--prefix-normalization", bad]).is_err(),
            "{bad}"
        );
    }
}

/// Agent Session Supervision M2 P9b: the REST executor hands Cursor CLI its
/// provider key as `CURSOR_API_KEY`, never as `--llm-api-key`, so a Cursor
/// CLI launch at a custom `--llm-api` endpoint keeps an exported key (in any
/// form of its credential role) instead of configuring the custom-endpoint
/// placeholder, which its launcher would take for the remote LLM proxy's.
/// No other agent changes: each applies the placeholder precedence itself.
#[test]
fn test_session_supervision_cursor_cli_keeps_its_exported_key_at_a_custom_endpoint() {
    let exporting = |names: &'static [&'static str]| {
        move |name: &str| names.contains(&name).then(|| "exported-value".to_string())
    };
    let keeps = AgentStartArgs::exported_credential_reaches_custom_endpoint;
    assert!(keeps(
        AgentSoftware::CursorCli,
        &exporting(&["CURSOR_API_KEY"])
    ));
    assert!(keeps(
        AgentSoftware::CursorCli,
        &exporting(&["CURSOR_AUTH_TOKEN"])
    ));
    assert!(!keeps(AgentSoftware::CursorCli, &exporting(&[])));
    assert!(!keeps(
        AgentSoftware::CursorCli,
        &exporting(&["OPENAI_API_KEY"])
    ));
    // The Cursor GUI and every other agent keep the placeholder path.
    assert!(!keeps(
        AgentSoftware::Cursor,
        &exporting(&["CURSOR_API_KEY"])
    ));
    assert!(!keeps(
        AgentSoftware::Claude,
        &exporting(&["ANTHROPIC_API_KEY"])
    ));
    assert!(!keeps(
        AgentSoftware::AntiGravity,
        &exporting(&["CURSOR_API_KEY"])
    ));
}

/// `--acp-stdio` hands an ACP agent's stdio to the launch's caller: it is
/// refused without an ACP agent to hand over, with a prompt or a model (the
/// caller sends its own prompts and chooses its own models), and where the caller's pipes cannot reach (a server, a
/// devcontainer or VM).
#[test]
fn acp_stdio_is_for_a_local_promptless_acp_launch_only() {
    let cmd = Some("claude-code-acp");
    assert!(
        acp_stdio_launch_check(
            false,
            false,
            AgentSoftware::Codex,
            None,
            true,
            true,
            true,
            true
        )
        .is_ok()
    );
    assert!(
        acp_stdio_launch_check(
            true,
            false,
            AgentSoftware::Acp,
            cmd,
            false,
            false,
            false,
            false
        )
        .is_ok()
    );
    // The long-lived ACP host's launch (feed role host) needs it.
    assert!(
        acp_stdio_launch_check(
            true,
            true,
            AgentSoftware::Acp,
            cmd,
            false,
            false,
            false,
            false
        )
        .is_ok()
    );
    let error = acp_stdio_launch_check(
        false,
        true,
        AgentSoftware::Acp,
        cmd,
        false,
        false,
        false,
        false,
    )
    .expect_err("role host without --acp-stdio");
    assert!(error.to_string().contains("--acp-stdio"), "{error}");
    for (agent, acp_cmd, prompt, model, server, container) in [
        (AgentSoftware::Claude, cmd, false, false, false, false),
        (AgentSoftware::Acp, None, false, false, false, false),
        (AgentSoftware::Acp, cmd, true, false, false, false),
        (AgentSoftware::Acp, cmd, false, true, false, false),
        (AgentSoftware::Acp, cmd, false, false, true, false),
        (AgentSoftware::Acp, cmd, false, false, false, true),
    ] {
        let error = acp_stdio_launch_check(
            true, false, agent, acp_cmd, prompt, model, server, container,
        )
        .expect_err("refused");
        assert!(error.to_string().contains("--acp-stdio"), "{error}");
    }
    // A model is dropped by the bridge, so it is refused by name, not
    // silently ignored.
    let error = acp_stdio_launch_check(
        true,
        false,
        AgentSoftware::Acp,
        cmd,
        false,
        true,
        false,
        false,
    )
    .expect_err("--model refused");
    assert!(error.to_string().contains("--model"), "{error}");
}

/// The armed broker's preambles go in front of the launch's prompt, the
/// domain one first; under `--acp-stdio` they do not, since that launch has
/// no prompt of its own and the bridge refuses one (review finding on
/// Inbox-Prioritization M15: the skip had no test).
#[cfg(unix)]
#[test]
fn broker_preambles_lead_the_prompt_but_not_under_acp_stdio() {
    let sudo = || Some("SUDO-PREAMBLE".to_string());
    let domain = || Some("DOMAIN-PREAMBLE".to_string());

    let mut prompt = Some("the task".to_string());
    apply_broker_preambles(&mut prompt, sudo(), domain(), false);
    assert_eq!(
        prompt.as_deref(),
        Some("DOMAIN-PREAMBLE\nSUDO-PREAMBLE\nthe task")
    );

    // No prompt of its own: the preamble becomes the prompt.
    let mut prompt = None;
    apply_broker_preambles(&mut prompt, sudo(), None, false);
    assert_eq!(prompt.as_deref(), Some("SUDO-PREAMBLE"));

    // Under `--acp-stdio` nothing is added, with or without a prompt.
    for start in [None, Some(String::new())] {
        let mut prompt = start.clone();
        apply_broker_preambles(&mut prompt, sudo(), domain(), true);
        assert_eq!(prompt, start, "no prompt is made for an --acp-stdio launch");
    }
}

/// `--blacklist` and `--mount-ro` (the REST server's launch surface for a task's
/// `sandbox.blacklist-paths` and `sandbox.ro-paths`) reach the launch, and a
/// launch that could not enforce them is refused rather than started without
/// them: off the Linux sandbox, a hidden path outside the static posture (which
/// alone hides), and an entry that is not one absolute directory.
#[test]
#[serial_test::parallel(env)]
fn blacklist_and_mount_ro_reach_the_launch_or_are_refused() {
    use crate::sandbox::SandboxModeArg::{Dynamic, Static};
    let args = capture_test_args(
        "claude",
        &[
            "--sandbox-mode",
            "static",
            "--blacklist",
            "/srv/root",
            "--mount-ro",
            "/srv/root/own-trace",
            "--mount-rw",
            "/srv/root/own-report",
        ],
    );
    assert_eq!(
        args.sandbox_overrides.blacklist,
        vec![PathBuf::from("/srv/root")]
    );
    assert_eq!(args.mount_ro, vec![PathBuf::from("/srv/root/own-trace")]);

    let problem = |linux: bool, mode, blacklist: &[&str], mount_ro: &[&str]| {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        sandbox_path_classes_problem(linux, mode, &paths(blacklist), &paths(mount_ro))
    };
    assert_eq!(
        problem(true, Static, &["/srv/root"], &["/srv/root/own-trace"]),
        None
    );
    assert_eq!(
        problem(false, Dynamic, &[], &[]),
        None,
        "nothing asked, nothing refused"
    );
    assert_eq!(
        problem(true, Dynamic, &[], &["/srv/root/own-trace"]),
        None,
        "a read-only bind works in both postures"
    );
    for (linux, mode, blacklist, mount_ro, expected) in [
        (false, Static, &["/srv/root"][..], &[][..], "Linux sandbox"),
        (false, Static, &[][..], &["/srv/x"][..], "Linux sandbox"),
        (true, Dynamic, &["/srv/root"][..], &[][..], "static posture"),
        (
            true,
            Static,
            &["~/.ssh"][..],
            &[][..],
            "not an absolute path",
        ),
        (true, Static, &[][..], &["/srv/root/../etc"][..], "'..'"),
        (true, Static, &["/"][..], &[][..], "root directory"),
    ] {
        let refused = problem(linux, mode, blacklist, mount_ro).unwrap_or_else(|| {
            panic!("{blacklist:?} {mount_ro:?} on linux={linux} {mode:?} was accepted")
        });
        assert!(refused.contains(expected), "{refused}");
    }
}

/// What `ah agent start`'s Linux sandbox binds read-only: the granted data
/// sources, the workspace under `--read-only-workspace`, and every `--mount-ro`
/// path (a REST task's `ro-paths`), each once, in that order.
#[test]
#[serial_test::parallel(env)]
fn the_sandbox_binds_the_data_sources_the_read_only_workspace_and_every_mount_ro_path_read_only() {
    let data = vec![PathBuf::from("/srv/data")];
    let mount_ro = vec![
        PathBuf::from("/srv/traces/own"),
        PathBuf::from("/srv/manuals"),
    ];
    let workspace = std::path::Path::new("/ws");
    assert_eq!(
        sandbox_read_only_paths(&data, Some(workspace), &mount_ro),
        vec![
            PathBuf::from("/srv/data"),
            PathBuf::from("/ws"),
            PathBuf::from("/srv/traces/own"),
            PathBuf::from("/srv/manuals")
        ]
    );
    assert_eq!(
        sandbox_read_only_paths(&[], None, &mount_ro),
        mount_ro,
        "--mount-ro alone"
    );
    assert_eq!(
        sandbox_read_only_paths(&data, None, &[]),
        data,
        "no --mount-ro, as before"
    );
}

/// `ah agent start` hands the proxy the re-arm bounds the session's
/// repository configures (`[notifications] monitor-rearm-min-interval` and
/// `monitor-rearm-max`, `specs/Configuration.md` § "`[notifications]`
/// Section"), resolved through the real configuration loader from real
/// files: the defaults when no layer sets them, a repository's values over
/// the user's, and the defaults when the key holds `ah task`'s scalar toggle
/// instead of the table (also over a lower layer's table) or the
/// configuration does not load at all. A malformed value follows the `slow-threshold` rule
/// (operator ruling 2026-11-29): it is reported against the layer that set
/// it rather than silently replaced, so the launch is refused with an error
/// naming the key and that layer, and a typo never restores the default
/// while the file says otherwise — also when a higher layer overrides it, and
/// when the value's type is one the schema rejects (which drops the layer).
#[test]
#[serial_test::serial(env)]
fn the_launch_resolves_the_monitor_rearm_bounds_from_the_repository_config() {
    use ah_domain_types::monitor_bootstrap::MonitorRearmBounds;
    let _env = crate::test_env::EnvSnapshot::take();
    let ah_home = tempfile::TempDir::new().expect("ah home");
    let repo = tempfile::TempDir::new().expect("repo");
    std::env::set_var("AH_HOME", ah_home.path());
    for (key, _) in std::env::vars() {
        if key.starts_with("AH_NOTIFICATIONS") {
            std::env::remove_var(key);
        }
    }
    let repo_config = repo.path().join(".agents").join("config.toml");
    std::fs::create_dir_all(repo_config.parent().expect("parent")).expect("mkdir");
    let repo_root = repo.path().to_str().expect("utf-8 path");
    let bounds_for = |user: &str, repository: &str| {
        std::fs::write(ah_home.path().join("config.toml"), user).expect("user config");
        std::fs::write(&repo_config, repository).expect("repo config");
        configured_monitor_rearm_bounds(Some(repo_root))
    };
    let refusal_for = |user: &str, repository: &str| match bounds_for(user, repository) {
        Ok(bounds) => panic!("a malformed value must refuse the launch, got {bounds:?}"),
        Err(error) => format!("{error:#}"),
    };

    assert_eq!(
        bounds_for("", "").expect("no layer sets them"),
        MonitorRearmBounds::default()
    );
    assert_eq!(
        bounds_for(
            "[notifications]\nmonitor-rearm-max = 9\nmonitor-rearm-min-interval = \"1h\"\n",
            "[notifications]\nmonitor-rearm-max = 3\nmonitor-rearm-min-interval = \"90s\"\n",
        )
        .expect("valid values"),
        MonitorRearmBounds {
            min_interval_secs: 90,
            max: 3
        },
        "the repository's values win over the user's"
    );
    assert_eq!(
        bounds_for(
            "",
            "[notifications]\nmonitor-rearm-max = \"0\"\nmonitor-rearm-min-interval = 0\n"
        )
        .expect("zero is honoured"),
        MonitorRearmBounds {
            min_interval_secs: 0,
            max: 0
        },
        "a maximum of 0 turns re-arm off, and an interval of 0 leaves the other bounds"
    );

    let interval = refusal_for(
        "",
        "[notifications]\nmonitor-rearm-max = 0\nmonitor-rearm-min-interval = \"5 min\"\n",
    );
    assert!(
        interval.contains("[notifications] monitor-rearm-min-interval")
            && interval.contains("the repo configuration layer")
            && interval.contains("5 min"),
        "the refusal names the key, the layer that set it and the value: {interval}"
    );
    let max = refusal_for("[notifications]\nmonitor-rearm-max = \"-1\"\n", "");
    assert!(
        max.contains("[notifications] monitor-rearm-max")
            && max.contains("the user configuration layer"),
        "the refusal names the key and the layer that set it: {max}"
    );
    let overridden = refusal_for(
        "[notifications]\nmonitor-rearm-max = \"many\"\n",
        "[notifications]\nmonitor-rearm-max = 4\n",
    );
    assert!(
        overridden.contains("the user configuration layer"),
        "a malformed value is reported even where a higher layer overrides it: {overridden}"
    );
    // A value of a type the schema rejects drops its whole layer in
    // config-core, so it never reaches the provenance; it is still refused.
    for (repository, key) in [
        (
            "[notifications]\nmonitor-rearm-max = -3\n",
            "[notifications] monitor-rearm-max",
        ),
        (
            "[notifications]\nmonitor-rearm-max = true\n",
            "[notifications] monitor-rearm-max",
        ),
        (
            "[notifications]\nmonitor-rearm-min-interval = 1.5\n",
            "[notifications] monitor-rearm-min-interval",
        ),
    ] {
        let refusal = refusal_for("", repository);
        assert!(
            refusal.contains(key) && refusal.contains("the repo configuration layer"),
            "a value the schema rejects is refused naming the key and the layer: {refusal}"
        );
    }

    assert_eq!(
        bounds_for(
            "[notifications]\nmonitor-rearm-max = 5\n",
            "notifications = true\n"
        )
        .expect("the toggle is not the table"),
        MonitorRearmBounds::default(),
        "ah task's scalar toggle, winning over the user's table, is not the [notifications] table"
    );
    assert_eq!(
        bounds_for("", "notifications = \"no\"\n").expect("not a malformed re-arm value"),
        MonitorRearmBounds::default(),
        "a configuration that does not load (the string toggle fails ah-cli's typed \
         configuration) keeps the defaults rather than refusing the launch"
    );
}

/// What the REST server's automatic per-event snapshots do once an ACP launch
/// has recorded its workspace, read back by a restarted server
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots are
/// opt-in"; issues/2026-11-29-the-acp-launch-path-records-its-resolved-provider-which-opts-an-auto-launch-into-rest-per-event-snapshots.org).
/// The server snapshots only a session it created itself from a request, and
/// only when the record says `on`; every launch that records its own
/// workspace snapshots through its own hook.
///
/// - A REST session the server created from a request naming a provider
///   (recorded `on`), whose agent the executor launches with
///   `--continuous-snapshots off`, keeps the server's per-event snapshots
///   after the agent has recorded its AgentHarborFS workspace, both in the
///   server that created it and in a fresh store (a restarted server, nothing
///   cached).
/// - A direct ACP launch in place that opted in (`--fs-snapshots zfs`, recorded
///   `on`) takes none from the server.
/// - A direct `auto` ACP launch that resolved to ZFS records `zfs` and `off`,
///   and takes none.
///
/// Real `RunSessions` writes into a real SQLite database, which the REST
/// server's own `DatabaseSessionStore` created the REST session in and reads
/// back. Nothing is mocked.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_acp_launch_record_keeps_the_rest_opt_in_and_records_its_own_off() {
    use ah_rest_server::models::SessionStore as _;
    let _env = crate::test_env::EnvSnapshot::take();
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    assert_eq!(
        crate::continuous_snapshots::configured_fs_snapshots(),
        None,
        "this test assumes no configured fs-snapshots selector in the unit-test process"
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon.sqlite");

    async fn server_store(path: &Path) -> ah_rest_server::models::DatabaseSessionStore {
        let db = ah_local_db::Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default())
            .await
            .unwrap();
        ah_rest_server::models::DatabaseSessionStore::new(std::sync::Arc::new(db))
    }
    async fn server_snapshots(
        store: &ah_rest_server::models::DatabaseSessionStore,
        session_id: &str,
    ) -> (
        ah_rest_api_contract::WorkspaceInfo,
        Option<ah_fs_snapshots::SnapshotProviderKind>,
    ) {
        let internal = store
            .get_session(session_id)
            .await
            .unwrap()
            .expect("the server reads the session");
        let provider = ah_rest_server::auto_snapshot::session_snapshot_provider(
            &internal.session,
            internal.creator(),
        );
        (internal.session.workspace, provider)
    }

    // A REST session the server creates from a request naming
    // `agentharborfs`: recorded `on`, created from a request.
    let request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(serde_json::json!({
            "prompt": "a REST session",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [serde_json::to_value(ah_domain_types::AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Acp,
                    version: "latest".to_string(),
                },
                model: "default".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            })
            .unwrap()],
            "output": serde_json::to_value(ah_rest_api_contract::OutputConfig::default()).unwrap(),
            "working_copy_mode": "agentharborfs",
            "workspace_path": "/w/repo",
        }))
        .expect("a task request");
    let server = server_store(&path).await;
    let rest_id = server
        .create_session(&request)
        .await
        .expect("the server creates the session")
        .pop()
        .expect("a session id");
    let (_, before) = server_snapshots(&server, &rest_id).await;
    assert_eq!(
        before,
        Some(ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs),
        "vacuity: before its agent records anything the server snapshots the session"
    );
    let executor_launch = Wrapper::parse_from([
        "cmd",
        "--agent",
        "acp",
        "--fs-snapshots",
        "agentharborfs",
        "--continuous-snapshots",
        "off",
    ])
    .args;
    let handed = PreparedWorkspace {
        exec_path: PathBuf::from("/run/user/1000/agentharborfs-d2d91b8d/branches/b1"),
        working_copy: WorkingCopyMode::CowOverlay,
        provider: ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs,
        cleanup_token: "agentharborfs:fuse:b1:/run/user/1000/agentharborfs-d2d91b8d".to_string(),
    };
    let record = executor_launch.acp_workspace_record(&handed);
    assert_eq!(record.continuous_snapshots, None, "{record:?}");
    let runs = crate::run_sessions::RunSessions::with_database_path(&path, &rest_id)
        .await
        .expect("a session database");
    runs.record_workspace(&record).await;
    let restarted = server_store(&path).await;
    for (when, store) in [
        ("the server that created it", &server),
        ("a restarted server", &restarted),
    ] {
        let (workspace, provider) = server_snapshots(store, &rest_id).await;
        if std::ptr::eq(store, &restarted) {
            assert_eq!(
                workspace.mount_path,
                handed.exec_path.to_string_lossy(),
                "{when}: the agent's record is what is read: {workspace:?}"
            );
        }
        assert!(
            workspace.continuous_snapshots_on(),
            "{when}: the server's opt-in survives the agent's record: {workspace:?}"
        );
        assert_eq!(
            provider,
            Some(ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs),
            "{when}: the server keeps snapshotting the REST session: {workspace:?}"
        );
    }

    // Direct ACP launches: a launcher registered the row and the launch
    // recorded its own workspace.
    let in_place = PreparedWorkspace {
        exec_path: PathBuf::from("/w/repo"),
        working_copy: WorkingCopyMode::InPlace,
        provider: ah_fs_snapshots::SnapshotProviderKind::Zfs,
        cleanup_token: "zfs:inplace:/w/repo".to_string(),
    };
    let zfs = PreparedWorkspace {
        exec_path: PathBuf::from("/w/repo"),
        working_copy: WorkingCopyMode::CowOverlay,
        provider: ah_fs_snapshots::SnapshotProviderKind::Zfs,
        cleanup_token: "zfs:branch:pool/w-ah_branch_x".to_string(),
    };
    for (direct_id, flags, handed, provider, opt_in) in [
        (
            "acp-record-direct-in-place-on",
            &["--working-copy", "in-place", "--fs-snapshots", "zfs"][..],
            &in_place,
            "in_place",
            ah_rest_api_contract::ContinuousSnapshots::On,
        ),
        (
            "acp-record-direct-auto",
            &["--fs-snapshots", "auto"][..],
            &zfs,
            "zfs",
            ah_rest_api_contract::ContinuousSnapshots::Off,
        ),
    ] {
        let runs = crate::run_sessions::RunSessions::with_database_path(&path, direct_id)
            .await
            .expect("a session database");
        runs.register_run("direct launch", dir.path(), AgentSoftware::Acp, &[]).await;
        let mut argv = vec!["cmd", "--agent", "acp"];
        argv.extend(flags);
        let direct_launch = Wrapper::parse_from(argv).args;
        runs.record_workspace(&direct_launch.acp_workspace_record(handed)).await;
        let (workspace, server_provider) =
            server_snapshots(&server_store(&path).await, direct_id).await;
        assert_eq!(
            workspace.snapshot_provider, provider,
            "{direct_id}: {workspace:?}"
        );
        assert_eq!(
            workspace.continuous_snapshots,
            Some(opt_in),
            "{direct_id}: the launch's own decision: {workspace:?}"
        );
        assert_eq!(
            server_provider, None,
            "{direct_id}: the server takes no per-event snapshots of a launch's session"
        );
    }
}

/// A seeded launch (`ah session new --seed-from`, `crate::session_seed`)
/// composes its role and task into its first turn, as a fresh launch does,
/// although it resumes a session file: the seed carries only the parent's
/// history. A plain continuation over the same file (no seed directory)
/// keeps its prompt as given, because its restored session already holds
/// its first turn. Codex has no system-prompt channel, so the role rides
/// the first turn, which makes the composition visible in the prompt.
///
/// @tag ah-cli
/// @tag unit
#[tokio::test]
#[serial_test::serial(env)]
async fn test_a_seeded_launch_composes_its_role_and_task_first_turn() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _profile = crate::test_env::TestUserProfile::enter();
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let work = tempfile::tempdir().unwrap();
    let cwd = dunce::canonicalize(work.path()).unwrap();
    let seed_dir = cwd.join(".ah-seed-test");
    let rollout = seed_dir
        .join("sessions/2026/11/29")
        .join("rollout-2026-11-29T00-00-00-0199f1c2-0000-7000-8000-000000000002.jsonl");
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    std::fs::write(&rollout, b"{}\n").unwrap();
    let parse = || {
        Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--home-isolation",
            "host",
            "--role",
            "reviewer",
            "--prompt",
            "SEED-TASK",
            "--cwd",
            cwd.to_str().unwrap(),
            "--resume-session-file",
            rollout.to_str().unwrap(),
        ])
        .args
    };

    let mut seeded = parse();
    seeded.seed_dir = Some(seed_dir.clone());
    let expected = seeded
        .resolve_prompt_snapshot()
        .unwrap()
        .expect("the reviewer role resolves")
        .compose_first_turn_for(AgentSoftware::Codex, "SEED-TASK")
        .unwrap();
    assert_ne!(expected, "SEED-TASK", "the role rides Codex's first turn");
    let config = seeded
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    assert_eq!(config.prompt.as_deref(), Some(expected.as_str()));
    assert!(config.prompt.as_deref().unwrap().contains("Adversarial Code Reviewer"));
    assert!(
        config.resumed_session_file.is_some(),
        "the seed is still carried"
    );

    // Negative control: a continuation over the same file is unchanged.
    let continuation = parse();
    let config = continuation
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    assert_eq!(config.prompt.as_deref(), Some("SEED-TASK"));
}

/// Operator ruling 2026-12-07: a sandboxed host-home launch takes `--account`
/// and projects the account as an unsandboxed one does. Claude's accounts
/// reach Claude Code in the environment (Agent Harbor reads the projected
/// file before the sandbox starts); a Codex login is read from its projection
/// home, which is the one directory of the projection root the sandbox
/// exposes, writable. The launcher releases the home when the agent exits.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_sandboxed_host_home_launch_projects_its_account() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("sandboxed-host-home-account");
    let fixture = Hl5Fixture::new().await;
    let before = fixture.host_agent_state();
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let sandboxed = |agent: AgentSoftware, account: &str| {
        let mut args = Wrapper::parse_from([
            "cmd".to_string(),
            "--agent".to_string(),
            agent.cli_arg().to_string(),
            "--home-isolation".to_string(),
            "host".to_string(),
            "--working-copy".to_string(),
            "in-place".to_string(),
            "--cwd".to_string(),
            fixture.work.path().to_string_lossy().into_owned(),
            "--prompt".to_string(),
            "hello".to_string(),
            "--non-interactive".to_string(),
            "--account".to_string(),
            account.to_string(),
        ])
        .args;
        set_test_sandbox(&mut args, "local");
        assert!(args.sandboxed());
        args
    };
    for (agent, account, carrier, value) in [
        (
            AgentSoftware::Claude,
            "hl5-claude-setup",
            "CLAUDE_CODE_OAUTH_TOKEN",
            HL5_CLAUDE_SETUP_TOKEN,
        ),
        (
            AgentSoftware::Claude,
            "hl5-claude-oauth",
            "ANTHROPIC_AUTH_TOKEN",
            HL5_CLAUDE_OAUTH_TOKEN,
        ),
    ] {
        let args = sandboxed(agent, account);
        let resolved = args.resolve_credentials(None).await.expect("credentials resolve");
        let config = args
            .build_agent_config(agent, &resolved)
            .await
            .unwrap_or_else(|error| panic!("{account}: projected in the sandbox: {error:#}"));
        let cmd = ah_agents::agent_by_name(agent.cli_arg())
            .expect("adapter")
            .prepare_launch(config)
            .await
            .unwrap_or_else(|error| panic!("{account}: launch prepares: {error}"));
        assert_eq!(
            hl5_effective_env(&cmd, carrier).as_deref(),
            Some(value),
            "{account}"
        );
        AgentStartArgs::release_host_home_projections_of_this_process().await;
        assert!(fixture.projection_homes().is_empty(), "{account}: released");
    }

    let args = sandboxed(AgentSoftware::Codex, "hl5-codex-chatgpt");
    let resolved = args.resolve_credentials(None).await.expect("credentials resolve");
    let config = args
        .build_agent_config(AgentSoftware::Codex, &resolved)
        .await
        .unwrap_or_else(|error| panic!("codex: projected in the sandbox: {error:#}"));
    let homes = fixture.projection_homes();
    assert_eq!(homes.len(), 1, "one projection home: {homes:?}");
    let codex_home = config
        .env_vars
        .iter()
        .find(|(key, _)| key == "CODEX_HOME")
        .map(|(_, value)| PathBuf::from(value))
        .expect("CODEX_HOME names the projection");
    assert!(
        codex_home.starts_with(&homes[0]),
        "{codex_home:?} in {homes:?}"
    );
    let exposure = host_home_projection::sandbox_projection_exposure()
        .expect("a sandboxed launch holding a projection exposes it");
    assert_eq!(exposure.hidden_root, fixture.projection_root());
    assert_eq!(
        exposure
            .writable_homes
            .iter()
            .map(|h| h.canonicalize().unwrap())
            .collect::<Vec<_>>(),
        vec![homes[0].canonicalize().unwrap()],
        "only this launch's home is exposed"
    );
    AgentStartArgs::release_host_home_projections_of_this_process().await;
    assert!(fixture.projection_homes().is_empty(), "codex: released");
    assert!(host_home_projection::sandbox_projection_exposure().is_none());
    assert!(
        hl5_changed_paths(&before, &fixture.host_agent_state()).is_empty(),
        "the caller's native agent paths changed"
    );
}

/// Without `--account`, a sandboxed host-home launch chooses among the
/// agent's stored accounts by the policy, as an unsandboxed one does
/// (operator ruling 2026-12-07), instead of keeping the agent's own login.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_sandboxed_host_home_launch_chooses_a_stored_account() {
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("sandboxed-host-home-choice");
    let fixture = Hl5Fixture::with_accounts(
        hl5_accounts()
            .into_iter()
            .filter(|(name, _, _)| *name == "hl5-claude-oauth")
            .collect(),
        &[],
    )
    .await;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut args = Wrapper::parse_from([
        "cmd",
        "--agent",
        "claude",
        "--home-isolation",
        "host",
        "--working-copy",
        "in-place",
        "--cwd",
        fixture.work.path().to_str().expect("utf-8"),
        "--prompt",
        "hello",
        "--non-interactive",
    ])
    .args;
    set_test_sandbox(&mut args, "local");
    let resolved = args.resolve_credentials(None).await.expect("credentials resolve");
    let ResolvedCredentials::Account(chosen) = &resolved else {
        panic!("the sandboxed launch chooses a stored account, not the agent's own login");
    };
    assert_eq!(chosen.name, "hl5-claude-oauth");
    let config = args
        .build_agent_config(AgentSoftware::Claude, &resolved)
        .await
        .unwrap_or_else(|error| panic!("the chosen account is projected: {error:#}"));
    let cmd = ah_agents::agent_by_name("claude")
        .expect("adapter")
        .prepare_launch(config)
        .await
        .expect("launch prepares");
    assert_eq!(
        hl5_effective_env(&cmd, "ANTHROPIC_AUTH_TOKEN").as_deref(),
        Some(HL5_CLAUDE_OAUTH_TOKEN)
    );
    AgentStartArgs::release_host_home_projections_of_this_process().await;
}

/// The seeded Manager launch chooses its one account before S starts, by the
/// policy a host-home launch of Claude Code uses (operator ruling
/// 2026-12-07): a setup token or a claude.ai login alike; without a stored
/// Claude account it pins none.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_seeded_launch_chooses_one_account_it_can_carry() {
    use crate::agent::launch_credentials::{SeededLaunchAccount, choose_seeded_launch_account};
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("seeded-launch-account");
    let only = |name: &'static str| {
        hl5_accounts()
            .into_iter()
            .filter(move |(account, _, _)| *account == name)
            .collect()
    };
    {
        for name in ["hl5-claude-setup", "hl5-claude-oauth"] {
            let fixture = Hl5Fixture::with_accounts(only(name), &[]).await;
            assert_eq!(
                choose_seeded_launch_account(fixture.work.path(), None).await.expect("chooses"),
                SeededLaunchAccount::Chosen(name.into())
            );
        }
    }
    {
        let fixture = Hl5Fixture::with_accounts(only("hl5-codex-chatgpt"), &[]).await;
        assert_eq!(
            choose_seeded_launch_account(fixture.work.path(), None).await.expect("chooses"),
            SeededLaunchAccount::NoStoredAccount
        );
    }
}

/// Every agent gets a managed home of its own: no two agents share
/// `$AH_HOME/agents/<name>`, and none lands in a catch-all directory. Amp and
/// Qwen Code once shared `agents/unknown`, so one agent's delivered
/// configuration and login landed in the other's home
/// (`issues/2026-12-08-amp-and-qwen-share-the-managed-home-agents-unknown.org`;
/// `specs/Shared-Agent-Configuration/README.md` § "Delivery", rule 2).
#[test]
fn every_agent_has_a_distinct_managed_home() {
    let root = std::path::Path::new("/ah-home");
    let mut seen = std::collections::HashMap::new();
    for agent in AgentSoftware::all() {
        let home = AgentStartArgs::managed_agent_home_path(root, *agent);
        assert_eq!(
            home.parent(),
            Some(root.join("agents").as_path()),
            "{agent:?}: {home:?}"
        );
        assert_ne!(
            home.file_name().and_then(|name| name.to_str()),
            Some("unknown"),
            "{agent:?} has no home of its own"
        );
        if let Some(other) = seen.insert(home.clone(), *agent) {
            panic!(
                "{agent:?} and {other:?} share the managed home {}",
                home.display()
            );
        }
    }
    // The homes already on disk keep their names.
    for (agent, name) in [
        (AgentSoftware::Claude, "claude"),
        (AgentSoftware::CursorCli, "cursor-cli"),
        (AgentSoftware::AntiGravity, "agy"),
        (AgentSoftware::MinimaxCode, "minimax-code"),
        (AgentSoftware::Amp, "amp"),
        (AgentSoftware::Qwen, "qwen"),
    ] {
        assert_eq!(AgentStartArgs::managed_agent_home_name(agent), name);
    }
    assert!(seen.len() >= 20, "every variant is covered: {}", seen.len());
}

/// The seeded Manager launch's up-front choice skips an account the operator
/// disabled (`ah credentials disable`, MAS-AREQ8), whichever of two Claude
/// accounts it is; with only a disabled account it pins none (step-0 smoke
/// 7, 2026-12-08: the launch chose a disabled account twice).
#[tokio::test]
#[serial_test::serial(env)]
async fn the_seeded_launch_never_chooses_a_disabled_account() {
    use crate::agent::launch_credentials::{SeededLaunchAccount, choose_seeded_launch_account};
    use ah_credentials::standing::{StandingChange, StandingSource, StandingState, set_standing};
    let _env = crate::test_env::EnvSnapshot::take();
    let _log = create_test_log("seeded-launch-disabled-account");
    let claude: Vec<_> = hl5_accounts()
        .into_iter()
        .filter(|(_, agent, _)| *agent == AgentSoftware::Claude)
        .collect();
    let disable = |name: &'static str| async move {
        set_standing(
            &ah_credentials::CredentialsConfig::default(),
            name,
            AgentSoftware::Claude,
            StandingChange {
                state: StandingState::Disabled,
                detail: "organization refuses subscription access".into(),
                source: StandingSource::Operator,
                actor: "test/operator".into(),
            },
            1_765_152_000_000,
        )
        .await
        .expect("disable the account");
    };
    for (disabled, other) in [
        ("hl5-claude-setup", "hl5-claude-oauth"),
        ("hl5-claude-oauth", "hl5-claude-setup"),
    ] {
        let fixture = Hl5Fixture::with_accounts(claude.clone(), &[]).await;
        disable(disabled).await;
        assert_eq!(
            choose_seeded_launch_account(fixture.work.path(), None).await.expect("chooses"),
            SeededLaunchAccount::Chosen(other.into()),
            "with {disabled} disabled"
        );
    }
    let only: Vec<_> =
        claude.iter().filter(|(n, _, _)| *n == "hl5-claude-setup").cloned().collect();
    let fixture = Hl5Fixture::with_accounts(only, &[]).await;
    disable("hl5-claude-setup").await;
    assert_eq!(
        choose_seeded_launch_account(fixture.work.path(), None).await.expect("chooses"),
        SeededLaunchAccount::NoStoredAccount
    );
}

/// SAC-M8 (operator decision, 2026-12-09; Commands.md "A command as the
/// launch prompt"): a headless launch whose prompt names a delivered command
/// reports it `partial` exactly when the first turn the launch composes
/// carries the session preamble in front of the line. Claude Code has a
/// system-prompt channel, so its headless turn is the line alone and the
/// command stays `delivered`; Codex and Gemini CLI have none, so the
/// preamble precedes the line and the command is `partial`. The compositions
/// are the launch's own (`build_agent_config`), not restated.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_headless_command_prompt_is_partial_only_behind_the_preamble() {
    use ah_agents::agent_config::report::{LaunchReport, ReportLine, ReportResult};
    let _env = crate::test_env::EnvSnapshot::take();
    let _profile = crate::test_env::TestUserProfile::enter();
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    const TYPED: &str = "/review src/lib.rs";
    for (agent, name, expected) in [
        (AgentSoftware::Claude, "claude", ReportResult::Delivered),
        (AgentSoftware::Codex, "codex", ReportResult::Partial),
        (AgentSoftware::Gemini, "gemini", ReportResult::Partial),
    ] {
        let args = Wrapper::parse_from([
            "cmd",
            "--agent",
            name,
            "--prompt",
            TYPED,
            "--non-interactive",
        ])
        .args;
        assert!(args.launch_is_one_shot(agent), "{name}: headless");
        let config = args
            .build_agent_config(agent, &ResolvedCredentials::EnvironmentFallback)
            .await
            .unwrap();
        let mut report = LaunchReport::new(name, None);
        report.push(ReportLine {
            key: "agent-config.commands.review".into(),
            kind: "command".into(),
            name: "review".into(),
            result: ReportResult::Delivered,
            detail: "written".into(),
            native_name: Some("/review".into()),
            layer: "user layer".into(),
            required: false,
        });
        crate::agent_config_launch::report_headless_command_prompt(
            &mut report,
            TYPED,
            config.prompt.as_deref(),
            false,
        );
        assert_eq!(
            report.lines[0].result, expected,
            "{name}: first turn {:?}",
            config.prompt
        );
    }
}

/// SAC-M8 (operator decision, 2026-12-09; `specs/Configuration.md` § "The
/// launch prompt of an `assembly` launch"): the launch that handed the
/// recorder its prompt tells it when the agent starts, with the token the
/// recorder handed it, so the prompt's hold starts then. A launch that handed
/// over nothing sends nothing.
#[tokio::test]
async fn the_recorder_holding_the_launch_prompt_learns_when_the_agent_starts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = tmp.path().join("recorder.sock");
    let (server, mut commands) = ah_recorder::ipc::IpcServer::start(
        ah_recorder::ipc::IpcServerConfig {
            socket_path: socket.clone(),
            daemon_spawner: None,
        },
        std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
    )
    .await
    .expect("start the recorder's IPC server");
    let recorder = tokio::spawn(async move {
        let mut tokens = Vec::new();
        while let Some(command) = commands.recv().await {
            match command {
                ah_recorder::ipc::IpcCommand::LaunchPromptAgentStarted { token, response_tx } => {
                    tokens.push(token);
                    let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, 0));
                }
                ah_recorder::ipc::IpcCommand::Shutdown => break,
                other => panic!("unexpected request {other:?}"),
            }
        }
        tokens
    });
    report_agent_start_to_recorder(None).await;
    report_agent_start_to_recorder(Some(&(socket.clone(), "token-1".to_string()))).await;
    server.shutdown().await;
    assert_eq!(
        recorder.await.expect("recorder task"),
        vec!["token-1".to_string()]
    );
}

/// SAC-M8 (`specs/Configuration.md` § "The launch prompt of an `assembly`
/// launch"): which launches have their prompt typed as a user message of its
/// own after the session preamble's turn.
///
/// The first turn without the prompt is offered only for an interactive
/// launch with a prompt, of an agent with no system-prompt channel: it is
/// the composed turn with the prompt taken off its end. A headless launch, an
/// empty start (whose preamble rides its first follow-up, delivered once) and
/// Claude Code (a channel) are offered none. The recorder can type it only
/// where the agent's TUI contract is verified for the version it reports, and
/// hooks it needs installed only in a managed home; and a turn that does not
/// end with the prompt on a line of its own is never split.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_launch_prompt_is_typed_only_where_the_recorder_sees_the_first_turn_end() {
    use ah_agents::notification_capability::{TuiTurnSignal, TurnHookFormat};
    let _env = crate::test_env::EnvSnapshot::take();
    let _profile = crate::test_env::TestUserProfile::enter();
    use super::super::account_resolution::ResolvedCredentials;
    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let parse = |extra: &[&str]| {
        let mut argv = vec!["cmd"];
        argv.extend_from_slice(extra);
        Wrapper::parse_from(argv).args
    };
    const TYPED: &str = "/review src/lib.rs";
    const HEADING: &str = "# Agent Harbor Environment System Instructions";

    // An interactive launch with a prompt: the composed turn without it.
    let typed = parse(&["--agent", "codex", "--prompt", TYPED]);
    let config = typed
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    let composed = config.prompt.clone().expect("the composed first turn");
    let first_turn = typed
        .first_turn_before_typed_launch_prompt(AgentSoftware::Codex, &config, false)
        .unwrap()
        .expect("an interactive launch with a prompt types it");
    assert!(first_turn.starts_with(HEADING), "{first_turn}");
    assert!(!first_turn.contains(TYPED), "{first_turn}");
    assert_eq!(composed, format!("{first_turn}\n\n{TYPED}"));
    // Headless: nothing to type into.
    assert_eq!(
        typed
            .first_turn_before_typed_launch_prompt(AgentSoftware::Codex, &config, true)
            .unwrap(),
        None,
        "a headless launch keeps its prompt in its one turn"
    );

    // An empty start: no first turn, and its first follow-up carries the
    // preamble.
    let empty = parse(&["--agent", "codex"]);
    let config = empty
        .build_agent_config(
            AgentSoftware::Codex,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    assert_eq!(
        empty
            .first_turn_before_typed_launch_prompt(AgentSoftware::Codex, &config, false)
            .unwrap(),
        None
    );
    assert!(
        empty
            .role_preamble_for_first_follow_up()
            .unwrap()
            .is_some_and(|preamble| preamble.starts_with(HEADING)),
        "the first follow-up carries the preamble"
    );

    // Claude Code has a system-prompt channel: its first turn is the prompt.
    let claude = parse(&["--agent", "claude", "--prompt", TYPED]);
    let config = claude
        .build_agent_config(
            AgentSoftware::Claude,
            &ResolvedCredentials::EnvironmentFallback,
        )
        .await
        .unwrap();
    assert_eq!(config.prompt.as_deref(), Some(TYPED));
    assert_eq!(
        claude
            .first_turn_before_typed_launch_prompt(AgentSoftware::Claude, &config, false)
            .unwrap(),
        None
    );

    // The recorder sees the first turn end only under a verified contract.
    assert_eq!(
        launch_prompt_turn_signal(AgentSoftware::Copilot, Some("1.0.40"), true),
        Ok(TuiTurnSignal::Install(TurnHookFormat::Copilot))
    );
    assert_eq!(
        launch_prompt_turn_signal(AgentSoftware::Copilot, Some("1.0.105"), true),
        Ok(TuiTurnSignal::Install(TurnHookFormat::Copilot)),
        "the highest verified version (measured in SAC-M8 against the stand-in)"
    );
    assert!(
        launch_prompt_turn_signal(AgentSoftware::Copilot, Some("1.0.106"), true).is_err(),
        "a version outside the verified range"
    );
    assert!(
        launch_prompt_turn_signal(AgentSoftware::Copilot, None, true).is_err(),
        "an unknown version"
    );
    assert!(
        launch_prompt_turn_signal(AgentSoftware::Copilot, Some("1.0.40"), false).is_err(),
        "installed hooks need a managed home"
    );
    assert_eq!(
        launch_prompt_turn_signal(AgentSoftware::Codex, Some("0.162.1"), false),
        Ok(TuiTurnSignal::NotNeeded),
        "Codex's boundary needs no installed hook"
    );
    assert!(
        launch_prompt_turn_signal(AgentSoftware::Amp, Some("0.0.1794369644"), true).is_err(),
        "no contract for Amp"
    );
    // Grok Build's turn signal is its installed hooks, verified from 1.0.40
    // to the installed 1.0.77 (measured in SAC-M8: the recorder saw its first
    // turn end through them and typed the prompt as a turn of its own); a
    // later release is not verified, so it keeps the prompt behind the
    // preamble.
    assert_eq!(
        launch_prompt_turn_signal(AgentSoftware::Grok, Some("1.0.52"), true),
        Ok(TuiTurnSignal::Install(TurnHookFormat::Grok))
    );
    assert_eq!(
        launch_prompt_turn_signal(AgentSoftware::Grok, Some("1.0.77"), true),
        Ok(TuiTurnSignal::Install(TurnHookFormat::Grok)),
        "Grok Build 1.0.77, the highest verified version"
    );
    assert!(
        launch_prompt_turn_signal(AgentSoftware::Grok, Some("1.0.78"), true).is_err(),
        "a Grok Build release after the verified range"
    );

    // Only a turn that ends with the prompt, on a line of its own, behind
    // something, is split; the broker's preambles join with one newline.
    assert_eq!(
        first_turn_without_launch_prompt(&format!("BASE\n\nTASK\n\n{TYPED}"), TYPED).as_deref(),
        Some("BASE\n\nTASK")
    );
    assert_eq!(
        first_turn_without_launch_prompt(&format!("SUDO\n{TYPED}"), TYPED).as_deref(),
        Some("SUDO")
    );
    assert_eq!(first_turn_without_launch_prompt(TYPED, TYPED), None);
    assert_eq!(
        first_turn_without_launch_prompt("BASE\n\nsomething else", TYPED),
        None
    );
    assert_eq!(
        first_turn_without_launch_prompt(&format!("BASE{TYPED}"), TYPED),
        None
    );
    assert_eq!(
        first_turn_without_launch_prompt(&format!("\n\n{TYPED}"), TYPED),
        None
    );
    assert_eq!(first_turn_without_launch_prompt("BASE\n\n", ""), None);
}

/// Under `AH_DAEMON_DB_DIRECT_OPEN=refuse`, while a daemon holds its instance
/// lock, the launch does not probe the daemon's database for writes (a
/// `BEGIN IMMEDIATE` on it): the agent's own monitor is taken as unable to
/// record, so the Active Proxy note is withheld, as when the probe fails.
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::serial(env)]
async fn under_refuse_the_monitor_write_probe_does_not_open_a_running_daemons_database() {
    let daemon = crate::daemon::direct_db_open::test_support::RefusingDaemon::start().await;
    let can_record = own_monitor_can_record(false, daemon.database()).await;
    daemon.assert_untouched("own_monitor_can_record");
    assert!(
        !can_record,
        "the agent's monitor may not write the daemon's database"
    );
}

/// Under `AH_DAEMON_DB_DIRECT_OPEN=refuse`, while a daemon holds its instance
/// lock, the check before the monitor bootstrap does not open the daemon's
/// database (the key probe, then a read-write pool): it cannot tell, and
/// leaves the bootstrap armed, as for a database this process cannot read.
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::serial(env)]
async fn under_refuse_the_monitor_bootstrap_check_does_not_open_a_running_daemons_database() {
    let daemon = crate::daemon::direct_db_open::test_support::RefusingDaemon::start().await;
    let binding = notification_hook_binding(
        Some("ses_unregistered"),
        Ok(daemon.database().to_path_buf()),
        "org_a",
    )
    .expect("bindable");
    let declined = bootstrapped_monitor_cannot_resolve(&binding).await;
    daemon.assert_untouched("bootstrapped_monitor_cannot_resolve");
    assert!(
        declined.is_none(),
        "the check cannot tell, so the bootstrap stays armed: {declined:?}"
    );
}

/// The session's own agent-config directory is bound only when it is
/// a real directory owned by this user, strictly inside the managed state root.
#[cfg(target_os = "linux")]
mod own_session_dir_bind {
    use super::own_session_dir_bindable;
    use std::os::unix::fs::symlink;

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let scratch = tempfile::tempdir().expect("scratch");
        let root = scratch.path().join("root");
        let sessions = root.join("agent-config").join("sessions");
        std::fs::create_dir_all(&sessions).expect("sessions dir");
        (scratch, root, sessions)
    }

    #[test]
    fn test_own_session_dir_is_bindable() {
        let (_scratch, root, sessions) = fixture();
        let dir = sessions.join("own");
        std::fs::create_dir(&dir).expect("session dir");
        assert_eq!(own_session_dir_bindable(&dir, Some(&root)), Ok(()));
    }

    #[test]
    fn test_symlinked_session_dir_is_refused() {
        let (_scratch, root, sessions) = fixture();
        let target = sessions.join("target");
        std::fs::create_dir(&target).expect("target dir");
        let link = sessions.join("linked");
        symlink(&target, &link).expect("symlink");
        let refused = own_session_dir_bindable(&link, Some(&root));
        assert!(
            refused.is_err(),
            "a symlinked session dir must be refused: {refused:?}"
        );
    }

    #[test]
    fn test_session_dir_through_a_link_out_of_the_root_is_refused() {
        let (scratch, root, _sessions) = fixture();
        let outside = scratch.path().join("outside").join("sessions").join("s");
        std::fs::create_dir_all(&outside).expect("outside dir");
        let config = root.join("agent-config");
        std::fs::remove_dir_all(&config).expect("drop agent-config");
        symlink(scratch.path().join("outside"), &config).expect("agent-config link");
        let dir = config.join("sessions").join("s");
        assert!(
            dir.is_dir(),
            "the fixture path reaches the outside directory"
        );
        let refused = own_session_dir_bindable(&dir, Some(&root));
        assert!(
            refused.is_err(),
            "a session dir outside the root must be refused: {refused:?}"
        );
    }

    #[test]
    fn test_foreign_owned_session_dir_is_refused() {
        // A directory owned by another user: `/` is root's. Under root the
        // case cannot be built without privileges this test does not take.
        if nix::unistd::geteuid().is_root() {
            return; // running as root: `/` is not foreign-owned
        }
        let refused =
            own_session_dir_bindable(std::path::Path::new("/"), Some(std::path::Path::new("/")));
        let reason = refused.expect_err("a foreign-owned directory must be refused");
        assert!(
            reason.contains("owned by uid"),
            "refused for its owner: {reason}"
        );
    }

    #[test]
    fn test_the_root_itself_is_refused() {
        let (_scratch, root, _sessions) = fixture();
        let refused = own_session_dir_bindable(&root, Some(&root));
        let reason = refused.expect_err("the root itself is never the session dir");
        assert!(
            reason.contains("strictly inside"),
            "refused as the root: {reason}"
        );
    }

    #[test]
    fn test_session_dir_under_a_linked_root_is_bindable() {
        // `~/.agent-harbor` may itself be a symlink to the real root.
        let (scratch, root, sessions) = fixture();
        std::fs::create_dir(sessions.join("own")).expect("session dir");
        let link = scratch.path().join("linked-root");
        symlink(&root, &link).expect("root link");
        let dir = link.join("agent-config").join("sessions").join("own");
        assert_eq!(own_session_dir_bindable(&dir, Some(&link)), Ok(()));
    }

    #[test]
    fn test_session_dir_without_a_root_is_refused() {
        let (_scratch, _root, sessions) = fixture();
        let dir = sessions.join("own");
        std::fs::create_dir(&dir).expect("session dir");
        assert!(own_session_dir_bindable(&dir, None).is_err());
    }
}

/// A host-home launch is refused when the agent's own directory lies in the
/// state the sandbox hides, and only then.
#[cfg(target_os = "linux")]
mod agent_directory_place {
    use super::state_root::agent_directory_in_state;
    use std::os::unix::fs::symlink;

    #[test]
    fn test_a_directory_leading_into_the_state_is_found() {
        let scratch = tempfile::tempdir().expect("scratch");
        let home = scratch.path().join("home");
        let root = home.join("ah");
        let inside = root.join("claude");
        std::fs::create_dir_all(&inside).expect("state dir");
        let linked = home.join(".claude");
        symlink(&inside, &linked).expect("agent link");
        let own = home.join(".codex");
        std::fs::create_dir(&own).expect("agent dir");
        let state = [root.clone()];
        let place = |dir: &std::path::Path, grants: &[std::path::PathBuf]| {
            agent_directory_in_state(&[dir.to_path_buf()], &home, &state, grants)
        };
        let found = Some((linked.clone(), root.clone()));
        assert_eq!(place(&linked, &[]), found);
        // A missing directory would be created below the link.
        let missing = linked.join("not-yet");
        assert_eq!(place(&missing, &[]), Some((missing.clone(), root.clone())));
        // A grant beside it, or one that holds the whole state, shows nothing
        // of it.
        assert_eq!(place(&linked, &[root.join("other"), home.clone()]), found);
        assert_eq!(
            place(&linked, std::slice::from_ref(&inside)),
            None,
            "granted"
        );
        assert_eq!(place(&own, &[]), None, "outside the state");
        assert_eq!(place(&home.join(".gemini"), &[]), None, "missing, outside");
        // The state root holds the home: it is not hidden whole.
        assert_eq!(
            agent_directory_in_state(&[linked], &home, &[scratch.path().to_path_buf()], &[]),
            None
        );
    }
}

/// A managed home is bound into the sandbox only at its own place below the
/// managed state root.
#[cfg(target_os = "linux")]
mod managed_home_place {
    use super::check_managed_home;
    use std::os::unix::fs::symlink;

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let scratch = tempfile::tempdir().expect("scratch");
        let root = scratch.path().join("root");
        std::fs::create_dir_all(root.join("agents").join("codex")).expect("agents dir");
        (scratch, root)
    }

    #[test]
    fn test_a_real_or_missing_home_is_accepted() {
        let (_scratch, root) = fixture();
        let home = root.join("agents").join("claude");
        check_managed_home(&home, Some(&root)).expect("a home the launch will create");
        std::fs::create_dir(&home).expect("home");
        check_managed_home(&home, Some(&root)).expect("a real home");
    }

    #[test]
    fn test_a_home_under_a_linked_root_is_accepted() {
        let (scratch, root) = fixture();
        let link = scratch.path().join("linked-root");
        symlink(&root, &link).expect("root link");
        check_managed_home(&link.join("agents").join("codex"), Some(&link))
            .expect("the root may be reached through a link");
    }

    #[test]
    fn test_a_linked_home_is_refused() {
        let (scratch, root) = fixture();
        let agents = root.join("agents");
        for (name, target) in [
            ("to-root", root.clone()),
            ("to-sibling", agents.join("codex")),
            ("dangling", scratch.path().join("missing")),
        ] {
            let home = agents.join(name);
            symlink(target, &home).expect("home link");
            let refused = check_managed_home(&home, Some(&root)).expect_err(name).to_string();
            assert!(
                refused.contains("must be a directory of its own"),
                "{refused}"
            );
        }
    }

    #[test]
    fn test_a_linked_agents_directory_is_refused() {
        let (scratch, root) = fixture();
        let elsewhere = scratch.path().join("elsewhere");
        std::fs::rename(root.join("agents"), &elsewhere).expect("move agents");
        symlink(&elsewhere, root.join("agents")).expect("agents link");
        let home = root.join("agents").join("codex");
        assert!(home.is_dir(), "the fixture path reaches a directory");
        check_managed_home(&home, Some(&root)).expect_err("agents/ is a link");
    }

    #[test]
    fn test_a_home_outside_the_root_is_refused() {
        let (scratch, root) = fixture();
        for (home, root) in [
            (scratch.path().to_path_buf(), Some(root.as_path())),
            (root.clone(), Some(root.as_path())),
            (root.join("..").join("x"), Some(root.as_path())),
            (root.join("agents").join("codex"), None),
        ] {
            check_managed_home(&home, root).expect_err("not strictly inside the root");
        }
    }
}
