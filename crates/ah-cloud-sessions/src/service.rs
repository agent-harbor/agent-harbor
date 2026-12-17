// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The five managed cloud services (`specs/Cloud-Environments.md` §
//! Overview) and the CPAF credential tier each one uses
//! (`specs/Cloud-Private-Artifact-Fetch.md` § Token delivery per service).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// One managed cloud coding service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceId {
    /// Claude Code cloud (Claude Code on the web).
    Claude,
    /// Codex cloud.
    Codex,
    /// Cursor cloud agents (also Grok Build).
    Cursor,
    /// GitHub Copilot cloud agent.
    Copilot,
    /// Antigravity remote agents.
    Antigravity,
}

impl ServiceId {
    /// Every service, in the spec's order.
    pub const ALL: [ServiceId; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Cursor,
        Self::Copilot,
        Self::Antigravity,
    ];

    /// The id as the declaration and `--service` spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Copilot => "copilot",
            Self::Antigravity => "antigravity",
        }
    }

    /// The credential tier CPAF § Token delivery per service assigns.
    ///
    /// Cursor is long-lived until CENV-M0 confirms that its API writes the
    /// secrets `install` sees ("refreshed if Cursor's API writes secrets,
    /// else long-lived").
    pub const fn credential_tier(self) -> CredentialTier {
        match self {
            Self::Copilot => CredentialTier::Refreshed,
            Self::Claude | Self::Codex | Self::Cursor | Self::Antigravity => {
                CredentialTier::LongLived
            }
        }
    }
}

impl fmt::Display for ServiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A `--service` value that names no service.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown service {0:?}; expected one of claude, codex, cursor, copilot, antigravity")]
pub struct UnknownService(pub String);

impl FromStr for ServiceId {
    type Err = UnknownService;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|id| id.as_str() == s)
            .ok_or_else(|| UnknownService(s.to_string()))
    }
}

/// How a service holds the artifact-reader credential
/// (`specs/Cloud-Private-Artifact-Fetch.md` § The read credential).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialTier {
    /// The service holds an installation token the fleet rewrites every 30
    /// minutes; the setup uses it as is.
    Refreshed,
    /// The service holds an App private key (or, as the fallback, a
    /// fine-grained token without expiry); the setup mints its own
    /// installation token from the key.
    LongLived,
}

impl CredentialTier {
    /// The tier as rendered manifests and access commands spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Refreshed => "refreshed",
            Self::LongLived => "long-lived",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_unknown_is_named() {
        for id in ServiceId::ALL {
            assert_eq!(id.as_str().parse::<ServiceId>(), Ok(id));
        }
        let err = "windsurf".parse::<ServiceId>().unwrap_err();
        assert!(err.to_string().contains("\"windsurf\""), "{err}");
    }

    #[test]
    fn only_copilot_is_refreshed() {
        let refreshed: Vec<_> = ServiceId::ALL
            .into_iter()
            .filter(|id| id.credential_tier() == CredentialTier::Refreshed)
            .collect();
        assert_eq!(refreshed, vec![ServiceId::Copilot]);
    }
}
