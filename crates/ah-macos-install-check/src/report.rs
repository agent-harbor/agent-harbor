// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The check's results: one [`ComponentResult`] per checked component, the
//! overall [`Outcome`], the human lines and the JSON report.
//!
//! The human lines follow specs/Packaging.md PKG-AREQ8: a failure is one line
//! starting `agent-harbor: DEPLOY CHECK FAILED:` (item 6), a profile close to
//! expiry one starting `agent-harbor: DEPLOY CHECK WARNING:` (item 12), and a
//! step that waits for a consent `agent-harbor: pending consent:` (item 7),
//! the form the dotfiles deploy prints for its own steps.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use std::path::PathBuf;

/// The JSON report's `schema` value.
pub const REPORT_SCHEMA: &str = "agent-harbor.check-macos-install.v1";

/// What a component's check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Status {
    /// Checked and working.
    #[serde(rename = "ok")]
    Ok,
    /// Working, but needs attention soon (a profile within 30 days of its
    /// expiry). Not a failure.
    #[serde(rename = "warning")]
    Warning,
    /// Waits for a one-time consent (an administrator password, a System
    /// Settings switch). Named, not a failure (PKG-AREQ8 item 7).
    #[serde(rename = "pending consent")]
    PendingConsent,
    /// Broken. The check exits non-zero.
    #[serde(rename = "failed")]
    Failed,
}

/// One checked component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComponentResult {
    pub status: Status,
    /// The component's name, the same in every run (`app`, `FSKit extension`, …).
    pub component: String,
    /// What was found, or what to do.
    pub message: String,
}

impl ComponentResult {
    pub fn new(status: Status, component: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            component: component.to_string(),
            message: message.into(),
        }
    }

    /// The line printed for this result.
    pub fn human_line(&self) -> String {
        let prefix = match self.status {
            Status::Ok => "agent-harbor: ok:",
            Status::Warning => "agent-harbor: DEPLOY CHECK WARNING:",
            Status::PendingConsent => "agent-harbor: pending consent:",
            Status::Failed => "agent-harbor: DEPLOY CHECK FAILED:",
        };
        // One line each, so a monitor can grep for the prefix.
        let message = self.message.replace(['\n', '\r'], " ");
        format!("{prefix} {}: {message}", self.component)
    }
}

/// The overall result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Outcome {
    #[serde(rename = "passed")]
    Passed,
    #[serde(rename = "pending consent")]
    PendingConsent,
    #[serde(rename = "failed")]
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::PendingConsent => "pending consent",
            Outcome::Failed => "failed",
        }
    }
}

/// A provisioning profile embedded in the app, as the report lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileInfo {
    /// The profile's `Name`.
    pub name: String,
    /// Its path relative to the app bundle.
    pub path: PathBuf,
    /// Its `ExpirationDate`.
    #[serde(serialize_with = "rfc3339")]
    pub expires_at: DateTime<Utc>,
    /// Whole days from the check to the expiry; negative once expired.
    pub days_left: i64,
}

fn rfc3339<S: serde::Serializer>(at: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&at.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Everything one run found.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub schema: &'static str,
    #[serde(serialize_with = "rfc3339")]
    pub checked_at: DateTime<Utc>,
    /// The checked app bundle.
    pub app: PathBuf,
    /// The app's signing team, when it has one.
    pub team_id: Option<String>,
    pub result: Outcome,
    pub components: Vec<ComponentResult>,
    pub profiles: Vec<ProfileInfo>,
}

impl Report {
    pub fn new(checked_at: DateTime<Utc>, app: PathBuf) -> Self {
        Self {
            schema: REPORT_SCHEMA,
            checked_at,
            app,
            team_id: None,
            result: Outcome::Passed,
            components: Vec::new(),
            profiles: Vec::new(),
        }
    }

    pub fn push(&mut self, result: ComponentResult) {
        self.components.push(result);
        self.result = Self::outcome_of(&self.components);
    }

    fn outcome_of(components: &[ComponentResult]) -> Outcome {
        if components.iter().any(|c| c.status == Status::Failed) {
            Outcome::Failed
        } else if components.iter().any(|c| c.status == Status::PendingConsent) {
            Outcome::PendingConsent
        } else {
            Outcome::Passed
        }
    }

    /// The process exit status: 1 when anything failed, otherwise 0
    /// (warnings and pending consents included, PKG-AREQ8 items 7 and 12).
    pub fn exit_code(&self) -> i32 {
        i32::from(self.result == Outcome::Failed)
    }

    /// One line per component, then a summary line.
    pub fn human_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> =
            self.components.iter().map(ComponentResult::human_line).collect();
        let count = |s| self.components.iter().filter(|c| c.status == s).count();
        lines.push(format!(
            "agent-harbor: check-macos-install {}: {} ok, {} warning, {} pending consent, {} failed",
            self.result.as_str(),
            count(Status::Ok),
            count(Status::Warning),
            count(Status::PendingConsent),
            count(Status::Failed),
        ));
        lines
    }

    pub fn to_json(&self) -> String {
        // Serializing plain owned data cannot fail.
        serde_json::to_string_pretty(self).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-23T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn the_outcome_is_the_worst_status_and_only_failure_exits_non_zero() {
        let mut r = Report::new(at(), "/Applications/Agent Harbor.app".into());
        r.push(ComponentResult::new(Status::Ok, "app", "fine"));
        r.push(ComponentResult::new(
            Status::Warning,
            "provisioning profile",
            "soon",
        ));
        assert_eq!((r.result, r.exit_code()), (Outcome::Passed, 0));
        r.push(ComponentResult::new(
            Status::PendingConsent,
            "privileged daemon",
            "sudo …",
        ));
        assert_eq!((r.result, r.exit_code()), (Outcome::PendingConsent, 0));
        r.push(ComponentResult::new(
            Status::Failed,
            "FSKit extension",
            "off",
        ));
        assert_eq!((r.result, r.exit_code()), (Outcome::Failed, 1));
    }

    #[test]
    fn human_lines_carry_the_spec_prefixes_on_one_line_each() {
        let mut r = Report::new(at(), "/A.app".into());
        r.push(ComponentResult::new(
            Status::Failed,
            "FSKit extension",
            "not\nenabled",
        ));
        r.push(ComponentResult::new(
            Status::Warning,
            "provisioning profile",
            "x",
        ));
        r.push(ComponentResult::new(
            Status::PendingConsent,
            "privileged daemon",
            "y",
        ));
        r.push(ComponentResult::new(Status::Ok, "app", "z"));
        let lines = r.human_lines();
        assert_eq!(
            lines[0],
            "agent-harbor: DEPLOY CHECK FAILED: FSKit extension: not enabled"
        );
        assert_eq!(
            lines[1],
            "agent-harbor: DEPLOY CHECK WARNING: provisioning profile: x"
        );
        assert_eq!(
            lines[2],
            "agent-harbor: pending consent: privileged daemon: y"
        );
        assert_eq!(lines[3], "agent-harbor: ok: app: z");
        assert_eq!(
            lines[4],
            "agent-harbor: check-macos-install failed: 1 ok, 1 warning, 1 pending consent, 1 failed"
        );
    }

    #[test]
    fn the_json_report_has_the_documented_shape() {
        let mut r = Report::new(at(), "/A.app".into());
        r.team_id = Some("ABCDE12345".into());
        r.push(ComponentResult::new(
            Status::PendingConsent,
            "privileged daemon",
            "y",
        ));
        r.profiles.push(ProfileInfo {
            name: "AH FSKit".into(),
            path: "Contents/embedded.provisionprofile".into(),
            expires_at: at(),
            days_left: 0,
        });
        let v: serde_json::Value = serde_json::from_str(&r.to_json()).unwrap();
        assert_eq!(v["schema"], REPORT_SCHEMA);
        assert_eq!(v["checked_at"], "2026-11-23T10:00:00Z");
        assert_eq!(v["app"], "/A.app");
        assert_eq!(v["team_id"], "ABCDE12345");
        assert_eq!(v["result"], "pending consent");
        assert_eq!(
            v["components"][0],
            serde_json::json!({"status": "pending consent", "component": "privileged daemon", "message": "y"})
        );
        assert_eq!(v["profiles"][0]["expires_at"], "2026-11-23T10:00:00Z");
        assert_eq!(v["profiles"][0]["days_left"], 0);
    }
}
