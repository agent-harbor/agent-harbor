// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `$STATE/agent-harbor/enrollment-daemon/config.toml` — the persistent
//! daemon-side configuration knobs set via
//! `ah enroll daemon set --idle-shutdown <Ns|never>` (LR1).
//!
//! This is a tiny TOML file the enrollment-daemon reads at startup to
//! decide whether the LR1 idle-shutdown ticker is armed. The file is
//! optional — when missing or malformed, the daemon falls back to the
//! production defaults (5-minute idle window).

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// On-disk representation of `config.toml`. All fields are optional so
/// older daemons that didn't write a given knob remain readable by
/// newer daemons that do.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DaemonConfig {
    /// Idle-shutdown setting. Either a human-readable duration string
    /// (`5m`, `30s`, `500ms`) or the literal `never` to disable the
    /// ticker. `None` means "use the production default".
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "idle-shutdown"
    )]
    pub idle_shutdown: Option<String>,
}

impl DaemonConfig {
    /// Load the config file at `path`. Returns `Ok(default)` if the
    /// file does not exist. Returns an error if the file exists but
    /// cannot be parsed — the daemon refuses to start on a malformed
    /// config so an operator typo doesn't silently revert the knob.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let cfg: Self =
                    toml::from_str(&s).with_context(|| format!("parse {}", path.display()))?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(anyhow::anyhow!("read {}: {}", path.display(), e)),
        }
    }

    /// Persist `self` to `path` atomically (write tempfile + rename).
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("mkdir -p {}", parent.display()))?;
        }
        let serialized = toml::to_string_pretty(self).context("serialize daemon config")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, serialized).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
        Ok(())
    }
}

/// Outcome of resolving the `idle-shutdown` knob to a concrete window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleShutdown {
    /// Idle-shutdown disabled — the daemon stays up forever.
    Never,
    /// Quiesce after `window` of inactivity.
    After(Duration),
}

/// Parse a duration spec like `5m`, `30s`, `500ms`, or the literal
/// `never`. Accepts only the units the enrollment-daemon documents
/// (`ms`, `s`, `m`); anything else returns an error so a typo doesn't
/// silently fall through to the default.
pub fn parse_idle_shutdown(spec: &str) -> Result<IdleShutdown> {
    let spec = spec.trim();
    if spec.eq_ignore_ascii_case("never") {
        return Ok(IdleShutdown::Never);
    }
    // Find the boundary between digits and the unit suffix.
    let split = spec.find(|c: char| !c.is_ascii_digit()).unwrap_or(spec.len());
    let (num_str, unit) = spec.split_at(split);
    if num_str.is_empty() {
        bail!("invalid idle-shutdown '{spec}': expected <N><ms|s|m> or 'never'");
    }
    let n: u64 = num_str
        .parse()
        .with_context(|| format!("invalid number in idle-shutdown '{spec}'"))?;
    let dur = match unit {
        "ms" => Duration::from_millis(n),
        "s" | "" => Duration::from_secs(n),
        "m" => Duration::from_secs(n.saturating_mul(60)),
        other => {
            bail!("invalid idle-shutdown unit '{other}' in '{spec}'; expected ms, s, m, or 'never'")
        }
    };
    Ok(IdleShutdown::After(dur))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn parse_never() {
        assert_eq!(parse_idle_shutdown("never").unwrap(), IdleShutdown::Never);
        assert_eq!(parse_idle_shutdown("Never").unwrap(), IdleShutdown::Never);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_ms_s_m() {
        assert_eq!(
            parse_idle_shutdown("500ms").unwrap(),
            IdleShutdown::After(Duration::from_millis(500))
        );
        assert_eq!(
            parse_idle_shutdown("30s").unwrap(),
            IdleShutdown::After(Duration::from_secs(30))
        );
        assert_eq!(
            parse_idle_shutdown("5m").unwrap(),
            IdleShutdown::After(Duration::from_secs(300))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_bare_number_defaults_to_seconds() {
        assert_eq!(
            parse_idle_shutdown("7").unwrap(),
            IdleShutdown::After(Duration::from_secs(7))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_rejects_bad_unit() {
        assert!(parse_idle_shutdown("5h").is_err());
        assert!(parse_idle_shutdown("abc").is_err());
    }
}
