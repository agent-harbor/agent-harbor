// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The platform-connection and resident-mode half of the shared onboarding
//! backend (Fleet-Connect M5).
//!
//! Onboarding asks the user exactly two remaining questions — "connect this
//! computer to Agent Harbor?" and "how should it run here?" — and three
//! different front-ends ask them: the TUI wizard (M5), and the REST surface the
//! Electron wizard drives (M6). The shapes and the *policy* live here so all
//! three give the same answer; only the machinery that reaches the autostart
//! registration and the fleet differs, and that sits behind
//! [`OnboardingBackend`].
//!
//! See [User-Onboarding.md](../../../../specs/User-Onboarding.md) §"Backend
//! API" for the normative signatures these mirror.

use serde::{Deserialize, Serialize};

use crate::resident::{ResidentMode, ResidentModes};

/// How this machine stands with the user's fleet.
///
/// Spelled as an enum rather than the spec's illustrative `String` so a typo
/// cannot invent a sixth state, while the serde renames keep the wire contract
/// (`"connected" | "connecting" | "offline" | "denied" | "none"`) byte-identical
/// for the REST surface in M6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnrollmentState {
    /// The daemon holds a live enrollment with the server.
    Connected,
    /// An enrollment exists and is working on reaching the server.
    Connecting,
    /// An enrollment exists but the server is not reachable right now.
    Offline,
    /// The server's policy withholds `executor.self_enroll` from this user.
    ///
    /// Distinct from [`Self::Offline`] because it is an answer, not a fault:
    /// retrying will not change it, and onboarding must report it plainly
    /// rather than treat the step as failed.
    Denied,
    /// No automatic enrollment exists — the usual state for a machine that is
    /// signed out, or whose owner declined to accept remote tasks.
    None,
}

impl EnrollmentState {
    /// Whether this state means the machine is contributing capacity.
    pub fn is_live(self) -> bool {
        matches!(self, Self::Connected | Self::Connecting)
    }
}

/// What the daemon's enrollment attempt produced.
///
/// The onboarding success panel reports this rather than asking the user to
/// enroll: enrollment is something the daemon does once they are signed in and
/// have said yes to remote tasks, never a step the user performs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentSummary {
    pub state: EnrollmentState,
    /// Assigned by the server once enrolled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executor_id: Option<String>,
    /// Machines currently in the user's fleet, when the server reported it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_size: Option<u32>,
    /// Populated when the state is `denied` or `offline`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl EnrollmentSummary {
    /// The state of a machine with no automatic enrollment at all.
    pub fn none() -> Self {
        Self {
            state: EnrollmentState::None,
            executor_id: None,
            fleet_size: None,
            error: None,
        }
    }

    /// A policy refusal, carrying the server's own explanation.
    pub fn denied(detail: impl Into<String>) -> Self {
        Self {
            state: EnrollmentState::Denied,
            executor_id: None,
            fleet_size: None,
            error: Some(detail.into()),
        }
    }
}

/// What the immediate post-sign-in vault pull brought onto this machine.
///
/// Sign-in never fails because of the vault: an unreachable relay, a locked
/// vault, or a vault awaiting approval from another device is reported in
/// [`Self::error`], and onboarding falls back to importing locally. Names are
/// onboarding ids (`claude-code`, `codex`), browser profile names and AI
/// service names (`ChatGPT`, `Claude`), never secrets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSyncSummary {
    /// The pull and the materialization both ran. False when they did not
    /// (see `error`).
    pub synced: bool,
    /// Agents whose credential the pull wrote into the local registry.
    pub synced_agents: Vec<String>,
    /// Managed browser profiles the pull wrote onto this machine.
    pub synced_browser_profiles: Vec<String>,
    /// AI services with an active session in a synced browser profile.
    pub synced_services: Vec<String>,
    /// Why the sync was incomplete, in the user's terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Whether a platform session exists and what fleet it connects to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformConnectionStatus {
    /// A platform session exists.
    pub signed_in: bool,
    /// Resolved server URL (default: `agent-harbor.com`).
    pub server: String,
    /// Display name or email of the signed-in user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Human-readable name this machine advertises to the fleet.
    pub device_name: String,
    pub enrollment: EnrollmentSummary,
    /// The result of the last vault pull after sign-in, or `None` when none
    /// has run in this process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_sync: Option<VaultSyncSummary>,
}

impl PlatformConnectionStatus {
    /// The status of a machine that is not signed in.
    ///
    /// `server` is still populated: the sign-in step needs somewhere to send
    /// the user, and "which server" has an answer before "who are you" does.
    pub fn signed_out(server: impl Into<String>, device_name: impl Into<String>) -> Self {
        Self {
            signed_in: false,
            server: server.into(),
            account: None,
            device_name: device_name.into(),
            enrollment: EnrollmentSummary::none(),
            vault_sync: None,
        }
    }

    /// What the success panel says about the fleet, or `None` when there is
    /// nothing truthful to report yet.
    ///
    /// Kept here rather than in a front-end so the TUI panel and the Electron
    /// one cannot drift into describing the same state differently.
    pub fn fleet_summary(&self) -> Option<String> {
        if !self.signed_in {
            return None;
        }
        match self.enrollment.state {
            EnrollmentState::Denied => Some(
                "This machine cannot join the fleet: the server's policy withholds \
                 self-enrollment. Everything else about your account works."
                    .to_owned(),
            ),
            EnrollmentState::Offline => Some(
                "Signed in. This machine will join the fleet as soon as it can reach the server."
                    .to_owned(),
            ),
            EnrollmentState::Connected | EnrollmentState::Connecting => {
                Some(match self.enrollment.fleet_size {
                    Some(1) => {
                        "This machine is in your fleet — it is the only one so far.".to_owned()
                    }
                    Some(n) => {
                        format!("This machine is in your fleet, alongside {} others.", n - 1)
                    }
                    None => "This machine is in your fleet.".to_owned(),
                })
            }
            EnrollmentState::None => None,
        }
    }
}

/// The machinery the shared backend needs but cannot reach on its own.
///
/// `ah-core` deliberately does not depend on the enrollment registry, the fleet
/// reconciler, or the per-user autostart engine — those live above it. The
/// front-ends get one implementation (the CLI's, over the real machinery) and
/// the tests get another, and neither the shapes above nor the policy below
/// have to be duplicated to make that work.
/// What a started sign-in tells the user to do.
///
/// The device grant is the only flow a headless caller can drive, and it works
/// by showing the human a URL and a code. A browser flow completes in its own
/// window and reports neither, which is why both fields are optional rather
/// than a second variant: the caller renders what it is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInPrompt {
    /// Where the human must go.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    /// The pre-filled link, when the server offered one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    /// The code the human types there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
}

#[async_trait::async_trait]
pub trait OnboardingBackend: Send + Sync {
    /// Begin signing this machine in, returning as soon as there is something
    /// to show the user.
    ///
    /// Deliberately does NOT wait for the human to finish. Onboarding must not
    /// block on a person walking to another device, so the caller renders the
    /// prompt and polls [`Self::detect_platform_connection`] for the outcome.
    async fn start_sign_in(&self, server: Option<&str>) -> anyhow::Result<SignInPrompt>;

    /// Report whether a platform session exists and what fleet it connects to.
    async fn detect_platform_connection(&self) -> anyhow::Result<PlatformConnectionStatus>;

    /// Report the state and availability of every user-facing resident mode.
    async fn detect_modes(&self) -> anyhow::Result<ResidentModes>;

    /// Activate or deactivate one resident mode. Never elevates.
    ///
    /// Returns every mode's resolved state rather than just the one that
    /// changed, so a partially-applied change is visible rather than assumed.
    async fn set_mode(&self, mode: ResidentMode, enabled: bool) -> anyhow::Result<ResidentModes>;

    /// Import this machine's local credential for `agent` into the registry as
    /// `account_name`. The credential is sealed into the vault and pushed when
    /// signed in, so the user's other machines receive it.
    ///
    /// The default refuses: a backend that cannot touch the credential store
    /// must say so rather than report an import that did not happen.
    async fn import_credentials(&self, agent: &str, account_name: &str) -> anyhow::Result<()> {
        let _ = (agent, account_name);
        anyhow::bail!("this onboarding backend cannot import credentials")
    }

    /// Re-authenticate `account_name` for `agent` through the provider's web
    /// login, inside the managed browser profile `browser_profile`. The
    /// resulting credential is sealed into the vault and pushed when signed in.
    async fn reauth_provider(
        &self,
        agent: &str,
        account_name: &str,
        browser_profile: &str,
        timeout_seconds: u64,
    ) -> anyhow::Result<()> {
        let _ = (agent, account_name, browser_profile, timeout_seconds);
        anyhow::bail!("this onboarding backend cannot re-authenticate providers")
    }

    /// Copy the AI service cookies of the browser profile at `source` into the
    /// managed agent browser profile.
    ///
    /// The default performs the copy only. A backend with a vault seals the
    /// managed profile afterwards, so the cookies reach the user's other machines.
    async fn migrate_browser_cookies(
        &self,
        source: &std::path::Path,
    ) -> anyhow::Result<crate::onboard::BrowserMigrationResult> {
        crate::onboard::migrate_browser_cookies(source)
    }

    /// Import existing third-party agent sessions from the user's machine on
    /// onboarding completion for the selected canonical `agents`
    /// (`SessionFileAgent::as_str()`).
    ///
    /// `local_server_url` is the loopback base URL of the local REST server
    /// serving `POST /api/v1/sessions/import`, when known by the handler.
    /// The default is a no-op for test doubles and backends without local
    /// session import support.
    async fn import_third_party_sessions(
        &self,
        agents: &[String],
        local_server_url: Option<&str>,
    ) -> anyhow::Result<crate::onboard::SessionImportTriggerSummary> {
        let _ = (agents, local_server_url);
        Ok(crate::onboard::SessionImportTriggerSummary::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn a_signed_out_machine_reports_no_fleet_line() {
        let status = PlatformConnectionStatus::signed_out("agent-harbor.com", "test-mac");
        assert_eq!(status.fleet_summary(), None);
        assert_eq!(status.enrollment.state, EnrollmentState::None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_denied_enrollment_is_reported_plainly_and_is_not_a_failure() {
        let mut status = PlatformConnectionStatus::signed_out("agent-harbor.com", "test-mac");
        status.signed_in = true;
        status.enrollment = EnrollmentSummary::denied("executor.self_enroll withheld");

        let line = status.fleet_summary().expect("a denied enrollment still says something");
        assert!(
            line.contains("cannot join the fleet"),
            "the user must be told plainly; got {line:?}"
        );
        assert!(
            line.contains("Everything else"),
            "and must not be left thinking sign-in failed; got {line:?}"
        );
        assert!(!status.enrollment.state.is_live());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_fleet_line_counts_the_other_machines_not_this_one() {
        let mut status = PlatformConnectionStatus::signed_out("agent-harbor.com", "test-mac");
        status.signed_in = true;
        status.enrollment = EnrollmentSummary {
            state: EnrollmentState::Connected,
            executor_id: Some("exec-1".into()),
            fleet_size: Some(3),
            error: None,
        };
        assert_eq!(
            status.fleet_summary().unwrap(),
            "This machine is in your fleet, alongside 2 others."
        );

        // The first machine is the case a naive `n - 1` renders as "alongside 0
        // others", which is why it has its own arm.
        status.enrollment.fleet_size = Some(1);
        assert_eq!(
            status.fleet_summary().unwrap(),
            "This machine is in your fleet — it is the only one so far."
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn enrollment_states_round_trip_through_the_wire_spelling() {
        // M6's REST surface serializes these; the spec fixes the strings.
        for (state, wire) in [
            (EnrollmentState::Connected, "\"connected\""),
            (EnrollmentState::Connecting, "\"connecting\""),
            (EnrollmentState::Offline, "\"offline\""),
            (EnrollmentState::Denied, "\"denied\""),
            (EnrollmentState::None, "\"none\""),
        ] {
            let encoded = serde_json::to_string(&state).unwrap();
            assert_eq!(encoded, wire, "{state:?} must serialize as {wire}");
            let decoded: EnrollmentState = serde_json::from_str(wire).unwrap();
            assert_eq!(decoded, state);
        }
    }
}
