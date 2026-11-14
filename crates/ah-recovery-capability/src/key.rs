// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry key: canonical agent software × backend × tested version
//! range (`specs/Agent-Session-Supervision.md` §6: "Resume support is a
//! property of the exact agent integration and version").

use std::fmt;

use ah_domain_types::AgentSoftware;
use serde::{Deserialize, Serialize};

/// The transport or backend through which Agent Harbor drives one agent
/// software. One software may be reachable through several; each pair is
/// classified separately because each recovers differently (a native TUI
/// resumes from its own store, an ACP adapter by `session/load`, a cloud job
/// by provider query).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// The vendor's own command-line/TUI executable (`claude`, `codex`, …).
    NativeCli,
    /// An Agent Client Protocol endpoint: a vendor ACP mode, a wrapper such as
    /// `claude-code-acp`, or the generic ACP client.
    AcpAdapter,
    /// The Codex `app-server` JSON-RPC thread server.
    AppServer,
    /// A desktop GUI application driven by Agent Harbor.
    Gui,
    /// A provider-hosted cloud job driven through browser automation.
    Cloud,
}

impl Backend {
    /// Every backend, in a stable order.
    pub const ALL: [Self; 5] = [
        Self::NativeCli,
        Self::AcpAdapter,
        Self::AppServer,
        Self::Gui,
        Self::Cloud,
    ];

    /// The stable snake-case name used in capability keys and revisions.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeCli => "native_cli",
            Self::AcpAdapter => "acp_adapter",
            Self::AppServer => "app_server",
            Self::Gui => "gui",
            Self::Cloud => "cloud",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The inclusive version range an entry was tested on.
///
/// `Undeclared` is not "every version": an entry without a tested range
/// matches **no** probed version, so selection by probe fails closed until
/// evidence names a range (`specs/Live-Upgrades.md` § Versions no
/// declaration covers).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VersionRange {
    /// No tested version is declared for this entry.
    Undeclared,
    /// `min..=max`, compared by SemVer precedence.
    Tested {
        min: semver::Version,
        max: semver::Version,
    },
}

impl VersionRange {
    /// A tested range `min..=max`.
    ///
    /// # Panics
    ///
    /// When either bound is not SemVer or `min > max`. Ranges are registry
    /// constants, so a bad one is a programming error caught by the coverage
    /// test, never a runtime input.
    pub fn tested(min: &str, max: &str) -> Self {
        let min = semver::Version::parse(min).expect("registry version range minimum is SemVer");
        let max = semver::Version::parse(max).expect("registry version range maximum is SemVer");
        assert!(
            min <= max,
            "registry version range {min}..={max} is inverted"
        );
        Self::Tested { min, max }
    }

    /// Whether `version` is inside the range. An undeclared range contains
    /// nothing.
    pub fn contains(&self, version: &semver::Version) -> bool {
        match self {
            Self::Undeclared => false,
            Self::Tested { min, max } => version >= min && version <= max,
        }
    }
}

impl fmt::Display for VersionRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undeclared => f.write_str("undeclared"),
            Self::Tested { min, max } => write!(f, "{min}..={max}"),
        }
    }
}

/// The identity of one registry entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CapabilityKey {
    /// Canonical agent software (never an alias spelling).
    pub software: AgentSoftware,
    /// The backend this entry classifies.
    pub backend: Backend,
    /// The tested version range.
    pub versions: VersionRange,
}

impl fmt::Display for CapabilityKey {
    /// `<software cli arg>/<backend>@<range>`, e.g. `claude/native_cli@2.1.312..=2.1.312`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}@{}",
            self.software.cli_arg(),
            self.backend,
            self.versions
        )
    }
}
