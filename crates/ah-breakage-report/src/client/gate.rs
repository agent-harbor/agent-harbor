// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The consent gate: whether this process sends breakage reports
//! (`specs/Breakage-Ingestion-API.md` § Configuration keys).
//!
//! [`ConsentGate::decide`] applies, in order:
//!
//! 1. the kill switches of this process: `AH_DISABLE_BREAKAGE_REPORTS` set to
//!    any value, or `DO_NOT_TRACK` set to a value other than empty, `0` or
//!    `false` (<https://consoledonottrack.com/>). Both are read by hand,
//!    because the automatic `AH_*` mapping does not map nested keys, and both
//!    can only disable;
//! 2. the `[breakage-reports]` keys resolved through the policy floor
//!    ([`ah_config_types::breakage_reports::resolve_breakage_reports`]), so a
//!    repository scope can neither enable reporting nor move the endpoint;
//! 3. the administrator's pin: an enforced `enabled = false` is a force-off
//!    that nothing below overrides;
//! 4. `dry-run`: build, aggregate and log, never send. It needs no consent,
//!    since nothing leaves the host;
//! 5. `enabled`, then the operator's consent receipt for the current consent
//!    text (there is no force-on: an enforced `true` without a receipt sends
//!    nothing), then a usable endpoint.
//!
//! Only a decision of [`GateMode::Send`] lets the sender make a request.

use std::collections::BTreeSet;
use std::ffi::OsString;

use ah_config_types::breakage_reports::{
    BreakageReportsLayer, ResolvedBreakageReports, resolve_breakage_reports,
};
use reqwest::Url;

use super::consent::ConsentReceipt;
use super::transport::is_loopback_host;

/// Set to any value, disables breakage reporting in this process.
pub const DISABLE_ENV: &str = "AH_DISABLE_BREAKAGE_REPORTS";

/// The cross-tool opt-out convention; `DO_NOT_TRACK=1` disables reporting.
pub const DO_NOT_TRACK_ENV: &str = "DO_NOT_TRACK";

/// The process-level kill switches, read once from the environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KillSwitches {
    disabled: bool,
    do_not_track: bool,
}

impl KillSwitches {
    /// Neither switch set.
    pub const NONE: Self = Self {
        disabled: false,
        do_not_track: false,
    };

    /// The switches of this process's environment.
    pub fn from_process_env() -> Self {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    /// The switches as `lookup` reports the environment, so a caller (or a
    /// test) can supply an environment without mutating the process's.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        let do_not_track = lookup(DO_NOT_TRACK_ENV).is_some_and(|value| {
            let value = value.to_string_lossy();
            let value = value.trim();
            !(value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false"))
        });
        Self {
            disabled: lookup(DISABLE_ENV).is_some(),
            do_not_track,
        }
    }

    /// Whether `AH_DISABLE_BREAKAGE_REPORTS` is set.
    pub fn disabled(&self) -> bool {
        self.disabled
    }

    /// Whether `DO_NOT_TRACK` asks not to be tracked.
    pub fn do_not_track(&self) -> bool {
        self.do_not_track
    }
}

/// Why nothing is sent. The spelling ([`OffReason::as_str`]) is what
/// `ah breakage-reports status --json` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OffReason {
    /// `AH_DISABLE_BREAKAGE_REPORTS` is set.
    KillSwitch,
    /// `DO_NOT_TRACK` is set.
    DoNotTrack,
    /// The administrator pinned `breakage-reports.enabled = false`.
    EnforcedOff,
    /// `breakage-reports.enabled` is not `true` in a trusted scope.
    NotEnabled,
    /// No consent receipt.
    NoConsent,
    /// A consent receipt for an earlier consent text.
    ConsentOutdated,
    /// No trusted endpoint and no compiled-in default.
    NoEndpoint,
    /// The endpoint is not `https://` (or `http://` to a loopback address), or
    /// carries credentials, a query or a fragment.
    InvalidEndpoint,
}

impl OffReason {
    /// The stable spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            OffReason::KillSwitch => "kill_switch",
            OffReason::DoNotTrack => "do_not_track",
            OffReason::EnforcedOff => "enforced_off",
            OffReason::NotEnabled => "not_enabled",
            OffReason::NoConsent => "no_consent",
            OffReason::ConsentOutdated => "consent_outdated",
            OffReason::NoEndpoint => "no_endpoint",
            OffReason::InvalidEndpoint => "invalid_endpoint",
        }
    }
}

impl std::fmt::Display for OffReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the runtime may do with closed reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    /// Send them.
    Send,
    /// Log them as `dry_run`, send nothing.
    DryRun,
    /// Neither send nor log them.
    Off(OffReason),
}

/// The subsystems allowed to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubsystemFilter {
    /// Every registered subsystem (no `subsystems` key).
    All,
    /// Only these.
    Only(BTreeSet<String>),
}

impl SubsystemFilter {
    /// Whether events of `subsystem` may enter the outbox.
    pub fn allows(&self, subsystem: &str) -> bool {
        match self {
            SubsystemFilter::All => true,
            SubsystemFilter::Only(allowed) => allowed.contains(subsystem),
        }
    }
}

/// The service's three routes, derived from the configured report route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    reports: Url,
    installations: Url,
    installation_self: Url,
}

impl Endpoints {
    /// Parse the configured endpoint (the report route,
    /// `…/api/v1/breakage-reports`). `None` unless the scheme is `https`, or
    /// `http` to a loopback host (a local test or self-hosted service), and
    /// the URL has a host and no credentials, query or fragment. The token is
    /// sent to these URLs, so nothing looser is accepted.
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text).ok()?;
        url.host_str()?;
        let loopback = is_loopback_host(&url);
        let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
        if !scheme_ok
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let base = url.as_str().trim_end_matches('/').to_string();
        Some(Self {
            reports: Url::parse(&base).ok()?,
            installations: Url::parse(&format!("{base}/installations")).ok()?,
            installation_self: Url::parse(&format!("{base}/installations/self")).ok()?,
        })
    }

    /// `POST` a report here.
    pub fn reports(&self) -> &Url {
        &self.reports
    }

    /// `POST` a registration here.
    pub fn installations(&self) -> &Url {
        &self.installations
    }

    /// `DELETE` the installation here.
    pub fn installation_self(&self) -> &Url {
        &self.installation_self
    }
}

/// The gate's verdict for one cycle.
#[derive(Debug, Clone)]
pub struct GateDecision {
    mode: GateMode,
    endpoints: Option<Endpoints>,
    subsystems: SubsystemFilter,
    resolved: ResolvedBreakageReports,
}

impl GateDecision {
    /// What the runtime may do.
    pub fn mode(&self) -> GateMode {
        self.mode
    }

    /// Whether requests may be made.
    pub fn sends(&self) -> bool {
        self.mode == GateMode::Send
    }

    /// The validated trusted endpoint, whatever the mode (opt-out uses it
    /// while reporting is off).
    pub fn endpoints(&self) -> Option<&Endpoints> {
        self.endpoints.as_ref()
    }

    /// The subsystem allow-list, whatever the mode.
    pub fn subsystems(&self) -> &SubsystemFilter {
        &self.subsystems
    }

    /// The resolved keys and the floor's rows, for `status` explanations.
    pub fn resolved(&self) -> &ResolvedBreakageReports {
        &self.resolved
    }
}

/// The consent gate over one resolved configuration; see the
/// [module documentation](self).
#[derive(Debug, Clone)]
pub struct ConsentGate {
    resolved: ResolvedBreakageReports,
    kill_switches: KillSwitches,
}

impl ConsentGate {
    /// A gate over the `[breakage-reports]` sections of every configuration
    /// layer (lowest precedence first, as `config_core::Resolved::layers`
    /// lists them, each with its loaded tier), the pinned keys
    /// (`config_core::Provenance::enforced`) and this process's kill switches.
    pub fn new(
        layers: &[BreakageReportsLayer],
        enforced: &BTreeSet<String>,
        kill_switches: KillSwitches,
    ) -> Self {
        Self {
            resolved: resolve_breakage_reports(layers, enforced),
            kill_switches,
        }
    }

    /// The verdict given the consent receipt in the installation file, if
    /// there is one.
    pub fn decide(&self, consent: Option<&ConsentReceipt>) -> GateDecision {
        let resolved = &self.resolved;
        let endpoints = resolved.endpoint.as_deref().and_then(Endpoints::parse);
        let subsystems = match &resolved.subsystems {
            None => SubsystemFilter::All,
            Some(list) => SubsystemFilter::Only(list.iter().cloned().collect()),
        };
        let mode = if self.kill_switches.disabled() {
            GateMode::Off(OffReason::KillSwitch)
        } else if self.kill_switches.do_not_track() {
            GateMode::Off(OffReason::DoNotTrack)
        } else if resolved.enabled_enforced && !resolved.enabled {
            GateMode::Off(OffReason::EnforcedOff)
        } else if resolved.dry_run {
            GateMode::DryRun
        } else if !resolved.enabled {
            GateMode::Off(OffReason::NotEnabled)
        } else if consent.is_none() {
            GateMode::Off(OffReason::NoConsent)
        } else if !consent.is_some_and(ConsentReceipt::is_current) {
            GateMode::Off(OffReason::ConsentOutdated)
        } else if resolved.endpoint.is_none() {
            GateMode::Off(OffReason::NoEndpoint)
        } else if endpoints.is_none() {
            GateMode::Off(OffReason::InvalidEndpoint)
        } else {
            GateMode::Send
        };
        GateDecision {
            mode,
            endpoints,
            subsystems,
            resolved: resolved.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_accepts_https_and_loopback_http_only() {
        let endpoints =
            Endpoints::parse("https://ingest.example.com/api/v1/breakage-reports/").expect("ok");
        assert_eq!(
            endpoints.installation_self().as_str(),
            "https://ingest.example.com/api/v1/breakage-reports/installations/self"
        );
        assert!(Endpoints::parse("http://127.0.0.1:8080/api/v1/breakage-reports").is_some());
        assert!(Endpoints::parse("http://[::1]:8080/api/v1/breakage-reports").is_some());
        assert!(Endpoints::parse("http://localhost/api/v1/breakage-reports").is_some());
        assert!(Endpoints::parse("http://127.8.9.10/api/v1/breakage-reports").is_some());
        for refused in [
            "http://ingest.example.com/api/v1/breakage-reports",
            // Loopback look-alikes are domains, resolved by DNS.
            "http://localhost.example.com/api/v1/breakage-reports",
            "http://127.0.0.1.nip.io/api/v1/breakage-reports",
            "http://[::ffff:203.0.113.7]/api/v1/breakage-reports",
            "http://0.0.0.0/api/v1/breakage-reports",
            // Userinfo that reads like a loopback host.
            "http://127.0.0.1:80@ingest.example.com/api/v1/breakage-reports",
            "https://ingest.example.com@collector.example.org/api/v1/breakage-reports",
            "https://user:pw@ingest.example.com/api/v1/breakage-reports",
            "https://ingest.example.com/api/v1/breakage-reports?x=1",
            "https://ingest.example.com/api/v1/breakage-reports#f",
            "ftp://ingest.example.com/",
            "not a url",
        ] {
            assert!(Endpoints::parse(refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn do_not_track_reads_the_convention() {
        let with = |name: &'static str, value: &'static str| {
            KillSwitches::from_lookup(move |key| (key == name).then(|| OsString::from(value)))
        };
        assert!(with(DO_NOT_TRACK_ENV, "1").do_not_track());
        assert!(with(DO_NOT_TRACK_ENV, "true").do_not_track());
        assert!(!with(DO_NOT_TRACK_ENV, "0").do_not_track());
        assert!(!with(DO_NOT_TRACK_ENV, "").do_not_track());
        assert!(with(DISABLE_ENV, "").disabled(), "any value disables");
        assert_eq!(KillSwitches::from_lookup(|_| None), KillSwitches::NONE);
    }
}
