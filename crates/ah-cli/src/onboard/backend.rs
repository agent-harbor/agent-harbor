// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI's implementation of the shared onboarding backend (Fleet-Connect M5).
//!
//! [`ah_core::onboard::connection::OnboardingBackend`] defines what the TUI
//! wizard and, in M6, the REST surface need; `ah-core` cannot reach the
//! enrollment registry, the fleet reconciler or the per-user autostart engine,
//! so this is where those are wired in.
//!
//! Every answer here comes from the same code path the `ah server autostart` /
//! `ah server remote-tasks` commands use. The wizard and the commands must
//! agree about what "enabled" means, and the cheapest way to guarantee that is
//! to have one implementation rather than two that look alike.

use ah_core::onboard::connection::{
    EnrollmentState, EnrollmentSummary, OnboardingBackend, PlatformConnectionStatus, SignInPrompt,
};
use ah_core::resident::{ModeStatus, ModeUnavailable, ResidentMode, ResidentModes};
use anyhow::{Context, Result};

use crate::config::ConfigResult;
use crate::daemon::modes::{ModeVerb, run_autostart, run_remote_tasks};

/// The default platform this machine signs in to when nothing says otherwise.
const DEFAULT_SERVER: &str = "agent-harbor.com";

/// A configuration this backend either borrowed or loaded.
///
/// `Cow` would do, but it requires `Clone` and `ConfigResult` is deliberately
/// not clonable — two copies could disagree about what the machine is
/// configured to do.
enum ResolvedConfig<'a> {
    Borrowed(&'a ConfigResult),
    Owned(Box<ConfigResult>),
}

impl std::ops::Deref for ResolvedConfig<'_> {
    type Target = ConfigResult;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(config) => config,
            Self::Owned(config) => config,
        }
    }
}

/// How the backend gets at the merged configuration.
///
/// A one-shot command already holds one and lends it. A long-lived server
/// cannot: it outlives any particular load, and `ConfigResult` is not `Clone`,
/// so it re-reads instead. Re-reading is also the more correct answer there —
/// a server running for days should answer from the config as it is now, not
/// as it was at boot.
enum ConfigSource<'a> {
    Borrowed(&'a ConfigResult),
    Reload,
}

pub struct CliOnboardingBackend<'a> {
    config: ConfigSource<'a>,
}

impl<'a> CliOnboardingBackend<'a> {
    pub fn new(config: &'a ConfigResult) -> Self {
        Self {
            config: ConfigSource::Borrowed(config),
        }
    }

    /// A backend that loads the configuration itself, for a caller that cannot
    /// lend one for the backend's whole lifetime.
    pub fn reloading() -> CliOnboardingBackend<'static> {
        CliOnboardingBackend {
            config: ConfigSource::Reload,
        }
    }

    /// The configuration to answer from.
    ///
    /// A failed reload is reported rather than silently substituted with
    /// defaults: answering "no modes available" because the config could not
    /// be read would be indistinguishable from a machine that genuinely has
    /// none.
    fn config(&self) -> Result<ResolvedConfig<'_>> {
        match &self.config {
            ConfigSource::Borrowed(config) => Ok(ResolvedConfig::Borrowed(config)),
            ConfigSource::Reload => crate::config::load_config(None, None, None)
                .map(|config| ResolvedConfig::Owned(Box::new(config)))
                .context("load the configuration for the onboarding backend"),
        }
    }

    /// The server this machine signs in to: the configured one, else the default.
    fn resolved_server(&self, config: &ConfigResult) -> String {
        config
            .resolved_json
            .get("remote-server")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(DEFAULT_SERVER)
            .to_owned()
    }

    /// The name this machine advertises, preferring what `ah login` recorded.
    fn device_name(&self) -> String {
        hostname_fallback()
    }
}

/// This machine's hostname, or a stable placeholder when the OS will not say.
///
/// Onboarding shows this to the user, so an empty string would be worse than a
/// generic one: "this computer" is at least true.
fn hostname_fallback() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this computer".to_owned())
}

/// The account an access token was minted for, read from its own claims.
///
/// The token is already in hand and already trusted — it is what authenticates
/// this machine — so the claims are decoded without verification purely to put
/// a name on the success panel. A token we cannot parse yields `None` rather
/// than an error: onboarding must not fail because a display string is missing.
pub(crate) fn account_from_access_token(token: &str) -> Option<String> {
    use base64::Engine as _;

    let payload = token.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&decoded).ok()?;

    // Preference order: what a human recognises first.
    ["email", "preferred_username", "name", "sub"]
        .iter()
        .find_map(|key| claims.get(*key).and_then(|v| v.as_str()))
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

/// Translate the enrollment registry's rows into the onboarding summary.
///
/// Only `Auto` rows are considered: operator-installed enrollments are not this
/// machine's answer to "did onboarding connect me", and reporting them here
/// would tell a user who declined remote tasks that they had joined the fleet.
pub(crate) fn summarize_enrollments(
    entries: &[(String, String, Option<String>)],
    policy_denied_marker: &str,
) -> EnrollmentSummary {
    if entries.is_empty() {
        return EnrollmentSummary::none();
    }

    if let Some((_, _, error)) = entries
        .iter()
        .find(|(_, _, error)| error.as_deref().is_some_and(|e| e.contains(policy_denied_marker)))
    {
        return EnrollmentSummary::denied(error.clone().unwrap_or_default());
    }

    // `state` is the registry's own word for the row; map the ones that mean
    // "working" onto the live states and treat anything else as offline, with
    // the row's last error carried through so the panel can say why.
    let (state, error) = entries
        .iter()
        .map(|(_, state, error)| match state.as_str() {
            "connected" | "active" => (EnrollmentState::Connected, None),
            "connecting" | "pending" => (EnrollmentState::Connecting, None),
            other => (
                EnrollmentState::Offline,
                error.clone().or_else(|| Some(other.to_owned())),
            ),
        })
        // The best row wins: one healthy enrollment means the machine is in the
        // fleet even if a stale row alongside it is still erroring.
        .min_by_key(|(state, _)| match state {
            EnrollmentState::Connected => 0,
            EnrollmentState::Connecting => 1,
            _ => 2,
        })
        .unwrap_or((EnrollmentState::None, None));

    EnrollmentSummary {
        state,
        executor_id: None,
        fleet_size: None,
        error,
    }
}

/// Reports the device grant's prompt into a slot the caller reads.
///
/// The flow itself keeps running after the prompt is published — that is the
/// point: the HTTP call returns something to show the user while the grant is
/// still pending.
struct PromptSlot {
    prompt: std::sync::Arc<std::sync::Mutex<Option<SignInPrompt>>>,
}

impl crate::login::device_flow::DeviceFlowReporter for PromptSlot {
    fn prompt(&self, resp: &crate::login::device_flow::DeviceCodeResponse) {
        if let Ok(mut slot) = self.prompt.lock() {
            *slot = Some(SignInPrompt {
                verification_uri: Some(resp.verification_uri.clone()),
                verification_uri_complete: resp.verification_uri_complete.clone(),
                user_code: Some(resp.user_code.clone()),
            });
        }
    }
}

#[async_trait::async_trait]
impl OnboardingBackend for CliOnboardingBackend<'_> {
    async fn start_sign_in(&self, server: Option<&str>) -> Result<SignInPrompt> {
        let config = self.config()?;
        let server = server.map(str::to_owned).unwrap_or_else(|| self.resolved_server(&config));
        let credentials_dir = crate::login::credentials_dir(&config)
            .context("resolve the credentials directory for sign-in")?;

        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let reporter = PromptSlot {
            prompt: std::sync::Arc::clone(&slot),
        };

        // The grant runs on its own task so this call can answer as soon as
        // there is a code to show. Signing in is one human walking to another
        // device; an HTTP request must not be held open for it.
        let flow_server = server.clone();
        let flow_slot = std::sync::Arc::clone(&slot);
        tokio::spawn(async move {
            let device_name = ah_device_id::resolve_device_name(None);
            let reporter = PromptSlot { prompt: flow_slot };
            // The browser flow is not offered here: this backend answers a
            // REST call, and a PKCE redirect has no window to land in.
            let _ = crate::login::sign_in(
                &flow_server,
                device_name,
                &credentials_dir,
                false,
                &reporter,
            )
            .await;
        });
        drop(reporter);

        // Wait only for the prompt, never for the approval.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Some(prompt) = slot.lock().ok().and_then(|slot| slot.clone()) {
                return Ok(prompt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        anyhow::bail!("the server did not issue a device code within 30s")
    }

    async fn detect_platform_connection(&self) -> Result<PlatformConnectionStatus> {
        let config = self.config()?;
        let server = self.resolved_server(&config);
        let device_name = self.device_name();

        let ctx = crate::daemon::modes::reconciliation_context(&config, false)
            .context("resolve this host's fleet inputs for the onboarding connection check")?;
        let signed_in = crate::daemon::modes::platform_session_exists(&ctx);
        if !signed_in {
            return Ok(PlatformConnectionStatus::signed_out(server, device_name));
        }

        let account = crate::login::session::SessionStore::load(&ctx.session_path)
            .ok()
            .and_then(|store| {
                store
                    .get(&server)
                    .or_else(|| store.entries().next())
                    .map(|entry| entry.access_token.clone())
            })
            .as_deref()
            .and_then(account_from_access_token);

        let registry =
            ah_enroll_config::EnrollmentRegistry::load_or_default(&ctx.paths.registry_path())
                .unwrap_or_default();
        let rows: Vec<(String, String, Option<String>)> = registry
            .enrollments
            .iter()
            .filter(|entry| entry.source == ah_enroll_config::EnrollmentSource::Auto)
            .map(|entry| {
                (
                    entry.name.clone(),
                    format!("{:?}", entry.state).to_lowercase(),
                    entry.last_error.clone(),
                )
            })
            .collect();

        let enrollment =
            summarize_enrollments(&rows, crate::server::enrollment_pool::POLICY_DENIED_MARKER);

        Ok(PlatformConnectionStatus {
            signed_in,
            server,
            account,
            device_name,
            enrollment,
        })
    }

    async fn detect_modes(&self) -> Result<ResidentModes> {
        let config = self.config()?;
        let autostart = run_autostart(ModeVerb::Status, &config)
            .map(|report| report.mode_status)
            // A machine whose platform has no non-elevating mechanism is not a
            // failed probe; it is a mode that cannot be offered.
            .unwrap_or_else(|_| ModeStatus::unavailable(ModeUnavailable::UnsupportedPlatform));

        let accept_remote_tasks = run_remote_tasks(ModeVerb::Status, &config)
            .await
            .map(|report| report.mode_status)
            .unwrap_or_else(|_| ModeStatus::unavailable(ModeUnavailable::NotSignedIn));

        Ok(ResidentModes {
            autostart,
            accept_remote_tasks,
            // Not offered by onboarding, and not implemented as switches yet;
            // reported unavailable rather than silently enabled.
            quick_launch_shortcuts: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
            always_on_voice: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
        })
    }

    async fn set_mode(&self, mode: ResidentMode, enabled: bool) -> Result<ResidentModes> {
        let verb = if enabled {
            ModeVerb::Enable
        } else {
            ModeVerb::Disable
        };
        match mode {
            ResidentMode::Autostart => {
                let config = self.config()?;
                let report = run_autostart(verb, &config).context("apply the autostart mode")?;
                // A borrowed configuration was resolved before this write, so
                // a fresh `detect_modes` would read the setting as it was; the
                // mutation's own report is what the machine looks like now.
                let mut modes = self.detect_modes().await?;
                modes.set(ResidentMode::Autostart, report.mode_status);
                return Ok(modes);
            }
            ResidentMode::AcceptRemoteTasks => {
                let config = self.config()?;
                run_remote_tasks(verb, &config)
                    .await
                    .context("apply the accept-remote-tasks mode")?;
            }
            // Refused rather than ignored: silently accepting a mode this
            // build cannot switch would report success for nothing.
            other => anyhow::bail!("{} is not a switchable mode in this build", other.as_str()),
        }
        // Report what the machine actually looks like now, not what was asked
        // for: an `enable` that the platform refused must not read as enabled.
        self.detect_modes().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_with_claims(claims: serde_json::Value) -> String {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("header.{payload}.signature")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_account_comes_off_the_token_we_already_hold() {
        let token = token_with_claims(serde_json::json!({"email": "user@example.com"}));
        assert_eq!(
            account_from_access_token(&token).as_deref(),
            Some("user@example.com")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_token_without_a_recognisable_claim_yields_no_account_rather_than_an_error() {
        // Onboarding must not fail because a display string is missing.
        let token = token_with_claims(serde_json::json!({"scope": "executor.self_enroll"}));
        assert_eq!(account_from_access_token(&token), None);
        assert_eq!(account_from_access_token("not-a-jwt"), None);
        assert_eq!(account_from_access_token(""), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn email_wins_over_the_opaque_subject() {
        let token =
            token_with_claims(serde_json::json!({"sub": "uuid-1234", "email": "user@example.com"}));
        assert_eq!(
            account_from_access_token(&token).as_deref(),
            Some("user@example.com")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_auto_rows_means_no_enrollment_not_an_offline_one() {
        let summary = summarize_enrollments(&[], "POLICY_DENIED");
        assert_eq!(summary.state, EnrollmentState::None);
        assert!(summary.error.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_policy_denial_outranks_every_other_row() {
        let rows = vec![
            ("a".into(), "connected".into(), None),
            (
                "b".into(),
                "failed".into(),
                Some("POLICY_DENIED: withheld".into()),
            ),
        ];
        let summary = summarize_enrollments(&rows, "POLICY_DENIED");
        assert_eq!(
            summary.state,
            EnrollmentState::Denied,
            "a refusal is the answer even when a stale healthy row sits beside it"
        );
        assert!(summary.error.unwrap().contains("withheld"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn one_healthy_row_beats_a_stale_erroring_one() {
        let rows = vec![
            (
                "stale".into(),
                "failed".into(),
                Some("connection refused".into()),
            ),
            ("live".into(), "connected".into(), None),
        ];
        assert_eq!(
            summarize_enrollments(&rows, "POLICY_DENIED").state,
            EnrollmentState::Connected
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_row_state_reads_as_offline_and_keeps_its_reason() {
        let rows = vec![("x".into(), "wedged".into(), Some("boom".into()))];
        let summary = summarize_enrollments(&rows, "POLICY_DENIED");
        assert_eq!(summary.state, EnrollmentState::Offline);
        assert_eq!(summary.error.as_deref(), Some("boom"));
    }
}
