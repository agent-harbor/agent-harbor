// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Profile-safe / onboarding detector (M1).
//!
//! A preflight that inspects an agent home (AH-managed or reused) and verifies
//! the agent's onboarding/consent state is satisfied — first-run screens,
//! telemetry/trust prompts, config shape — so a session does not hang mid-run on
//! an unaccepted prompt. When a home is unsafe the detector reports exactly what
//! is missing; [`repair_home`] writes the accepted markers and re-inspects, and
//! [`ProfileSafetyReport::into_result`] turns an unsafe verdict into a clear
//! error rather than a mysterious hang.
//!
//! The onboarding markers mirror the ones AH's live TUI tests seed for real
//! agent CLIs (e.g. Claude Code's `~/.claude.json` `hasCompletedOnboarding`,
//! Codex's `~/.codex/config.toml`, goose's `~/.config/goose/config.yaml`
//! telemetry decision). Agents without a known first-run gate are reported safe.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::types::AgentSoftware;

/// One unmet onboarding/consent requirement found in a home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileIssue {
    /// A stable, secret-free tag identifying the marker (e.g.
    /// `"claude:hasCompletedOnboarding"`).
    pub marker: &'static str,
    /// A human-readable, secret-free description of what is wrong.
    pub detail: String,
}

/// The verdict of inspecting a home for onboarding safety.
#[derive(Debug, Clone)]
pub struct ProfileSafetyReport {
    /// The agent whose onboarding state was inspected.
    pub agent: AgentSoftware,
    /// The home directory that was inspected.
    pub home: PathBuf,
    /// Unmet requirements. Empty means the home is onboarding-safe.
    pub issues: Vec<ProfileIssue>,
}

impl ProfileSafetyReport {
    /// `true` when no onboarding requirement is unmet.
    pub fn is_safe(&self) -> bool {
        self.issues.is_empty()
    }

    /// A secret-free, one-line summary of the unmet requirements.
    pub fn summary(&self) -> String {
        if self.is_safe() {
            return format!(
                "{} home {} is onboarding-safe",
                self.agent.cli_arg(),
                self.home.display()
            );
        }
        let markers: Vec<&str> = self.issues.iter().map(|i| i.marker).collect();
        format!(
            "{} home {} is not onboarding-safe: {}",
            self.agent.cli_arg(),
            self.home.display(),
            markers.join(", ")
        )
    }

    /// Convert an unsafe verdict into a clear [`Error::ProfileUnsafe`]; a safe
    /// verdict returns `Ok(())`.
    pub fn into_result(self) -> Result<()> {
        if self.is_safe() {
            Ok(())
        } else {
            Err(Error::ProfileUnsafe(self.summary()))
        }
    }
}

/// Inspect `home` for `agent`'s onboarding/consent state without modifying it.
pub fn inspect_home(agent: &AgentSoftware, home: &Path) -> ProfileSafetyReport {
    let issues = match agent {
        AgentSoftware::Claude => inspect_claude(home),
        AgentSoftware::Codex => inspect_codex(home),
        AgentSoftware::Goose => inspect_goose(home),
        // Agents without a known unattended-blocking first-run gate are treated
        // as safe. As gates are characterized they get their own arm here.
        _ => Vec::new(),
    };
    ProfileSafetyReport {
        agent: *agent,
        home: home.to_path_buf(),
        issues,
    }
}

/// Repair `home` for `agent` by writing the accepted onboarding markers, then
/// re-inspect and return the resulting report.
///
/// Returns the post-repair report so callers can confirm the repair succeeded
/// (or surface the residual issues if some marker could not be written).
pub fn repair_home(agent: &AgentSoftware, home: &Path) -> Result<ProfileSafetyReport> {
    match agent {
        AgentSoftware::Claude => repair_claude(home)?,
        AgentSoftware::Codex => repair_codex(home)?,
        AgentSoftware::Goose => repair_goose(home)?,
        _ => {}
    }
    Ok(inspect_home(agent, home))
}

// ---- Claude Code: ~/.claude.json { "hasCompletedOnboarding": true } ----------

const CLAUDE_MARKER: &str = "claude:hasCompletedOnboarding";

fn claude_config_path(home: &Path) -> PathBuf {
    home.join(".claude.json")
}

fn inspect_claude(home: &Path) -> Vec<ProfileIssue> {
    let path = claude_config_path(home);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return vec![ProfileIssue {
                marker: CLAUDE_MARKER,
                detail: "missing ~/.claude.json (first-run onboarding not completed)".to_string(),
            }];
        }
    };
    let json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(json) => json,
        Err(_) => {
            return vec![ProfileIssue {
                marker: CLAUDE_MARKER,
                detail: "~/.claude.json is not valid JSON".to_string(),
            }];
        }
    };
    if json.get("hasCompletedOnboarding").and_then(serde_json::Value::as_bool) == Some(true) {
        Vec::new()
    } else {
        vec![ProfileIssue {
            marker: CLAUDE_MARKER,
            detail: "onboarding/consent not accepted (hasCompletedOnboarding is not true)"
                .to_string(),
        }]
    }
}

fn repair_claude(home: &Path) -> Result<()> {
    let path = claude_config_path(home);
    let mut json: serde_json::Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::json!({})),
        Err(_) => serde_json::json!({}),
    };
    if !json.is_object() {
        json = serde_json::json!({});
    }
    if let Some(obj) = json.as_object_mut() {
        obj.insert(
            "hasCompletedOnboarding".to_string(),
            serde_json::Value::Bool(true),
        );
    }
    write_home_file(&path, serde_json::to_string_pretty(&json)?.as_bytes())
}

// ---- Codex: ~/.codex/config.toml exists (first-run trust surface written) ----

const CODEX_MARKER: &str = "codex:config.toml";

fn codex_config_path(home: &Path) -> PathBuf {
    home.join(".codex").join("config.toml")
}

fn inspect_codex(home: &Path) -> Vec<ProfileIssue> {
    let path = codex_config_path(home);
    if path.is_file() {
        Vec::new()
    } else {
        vec![ProfileIssue {
            marker: CODEX_MARKER,
            detail: "missing ~/.codex/config.toml (first-run not completed)".to_string(),
        }]
    }
}

fn repair_codex(home: &Path) -> Result<()> {
    let path = codex_config_path(home);
    // A minimal config marking the model-availability NUX as seen, matching the
    // shape AH's TUI tests seed to skip the first-run prompt.
    let content = "[tui.model_availability_nux]\n";
    write_home_file(&path, content.as_bytes())
}

// ---- goose: ~/.config/goose/config.yaml with a telemetry decision -----------

const GOOSE_MARKER: &str = "goose:telemetry-decision";

fn goose_config_path(home: &Path) -> PathBuf {
    home.join(".config").join("goose").join("config.yaml")
}

fn inspect_goose(home: &Path) -> Vec<ProfileIssue> {
    let path = goose_config_path(home);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(_) => {
            return vec![ProfileIssue {
                marker: GOOSE_MARKER,
                detail: "missing ~/.config/goose/config.yaml (telemetry prompt unanswered)"
                    .to_string(),
            }];
        }
    };
    if text.contains("GOOSE_TELEMETRY_ENABLED") {
        Vec::new()
    } else {
        vec![ProfileIssue {
            marker: GOOSE_MARKER,
            detail: "telemetry prompt not answered (GOOSE_TELEMETRY_ENABLED unset)".to_string(),
        }]
    }
}

fn repair_goose(home: &Path) -> Result<()> {
    let path = goose_config_path(home);
    write_home_file(&path, b"GOOSE_TELEMETRY_ENABLED: false\n")
}

/// Write `data` to `path`, creating parent directories. Used only for
/// onboarding markers (non-secret config), so it does not go through the
/// credential vault's `0600` atomic-write path.
fn write_home_file(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_claude_onboarding(home: &Path, completed: bool) {
        std::fs::write(
            home.join(".claude.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "hasCompletedOnboarding": completed,
                "theme": "dark",
            }))
            .unwrap(),
        )
        .unwrap();
    }

    /// M1 verification: the detector reports a profile with unaccepted
    /// onboarding/consent as UNSAFE and passes one that is fully initialized.
    /// Both directions are asserted.
    #[test]
    fn test_profile_safe_detector_flags_unaccepted_onboarding() {
        let agent = AgentSoftware::Claude;

        // ---- Direction 1: unaccepted onboarding => UNSAFE. ----
        let unsafe_home = tempfile::tempdir().expect("tempdir");
        write_claude_onboarding(unsafe_home.path(), false);

        let report = inspect_home(&agent, unsafe_home.path());
        assert!(
            !report.is_safe(),
            "a home with hasCompletedOnboarding=false must be flagged unsafe"
        );
        assert!(
            report.issues.iter().any(|i| i.marker == CLAUDE_MARKER),
            "the unsafe verdict must name the onboarding marker"
        );
        // The unsafe verdict converts into a clear, secret-free error.
        assert!(matches!(
            report.clone().into_result(),
            Err(Error::ProfileUnsafe(_))
        ));

        // A completely missing home is also unsafe (first-run never happened).
        let empty_home = tempfile::tempdir().expect("tempdir");
        assert!(!inspect_home(&agent, empty_home.path()).is_safe());

        // ---- Direction 2: fully initialized => SAFE. ----
        let safe_home = tempfile::tempdir().expect("tempdir");
        write_claude_onboarding(safe_home.path(), true);

        let report = inspect_home(&agent, safe_home.path());
        assert!(
            report.is_safe(),
            "a home with hasCompletedOnboarding=true must be onboarding-safe: {}",
            report.summary()
        );
        assert!(report.clone().into_result().is_ok());

        // ---- Repair path: an unsafe home becomes safe after repair. ----
        let repaired = repair_home(&agent, unsafe_home.path()).expect("repair claude home");
        assert!(
            repaired.is_safe(),
            "repair must make the home onboarding-safe: {}",
            repaired.summary()
        );
    }

    #[test]
    fn detector_covers_codex_and_goose_both_directions() {
        // Codex: missing config => unsafe; present => safe.
        let codex_missing = tempfile::tempdir().unwrap();
        assert!(!inspect_home(&AgentSoftware::Codex, codex_missing.path()).is_safe());
        let codex_ok = repair_home(&AgentSoftware::Codex, codex_missing.path()).unwrap();
        assert!(codex_ok.is_safe());

        // goose: no telemetry decision => unsafe; decided => safe.
        let goose_missing = tempfile::tempdir().unwrap();
        assert!(!inspect_home(&AgentSoftware::Goose, goose_missing.path()).is_safe());
        let goose_ok = repair_home(&AgentSoftware::Goose, goose_missing.path()).unwrap();
        assert!(goose_ok.is_safe());
    }

    #[test]
    fn agents_without_known_gate_are_safe() {
        let home = tempfile::tempdir().unwrap();
        assert!(inspect_home(&AgentSoftware::Grok, home.path()).is_safe());
    }
}
