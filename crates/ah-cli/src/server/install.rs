// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server install` — install the unified Agent Harbor server as a
//! macOS LaunchAgent or LaunchDaemon.
//!
//! SC22 C2 closes the SC2 deliverable item that calls for a one-shot
//! installer wrapping the `com.agent-harbor.server.plist` packaging
//! artifact. The handler copies the plist into the appropriate launchd
//! search directory and bootstraps it via `launchctl bootstrap`.
//!
//! Two install modes are supported (exactly one of `--launch-at-login`
//! or `--system` must be passed):
//!
//! - `--launch-at-login` — install as a per-user LaunchAgent under
//!   `~/Library/LaunchAgents/com.agent-harbor.server.plist` and
//!   `launchctl bootstrap gui/<uid> <plist>`.
//!
//! - `--system` — install as a LaunchDaemon under
//!   `/Library/LaunchDaemons/com.agent-harbor.server.plist` and
//!   `launchctl bootstrap system <plist>`. Requires root: the handler
//!   bails with a clear error if invoked as a non-root user.
//!
//! `--dry-run` prints the steps the installer would take without
//! mutating the filesystem or invoking `launchctl`.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Args;

/// Embedded plist body. Single source of truth for both `--launch-at-login`
/// and `--system`: only the destination directory differs.
const SERVER_PLIST: &str =
    include_str!("../../../../packaging/macos/com.agent-harbor.server.plist");

/// The plist's filename (matches the `Label` in the plist body).
const PLIST_FILENAME: &str = "com.agent-harbor.server.plist";

/// Arguments for `ah server install`.
#[derive(Debug, Clone, Args)]
pub struct InstallArgs {
    /// Install as a per-user LaunchAgent (boots when the user logs in).
    /// Mutually exclusive with `--system`.
    #[arg(long, conflicts_with = "system")]
    pub launch_at_login: bool,

    /// Install as a system-wide LaunchDaemon (boots before any user
    /// logs in). Requires root. Mutually exclusive with
    /// `--launch-at-login`.
    #[arg(long, conflicts_with = "launch_at_login")]
    pub system: bool,

    /// Print the steps that would be taken without writing files or
    /// invoking `launchctl`.
    #[arg(long)]
    pub dry_run: bool,
}

impl InstallArgs {
    pub async fn run(self) -> Result<()> {
        if !cfg!(target_os = "macos") {
            bail!(
                "ah server install currently supports macOS only; \
                 Linux uses systemd units shipped under packaging/linux/. \
                 See specs/CLI.md §\"10) Server & Executor\"."
            );
        }
        // clap enforces mutual exclusion via `conflicts_with`, but
        // both can still be `false` if the user passes neither — surface
        // a clear error rather than silently doing nothing.
        if !self.launch_at_login && !self.system {
            bail!("ah server install requires exactly one of --launch-at-login or --system");
        }

        let plan = if self.launch_at_login {
            build_launch_agent_plan()?
        } else {
            build_launch_daemon_plan()?
        };

        for line in plan.preamble_lines() {
            println!("{line}");
        }

        if self.dry_run {
            println!("(dry-run; no files written, no launchctl bootstrap invoked)");
            return Ok(());
        }

        // 1. Ensure the destination directory exists.
        std::fs::create_dir_all(&plan.dest_dir)
            .with_context(|| format!("create destination directory {}", plan.dest_dir.display()))?;

        // 2. Write the plist atomically (write to a temp file in the
        // same directory then rename, so a concurrent `launchctl load`
        // never sees a truncated file).
        let dest_path = plan.dest_dir.join(PLIST_FILENAME);
        write_atomic(&dest_path, SERVER_PLIST.as_bytes())
            .with_context(|| format!("write plist to {}", dest_path.display()))?;
        println!("Wrote {}", dest_path.display());

        // 3. Bootstrap via launchctl.
        let status = Command::new("launchctl")
            .args([
                "bootstrap",
                &plan.bootstrap_target,
                &dest_path.display().to_string(),
            ])
            .status()
            .context("invoke launchctl bootstrap")?;
        if !status.success() {
            bail!(
                "launchctl bootstrap {} {} exited with status {}",
                plan.bootstrap_target,
                dest_path.display(),
                status
            );
        }
        println!(
            "launchctl bootstrap {} {} succeeded",
            plan.bootstrap_target,
            dest_path.display()
        );

        Ok(())
    }
}

/// The plan resolved from the install args, factored out so the dry-run
/// path can render it without side effects.
#[derive(Debug)]
struct InstallPlan {
    /// Human-readable label for the install mode (LaunchAgent /
    /// LaunchDaemon) — only used for log output.
    mode_label: &'static str,
    /// Directory the plist will be copied into.
    dest_dir: PathBuf,
    /// `launchctl bootstrap <target> <plist>` target. `gui/<uid>` for
    /// LaunchAgent; `system` for LaunchDaemon.
    bootstrap_target: String,
}

impl InstallPlan {
    fn preamble_lines(&self) -> Vec<String> {
        vec![
            format!("ah server install ({})", self.mode_label),
            format!(
                "  → copy {} into {}",
                PLIST_FILENAME,
                self.dest_dir.display()
            ),
            format!(
                "  → launchctl bootstrap {} {}/{}",
                self.bootstrap_target,
                self.dest_dir.display(),
                PLIST_FILENAME
            ),
        ]
    }
}

/// Build the LaunchAgent install plan: copy under
/// `~/Library/LaunchAgents/` and bootstrap into the user's GUI session.
fn build_launch_agent_plan() -> Result<InstallPlan> {
    // The REAL user home: this plist is bootstrapped into `gui/<getuid()>`, and
    // launchd reads that session's own `~/Library/LaunchAgents`. Deriving the
    // directory from `$HOME` would let an agent-sandbox home place the file where
    // launchd never looks while `bootstrap` still names the real uid — an install
    // that reports success and starts nothing. `resolve_real_user_home()` reads
    // the passwd database for the same uid, keeping path and target consistent,
    // and honors `_AH_TEST_HOME` for a deliberate test redirect.
    let home = ah_core::resolve_real_user_home().context(
        "ah server install --launch-at-login: cannot resolve the real user home for this uid",
    )?;
    let dest_dir = home.join("Library").join("LaunchAgents");

    // SAFETY: `getuid` is a thread-safe libc call.
    let uid = unsafe { libc::getuid() };
    Ok(InstallPlan {
        mode_label: "LaunchAgent",
        dest_dir,
        bootstrap_target: format!("gui/{uid}"),
    })
}

/// Build the LaunchDaemon install plan: copy under
/// `/Library/LaunchDaemons/` and bootstrap into the system domain.
fn build_launch_daemon_plan() -> Result<InstallPlan> {
    // SAFETY: `geteuid` is a thread-safe libc call.
    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        bail!(
            "ah server install --system requires root (effective UID is {}). \
             Re-run with sudo: `sudo ah server install --system`.",
            euid
        );
    }
    Ok(InstallPlan {
        mode_label: "LaunchDaemon",
        dest_dir: PathBuf::from("/Library/LaunchDaemons"),
        bootstrap_target: "system".to_string(),
    })
}

/// Atomic write helper: `<dir>/<file>.tmp` → fsync → rename to
/// `<dir>/<file>`. Guarantees `launchctl bootstrap` never reads a
/// partial plist.
fn write_atomic(dest: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = dest.with_extension("plist.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The embedded plist body must include the `Label` line that
    /// matches the install filename — otherwise the install would
    /// silently land a unit with a label that doesn't match the file
    /// path, and `launchctl bootstrap` would fail with a confusing
    /// error.
    #[test]
    #[serial_test::parallel(env)]
    fn embedded_plist_label_matches_filename() {
        assert!(
            SERVER_PLIST.contains("<string>com.agent-harbor.server</string>"),
            "plist body must contain the canonical Label"
        );
        assert!(
            PLIST_FILENAME.starts_with("com.agent-harbor.server"),
            "filename and label must share a stem"
        );
    }

    /// The LaunchAgent plan resolves to a per-user path under HOME and
    /// targets the user's GUI bootstrap domain.
    #[test]
    #[serial_test::parallel(env)]
    fn launch_agent_plan_targets_user_gui() {
        let plan = build_launch_agent_plan().expect("HOME should resolve");
        assert_eq!(plan.mode_label, "LaunchAgent");
        assert!(
            plan.dest_dir.ends_with("Library/LaunchAgents"),
            "got {:?}",
            plan.dest_dir
        );
        assert!(
            plan.bootstrap_target.starts_with("gui/"),
            "got {:?}",
            plan.bootstrap_target
        );
    }

    /// The preamble lines describe the actions in a deterministic
    /// human-readable shape — the smoke test in the task spec
    /// (`ah server install --launch-at-login --dry-run`) asserts on the
    /// presence of these lines.
    #[test]
    #[serial_test::parallel(env)]
    fn preamble_describes_plan() {
        let plan = build_launch_agent_plan().expect("HOME should resolve");
        let lines = plan.preamble_lines();
        assert!(
            lines.iter().any(|l| l.contains("LaunchAgent")),
            "preamble should mention mode label"
        );
        assert!(
            lines.iter().any(|l| l.contains(PLIST_FILENAME)),
            "preamble should mention the plist filename"
        );
        assert!(
            lines.iter().any(|l| l.contains("launchctl bootstrap")),
            "preamble should mention the bootstrap command"
        );
    }
}
