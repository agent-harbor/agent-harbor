// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M4 — the `native-hook` tier is recorded in the
//! per-agent capability record with version pinning, and **a reported version
//! outside the verified range degrades rather than assuming the contract
//! holds** (`specs/Agent-Notification-Channel.md` § "Tiers" and § "Survey
//! results"; `milestones/2026-09-26-Agent-Notification-Channel.milestones.org`
//! M4).
//!
//! The assertions are made where the claim matters — on what each agent's
//! launcher actually installs: the Codex command line Agent Harbor builds, the
//! Gemini CLI `settings.json` it writes into the session home, the Cline hooks
//! directory it writes into. A degraded version must leave no notification
//! hook in any of them, while a verified version (the positive control that
//! keeps the negative assertions from passing vacuously) installs one.
//!
//! @tag notifications
//! @tag agent-notification-channel
//! @spec specs/Agent-Notification-Channel.md

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::AgentLaunchConfig;
use ah_agents::notification_capability::hook::install_cline_hook;
use ah_agents::notification_capability::{
    CLINE_AGENT_KEY, HookFormat, HookTier, NotificationHookLaunch, NotificationTier,
    VERIFIED_VERSIONS, notification_capability, notification_capability_for_key,
};
use ah_agents::traits::AgentExecutor;
use ah_core::AgentType;

/// Per-test log file: nothing printed on success, path and size on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-notification-tier-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            // A failing test names its log on stderr, the one place nextest
            // shows; the logging guideline's ban is for product code.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("test log: {} ({size} bytes)", self.path.display());
            }
        }
    }
}

const HOOK_MARKER: &str = "agent notification-hook";

fn verified_version(agent: &str) -> &'static str {
    VERIFIED_VERSIONS
        .iter()
        .find(|row| row.agent == agent)
        .map(|row| row.last)
        .expect("a verified row")
}

/// Versions that must never be treated as verified: just past each end of a
/// pinned range, a version the agent could plausibly report next, an
/// unparseable banner, and no version at all.
fn unverified_versions(agent: &str) -> Vec<Option<String>> {
    let row = VERIFIED_VERSIONS.iter().find(|row| row.agent == agent).expect("row");
    let first = semver::Version::parse(row.first).expect("first");
    let last = semver::Version::parse(row.last).expect("last");
    let below = if first.patch > 0 {
        semver::Version::new(first.major, first.minor, first.patch - 1)
    } else {
        semver::Version::new(first.major, first.minor.saturating_sub(1), 99)
    };
    let above = semver::Version::new(last.major, last.minor + 1, 0);
    vec![
        Some(below.to_string()),
        Some(above.to_string()),
        Some("not-a-version".to_string()),
        None,
    ]
}

fn launch(version: Option<String>) -> NotificationHookLaunch {
    NotificationHookLaunch::new("/opt/agent-harbor/bin/ah", version)
}

async fn codex_args(home: &Path, work: &Path, version: Option<String>) -> Vec<String> {
    let config = AgentLaunchConfig::new(home)
        .working_dir(work)
        .api_key("test-key")
        .copy_credentials(false)
        .interactive(false)
        .notification_hook(launch(version));
    let cmd = ah_agents::codex().prepare_launch(config).await.expect("prepare Codex launch");
    cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect()
}

async fn gemini_settings(home: &Path, work: &Path, version: Option<String>) -> String {
    let config = AgentLaunchConfig::new(home)
        .working_dir(work)
        .api_key("test-key")
        .copy_credentials(false)
        .interactive(false)
        .notification_hook(launch(version));
    ah_agents::gemini()
        .prepare_launch(config)
        .await
        .expect("prepare Gemini CLI launch");
    std::fs::read_to_string(home.join(".gemini").join("settings.json")).unwrap_or_default()
}

/// With a reported agent version outside the verified range, the hook tier is
/// not used and the session falls back, rather than installing a hook whose
/// contract was never confirmed for that version.
#[tokio::test]
async fn test_unverified_agent_version_degrades_rather_than_assuming() {
    let mut log = TestLog::new("unverified-version-degrades");

    for (agent, key, format) in [
        (AgentType::Codex, "codex", HookFormat::Codex),
        (AgentType::Gemini, "gemini", HookFormat::Gemini),
        (
            AgentType::Unknown(CLINE_AGENT_KEY.to_string()),
            CLINE_AGENT_KEY,
            HookFormat::Cline,
        ),
    ] {
        // The record: a verified version reaches `native-hook`...
        let verified = notification_capability(&agent, Some(verified_version(key)));
        log.record(format!("{key} verified: {verified:?}"));
        assert_eq!(verified.verified_hook(), Some(format), "{verified:?}");
        assert_eq!(verified.delivery_tier(false), NotificationTier::NativeHook);

        // ...and every unverified one falls back to the next tier instead.
        for version in unverified_versions(key) {
            let degraded = notification_capability_for_key(key, version.as_deref());
            log.record(format!("{key} {version:?}: {degraded:?}"));
            assert!(
                matches!(&degraded.hook, HookTier::Unverified { format: f, .. } if *f == format),
                "{key} {version:?} must be recorded as an unverified {format:?} contract: \
                 {degraded:?}"
            );
            assert_eq!(degraded.verified_hook(), None);
            assert!(degraded.hook_degradation().is_some());
            assert_eq!(
                degraded.delivery_tier(true),
                NotificationTier::ProxyInject,
                "a proxied session falls back to proxy-inject"
            );
            // Unproxied, the fallback is TUI injection where the agent's TUI
            // contract is verified for that version (M6: Codex 0.162.0 steers
            // into a running turn; Gemini CLI 0.63.99, and 0.67.0 since SAC-M8
            // extended its TUI row to 0.68.0, is typed into at its next
            // prompt), and human sinks only otherwise.
            let tui_fallback = match (key, version.as_deref()) {
                ("codex", Some("0.162.0")) => Some(NotificationTier::InjectMidTurn),
                ("gemini", Some("0.63.99" | "0.67.0")) => Some(NotificationTier::InjectNextTurn),
                _ => None,
            };
            assert_eq!(
                degraded.delivery_tier(false),
                tui_fallback.unwrap_or(NotificationTier::None),
                "{key} {version:?}: an unproxied session falls back to TUI injection where its \
                 TUI contract is verified, and to human sinks only otherwise"
            );
        }
    }

    // Codex: the launch command carries the notification hook only for the
    // verified version.
    let home = tempfile::tempdir().expect("home");
    let work = tempfile::tempdir().expect("work");
    let installed = codex_args(home.path(), work.path(), Some("0.162.1".into())).await;
    log.record(format!("codex verified args: {installed:?}"));
    let hooks = installed
        .windows(2)
        .find(|pair| pair[0] == "-c" && pair[1].starts_with("hooks="))
        .map(|pair| pair[1].clone())
        .expect("a verified Codex version gets the hooks override");
    let parsed: toml::Value = toml::from_str(&hooks).expect("the hooks override is TOML");
    for event in ["PostToolUse", "UserPromptSubmit"] {
        let command = parsed["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_else(|| panic!("{event} hook in {hooks}"));
        assert!(command.contains("--format codex"), "{command}");
    }
    for version in unverified_versions("codex") {
        let args = codex_args(home.path(), work.path(), version.clone()).await;
        log.record(format!("codex {version:?} args: {args:?}"));
        assert!(
            !args.iter().any(|arg| arg.contains(HOOK_MARKER)),
            "Codex {version:?} is outside the verified range, so no notification hook may be \
             installed: {args:?}"
        );
    }

    // Gemini CLI: the session's settings.json gains an AfterTool hook only for
    // a verified version.
    let home = tempfile::tempdir().expect("home");
    let installed = gemini_settings(home.path(), work.path(), Some("0.64.0".into())).await;
    log.record(format!("gemini verified settings: {installed}"));
    let settings: serde_json::Value = serde_json::from_str(&installed).expect("settings JSON");
    assert!(
        settings["hooks"]["AfterTool"][0]["hooks"][0]["command"]
            .as_str()
            .is_some_and(|command| command.contains("--format gemini")),
        "a verified Gemini CLI version gets the AfterTool hook: {installed}"
    );
    for version in unverified_versions("gemini") {
        let home = tempfile::tempdir().expect("home");
        let settings = gemini_settings(home.path(), work.path(), version.clone()).await;
        log.record(format!("gemini {version:?} settings: {settings}"));
        assert!(
            !settings.contains(HOOK_MARKER),
            "Gemini CLI {version:?} is outside the verified range, so settings.json must carry \
             no notification hook: {settings}"
        );
    }

    // Cline: the hooks directory gains a PostToolUse script only for a
    // verified version.
    let hooks_dir = tempfile::tempdir().expect("hooks dir");
    let verified = notification_capability_for_key(CLINE_AGENT_KEY, Some("3.0.71"));
    let script = install_cline_hook(hooks_dir.path(), &verified, &launch(Some("3.0.71".into())))
        .expect("install")
        .expect("a verified Cline version gets the hook");
    assert!(std::fs::read_to_string(&script).expect("script").contains("--format cline"));
    for version in unverified_versions(CLINE_AGENT_KEY) {
        let dir = tempfile::tempdir().expect("hooks dir");
        let capability = notification_capability_for_key(CLINE_AGENT_KEY, version.as_deref());
        let installed =
            install_cline_hook(dir.path(), &capability, &launch(version.clone())).expect("install");
        let entries: Vec<_> = std::fs::read_dir(dir.path()).expect("read dir").collect();
        log.record(format!(
            "cline {version:?}: {installed:?}, {} entries",
            entries.len()
        ));
        assert!(
            installed.is_none() && entries.is_empty(),
            "Cline {version:?} is outside the verified range, so nothing may be written"
        );
    }
}
