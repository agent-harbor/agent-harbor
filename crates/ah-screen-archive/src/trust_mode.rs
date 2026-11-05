// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The three trust modes, and the `screen-activity` data-source kind they
//! partition (SDS16).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Trust modes". Each mode is a
//! **separate archive with its own key**: a `personal` archive the user holds,
//! an `agent-session` archive the launching user holds, and an `org-monitored`
//! archive the organization holds. The modes never share a key, so one cannot
//! read another (SDS16: per-trust-mode archives are mutually unreadable).
//!
//! The kind and the mode names agree with the data-source registration in
//! [`ah_config_types::data_sources`]: the source `screen-activity` is
//! partitioned by trust mode (`screen-activity:personal`, …), so a read of one
//! mode is governed independently of another.

use serde::{Deserialize, Serialize};

/// The data-source kind of every screen activity archive.
pub const SCREEN_ACTIVITY_KIND: &str = "screen-activity";

/// Which owner an archive is captured for and encrypted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustMode {
    /// The user's own recall archive, encrypted to the user's vault.
    Personal,
    /// An agent desktop session's archive, encrypted to the launching user.
    AgentSession,
    /// Organization monitoring, encrypted to an organization key the vendor
    /// never holds. Capture in this mode is never covert (SAA-AREQ2).
    OrgMonitored,
}

impl TrustMode {
    /// Every mode, in a stable order.
    pub const ALL: &'static [Self] = &[Self::Personal, Self::AgentSession, Self::OrgMonitored];

    /// The configuration and on-disk spelling (a partition of the
    /// `screen-activity` source, and the archive's sub-directory name).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::AgentSession => "agent-session",
            Self::OrgMonitored => "org-monitored",
        }
    }

    /// Parse the spelling; `None` for an unknown mode.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|mode| mode.as_str() == raw)
    }

    /// The data-source name for this mode (`screen-activity:personal`).
    pub fn source_name(self) -> String {
        format!("{SCREEN_ACTIVITY_KIND}:{}", self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_round_trip_and_source_names_match() {
        for mode in TrustMode::ALL {
            assert_eq!(TrustMode::parse(mode.as_str()), Some(*mode));
            assert_eq!(
                mode.source_name(),
                format!("screen-activity:{}", mode.as_str())
            );
        }
        assert_eq!(TrustMode::parse("org"), None);
        // The three names are distinct.
        let names: std::collections::BTreeSet<_> =
            TrustMode::ALL.iter().map(|m| m.as_str()).collect();
        assert_eq!(names.len(), 3);
    }
}
