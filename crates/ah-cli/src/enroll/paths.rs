// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path resolution for the enrollment-daemon state directory and the
//! shared control socket. Honours XDG conventions, with explicit CLI
//! overrides taking precedence.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing::warn;

const STATE_SUBPATH: &str = "agent-harbor/enrollment-daemon";
const RUNTIME_SUBPATH: &str = "agent-harbor/enrollment-daemon.ctl.sock";

/// Merged-configuration pointer for the enrollment-daemon state directory
/// (`[enrollment] state-dir`, Configuration.md §Keys).
///
/// Fleet Connect M2 put the `auto` connection loops in the per-user daemon and
/// left the `operator` loops in `ah server enrollment-agent` (§2.4.4). The two
/// processes own disjoint rows of **one** registry — that is the whole point of
/// the provenance split — so they must agree on which directory holds it. The
/// `--state-dir` flag is per-invocation and leaves no record an unrelated
/// process can read, so an operator who relocates the state directory declares
/// it here and every AH process on the host resolves the same file.
pub const STATE_DIR_POINTER: &str = "/enrollment/state-dir";

#[derive(Debug, Clone)]
pub struct EnrollmentPaths {
    pub state_dir: PathBuf,
    pub control_socket: PathBuf,
}

impl EnrollmentPaths {
    pub fn resolve(state_override: Option<&Path>, control_override: Option<&Path>) -> Result<Self> {
        let state_dir = match state_override {
            Some(p) => p.to_path_buf(),
            None => default_state_dir().context("resolve $XDG_STATE_HOME for enrollment-daemon")?,
        };
        let control_socket = match control_override {
            Some(p) => p.to_path_buf(),
            None => default_control_socket()
                .context("resolve $XDG_RUNTIME_DIR for enrollment-daemon control socket")?,
        };
        Ok(Self {
            state_dir,
            control_socket,
        })
    }

    /// Resolve the paths **every** process on this host must agree on.
    ///
    /// Precedence: an explicit per-invocation override (`--state-dir` /
    /// `--control-socket`), then the host's merged configuration
    /// ([`STATE_DIR_POINTER`]), then the XDG default.
    ///
    /// This is the resolver the per-user daemon's fleet reconciler, the
    /// `ah login` enrollment commands, and `ah server enrollment-agent` all go
    /// through, so an operator who relocated the enrollment state directory
    /// cannot end up with the daemon writing `auto` rows into one
    /// `enrollments.toml` while the enrollment-agent reads `operator` rows out
    /// of another.
    ///
    /// `resolved_json` is the already-merged configuration document
    /// (`ConfigResult::resolved_json`) rather than a typed config struct, so
    /// the resolution can be exercised without staging a config tree on disk.
    pub fn resolve_for_host(
        resolved_json: &serde_json::Value,
        state_override: Option<&Path>,
        control_override: Option<&Path>,
    ) -> Result<Self> {
        let configured = configured_state_dir(resolved_json);
        Self::resolve(state_override.or(configured.as_deref()), control_override)
    }

    pub fn registry_path(&self) -> PathBuf {
        self.state_dir.join("enrollments.toml")
    }

    /// LR1: per-host daemon config (`ah login service set --idle-shutdown`
    /// writes here). The daemon reads this at startup to decide whether
    /// the idle-shutdown ticker should be armed.
    pub fn daemon_config_path(&self) -> PathBuf {
        self.state_dir.join("config.toml")
    }

    pub fn per_enrollment_dir(&self, name: &str) -> PathBuf {
        self.state_dir.join(name)
    }
}

/// Read `[enrollment] state-dir` out of a merged configuration document.
///
/// A non-string, empty, or **relative** value is a configuration mistake, not a
/// licence to pick a directory: it is logged and the caller falls back to the
/// XDG default, which is also what an absent key means. Relative is rejected
/// for the same reason the key exists at all — it would resolve against each
/// process's working directory, which is precisely the silent divergence
/// between the two owners that this key is here to prevent.
pub fn configured_state_dir(resolved_json: &serde_json::Value) -> Option<PathBuf> {
    match resolved_json.pointer(STATE_DIR_POINTER) {
        None => None,
        Some(serde_json::Value::String(value)) if !value.trim().is_empty() => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Some(path)
            } else {
                warn!(
                    component = "ah-enroll-paths",
                    key = "enrollment.state-dir",
                    value = %value,
                    "enrollment.state-dir must be an absolute path — a relative one would \
                     resolve differently in each process that reads it; using the default \
                     state dir"
                );
                None
            }
        }
        Some(other) => {
            warn!(
                component = "ah-enroll-paths",
                key = "enrollment.state-dir",
                value = %other,
                "enrollment.state-dir is not a non-empty string; using the default state dir"
            );
            None
        }
    }
}

fn default_state_dir() -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir).join(STATE_SUBPATH));
        }
    }
    // The redirectable home: everything under this directory is state Agent
    // Harbor itself writes (`enrollments.toml`, `config.toml`, per-enrollment
    // subdirectories), so an isolated caller must be able to move it. The
    // `XDG_STATE_HOME` branch above already follows the environment; going
    // through `dirs::home_dir()` here made the fallback branch ignore it on
    // Windows, where that call is `SHGetKnownFolderPath(FOLDERID_Profile)`.
    if let Some(home) = ah_core::resolve_effective_user_home() {
        return Ok(home.join(".local/state").join(STATE_SUBPATH));
    }
    anyhow::bail!("cannot determine $XDG_STATE_HOME or a user home for enrollment-daemon state dir")
}

fn default_control_socket() -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir).join(RUNTIME_SUBPATH));
        }
    }
    // Fallback: per-user tmpdir. Not ideal for production but avoids
    // hard-failing on macOS where XDG_RUNTIME_DIR isn't set by default.
    let mut tmp = std::env::temp_dir();
    let uid = unix_uid();
    tmp.push(format!("agent-harbor-{uid}"));
    tmp.push("enrollment-daemon.ctl.sock");
    Ok(tmp)
}

#[cfg(unix)]
fn unix_uid() -> u32 {
    // SAFETY: getuid is always safe.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn unix_uid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    /// Regression: the enrollment-daemon state directory must stay inside the
    /// home this process was told to use.
    ///
    /// Everything under it is state Agent Harbor writes — `enrollments.toml`,
    /// the per-host `config.toml`, and a subdirectory per enrollment. The
    /// `XDG_STATE_HOME` branch already followed the environment, but the
    /// fallback went through `dirs::home_dir()`, which on Windows is
    /// `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME` and
    /// `USERPROFILE` completely. An isolated run therefore wrote its enrollment
    /// registry into the developer's real profile.
    ///
    /// The `assert_ne!` keeps the fixture honest on both platform families: with
    /// `_AH_TEST_HOME` and the ambient variables pointing at *different*
    /// directories, the old resolver returns the decoy on unix and the real
    /// profile on Windows — never the isolated home.
    #[test]
    #[serial_test::serial(env)]
    fn default_state_dir_stays_inside_an_isolated_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        std::env::remove_var("XDG_STATE_HOME");
        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let unredirected = dirs::home_dir();
        assert_ne!(
            unredirected.as_deref(),
            Some(isolated.path()),
            "fixture is meaningless: dirs::home_dir() already returns the \
             isolated home ({unredirected:?}), so this would pass on the old code"
        );

        let resolved = super::default_state_dir().expect("an isolated home must resolve");
        assert!(
            resolved.starts_with(isolated.path()),
            "enrollment state resolved to {} — outside the isolated home {}",
            resolved.display(),
            isolated.path().display()
        );

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
    }

    /// The precedence and the guards of the shared host resolver.
    ///
    /// Fleet Connect M2 splits one `enrollments.toml` between two owners, so a
    /// resolver that answers differently in the two processes reintroduces the
    /// split-registry defect. The relative-path case is the subtle one: it
    /// parses, it looks like a path, and it resolves against whatever working
    /// directory each process happens to have — a silent divergence with a
    /// perfectly valid-looking config file behind it.
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_for_host_honours_the_configured_state_dir_and_rejects_ambiguous_values() {
        use std::path::{Path, PathBuf};

        let configured = if cfg!(windows) {
            PathBuf::from(r"C:\var\lib\ah\enrollment-daemon")
        } else {
            PathBuf::from("/var/lib/ah/enrollment-daemon")
        };
        let control = PathBuf::from(if cfg!(windows) {
            r"C:\run\ah.sock"
        } else {
            "/run/ah.sock"
        });
        let doc = serde_json::json!({
            "enrollment": { "state-dir": configured.to_string_lossy() }
        });

        let resolved = super::EnrollmentPaths::resolve_for_host(&doc, None, Some(&control))
            .expect("resolve with a configured state dir");
        assert_eq!(resolved.state_dir, configured);
        assert_eq!(
            resolved.registry_path(),
            configured.join("enrollments.toml")
        );

        // An explicit per-invocation flag still wins.
        let flag = configured.join("override");
        let resolved = super::EnrollmentPaths::resolve_for_host(&doc, Some(&flag), Some(&control))
            .expect("resolve with an explicit override");
        assert_eq!(
            resolved.state_dir, flag,
            "--state-dir must beat the config key"
        );

        // Values that cannot mean the same thing in two processes are ignored.
        for bad in [
            serde_json::json!({ "enrollment": { "state-dir": "relative/path" } }),
            serde_json::json!({ "enrollment": { "state-dir": "   " } }),
            serde_json::json!({ "enrollment": { "state-dir": 7 } }),
            serde_json::json!({}),
        ] {
            assert_eq!(
                super::configured_state_dir(&bad),
                None,
                "an ambiguous or absent enrollment.state-dir must not be honoured: {bad}"
            );
        }

        // Sanity: the fixture's absolute value really is absolute on this
        // platform, so the loop above is testing the guard and not a typo.
        assert!(Path::new(&configured).is_absolute());
    }
}
