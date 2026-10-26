// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The versioned consent text and the operator's consent receipt
//! (`specs/Breakage-Ingestion-API.md` § `ah breakage-reports`).
//!
//! `ah breakage-reports enable` (BI5b) shows [`CONSENT_TEXT`] and, on the
//! operator's yes, records a [`ConsentReceipt`] with [`CONSENT_TEXT_VERSION`]
//! and the date in the installation file. A receipt for another version is
//! not consent: a change of text requires consent again, so the gate treats it
//! as absent ([`crate::client::OffReason::ConsentOutdated`]).

use serde::{Deserialize, Serialize};

use crate::aggregate::{format_window_start, hour_start};

/// The version of [`CONSENT_TEXT`]. Bump it with every change of the text.
pub const CONSENT_TEXT_VERSION: u32 = 1;

/// The consent text, as the spec gives it.
pub const CONSENT_TEXT: &str = "Agent Harbor can send breakage reports to the Agent Harbor \
maintainers when a provider integration stops working, for example when a provider's usage page \
changes shape. A report names the integration, the kind of failure, the names of the fields that \
changed, your Agent Harbor version and your operating system family. It never contains response \
or request contents, prompts, tokens, cookies, account names, email addresses or usage numbers. \
Reports are sent with a random installation key that is not linked to your account. \
`ah breakage-reports preview` shows what would be sent, `ah breakage-reports log` shows \
everything that was sent, and `ah breakage-reports disable` turns reporting off and deletes the \
installation key on the service. Send breakage reports?";

/// The record of the operator's consent: which text they agreed to, and on
/// which day (a date, not a time).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentReceipt {
    text_version: u32,
    date: String,
}

impl ConsentReceipt {
    /// A receipt for the current text, given at `now_unix`. `None` when the
    /// clock reads a year outside 0000-9999.
    pub fn now(now_unix: i64) -> Option<Self> {
        let hour = format_window_start(hour_start(now_unix))?;
        Some(Self {
            text_version: CONSENT_TEXT_VERSION,
            date: hour.get(..10)?.to_string(),
        })
    }

    /// The consent text version agreed to.
    pub fn text_version(&self) -> u32 {
        self.text_version
    }

    /// The date of consent (`YYYY-MM-DD`).
    pub fn date(&self) -> &str {
        &self.date
    }

    /// Whether this receipt is for the current consent text.
    pub fn is_current(&self) -> bool {
        self.text_version == CONSENT_TEXT_VERSION
    }

    /// A receipt for an arbitrary version, for tests of the version check.
    #[doc(hidden)]
    pub fn for_version(text_version: u32, date: &str) -> Self {
        Self {
            text_version,
            date: date.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_records_the_current_version_and_the_date() {
        // 2026-10-23T14:30:00Z
        let receipt = ConsentReceipt::now(1_792_765_800).expect("in range");
        assert_eq!(receipt.date(), "2026-10-23");
        assert!(receipt.is_current());
        assert!(!ConsentReceipt::for_version(CONSENT_TEXT_VERSION + 1, "2026-10-23").is_current());
        assert!(CONSENT_TEXT.ends_with("Send breakage reports?"));
    }
}
