// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M12 — systemd back-end for `ah enroll daemon enable|disable|status|restart`.
//!
//! Two scopes, chosen by effective uid, matching the convention
//! [`crate::server::service_activator::LinuxSystemdActivator`] already
//! uses when it decides whether to pass `--user` to `systemctl`:
//!
//! * root → a system unit in `/etc/systemd/system/`, driven by plain
//!   `systemctl`.
//! * non-root → a user unit in `$XDG_CONFIG_HOME/systemd/user/`, driven
//!   by `systemctl --user`.
//!
//! The generated unit is deliberately much plainer than the packaged
//! `packaging/sc27-base-images/ubuntu/ah-server-enrollment-agent.service`:
//! that one is a hardened, image-baked unit that runs as a dedicated
//! `ah-enroll` account with capability bounding sets and a
//! `ProtectSystem=strict` sandbox. This one is generated at
//! `ah enroll daemon enable` time on an arbitrary host for whichever
//! account ran the command, so it must not assume those accounts,
//! groups, or directories exist. Packaged deployments should keep using
//! the packaged unit; this is the "I just enrolled this laptop" path.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use tracing::info;

use super::{ServiceSpec, ServiceState, run_tool, running_as_root};

/// `<name>.service`, the form `systemctl` wants.
fn unit_name(spec: &ServiceSpec) -> String {
    format!("{}.service", spec.name)
}

/// Directory the generated unit is written to.
fn unit_dir() -> Result<PathBuf> {
    if running_as_root() {
        return Ok(PathBuf::from("/etc/systemd/system"));
    }
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir).join("systemd/user"));
        }
    }
    // The REAL user home, deliberately not the effective one. This directory is
    // read by the *systemd user manager* for this uid, whose own environment we
    // do not control; writing the unit into an agent-sandbox `$HOME` (Claude Code
    // sets one, and `ah agent start --home-isolation ah` sets another) would
    // produce a unit systemd never sees and a `systemctl --user enable` that
    // fails or silently enables nothing. `resolve_real_user_home()` reads the
    // passwd database instead of `$HOME` for exactly this case, and still honors
    // the explicit `_AH_TEST_HOME` hook so a test can redirect it deliberately.
    let home = ah_core::resolve_real_user_home()
        .context("cannot determine the real user home for the per-user systemd unit directory")?;
    Ok(home.join(".config/systemd/user"))
}

fn unit_path(spec: &ServiceSpec) -> Result<PathBuf> {
    Ok(unit_dir()?.join(unit_name(spec)))
}

/// `systemctl` argv prefix: `--user` for a non-root scope.
fn systemctl_scope() -> Vec<String> {
    if running_as_root() {
        Vec::new()
    } else {
        vec!["--user".to_string()]
    }
}

fn systemctl(args: &[&str]) -> Result<(bool, String, String)> {
    let mut argv = systemctl_scope();
    argv.extend(args.iter().map(|s| s.to_string()));
    run_tool("systemctl", &argv)
}

/// Quote one argv element for a systemd `ExecStart=`.
///
/// Deliberately *not* [`super::quote_arg`]: that implements
/// `CommandLineToArgvW`'s rules, where a backslash is only special
/// immediately before a quote. `systemd.syntax` treats a backslash as
/// an escape character everywhere inside a double-quoted token, so the
/// Windows quoter would silently eat one on a path that contained a
/// backslash. systemd also expands `%` specifiers and `$` variables in
/// an `ExecStart=` command line, which `CommandLineToArgvW` knows
/// nothing about, so those get their documented literal forms (`%%`,
/// `$$`).
fn systemd_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"', '\\', '\'', '$', '%', ';', '\n']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            // systemd's literal forms are doublings, not backslash escapes.
            '%' | '$' => {
                out.push(ch);
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// The `ExecStart=` value: the program plus every argument, each run
/// through [`systemd_quote`].
fn systemd_command_line(spec: &ServiceSpec) -> String {
    let mut out = systemd_quote(&spec.program.to_string_lossy());
    for a in &spec.args {
        out.push(' ');
        out.push_str(&systemd_quote(a));
    }
    out
}

/// Render the unit file.
///
/// `Restart=on-failure` rather than `always` is load-bearing: LR1's
/// idle-shutdown lets the daemon exit 0 when every enrollment has been
/// quiet past the window, and the on-demand
/// [`crate::server::service_activator::LinuxSystemdActivator`] starts it
/// again on the next dispatch. `Restart=always` would fight that and
/// pin the daemon up forever.
pub fn render_unit(spec: &ServiceSpec) -> String {
    let exec_start = systemd_command_line(spec);
    let mut out = String::new();
    out.push_str("# Generated by `ah enroll daemon enable` (M12). Edits are\n");
    out.push_str("# overwritten by the next `enable`; use the packaged unit in\n");
    out.push_str("# packaging/ for hardened production deployments.\n");
    out.push_str("[Unit]\n");
    out.push_str(&format!("Description={}\n", spec.display_name));
    out.push_str("Documentation=https://github.com/agent-harbor/agent-harbor\n");
    out.push_str("After=network.target\n");
    out.push_str("Wants=network-online.target\n\n");
    out.push_str("[Service]\n");
    out.push_str("Type=simple\n");
    out.push_str(&format!("ExecStart={exec_start}\n"));
    // No `PIDFile=`: systemd only consults it for `Type=forking`, and
    // setting it on a `Type=simple` unit earns a startup warning. The
    // daemon still writes the file (the argv above passes `--pid-file`)
    // because `ah enroll daemon status` and the operator read it.
    out.push_str("Restart=on-failure\n");
    out.push_str("RestartSec=2\n");
    out.push_str(&format!("SyslogIdentifier={}\n", spec.name));
    out.push('\n');
    out.push_str("[Install]\n");
    if running_as_root() {
        out.push_str("WantedBy=multi-user.target\n");
    } else {
        out.push_str("WantedBy=default.target\n");
    }
    // `quote_arg` is already applied by `command_line`; assert we did
    // not accidentally emit a bare newline inside ExecStart.
    debug_assert!(!exec_start.contains('\n'));
    out
}

/// Write the unit, reload the daemon, then `enable --now`.
///
/// Idempotent: the unit is rewritten unconditionally (so an `ah` that
/// moved on disk is picked up), and `enable --now` on an already-active
/// unit is a no-op for systemd.
pub fn enable(spec: &ServiceSpec) -> Result<()> {
    let path = unit_path(spec)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create systemd unit directory {}", parent.display()))?;
    }
    let body = render_unit(spec);
    std::fs::write(&path, body.as_bytes())
        .with_context(|| format!("write systemd unit {}", path.display()))?;
    info!(
        component = "ah-service",
        unit = %path.display(),
        "wrote systemd unit"
    );

    let (ok, _out, err) = systemctl(&["daemon-reload"])?;
    if !ok {
        bail!("systemctl daemon-reload failed: {}", err.trim());
    }
    let unit = unit_name(spec);
    let (ok, _out, err) = systemctl(&["enable", "--now", &unit])?;
    if !ok {
        bail!("systemctl enable --now {unit} failed: {}", err.trim());
    }
    Ok(())
}

/// `disable --now`, remove the unit, reload, and clear any failed
/// state so nothing is left behind.
pub fn disable(spec: &ServiceSpec) -> Result<()> {
    let unit = unit_name(spec);
    // A unit that was never installed makes `disable` exit non-zero;
    // that is benign, so it is reported but not fatal.
    let (ok, _out, err) = systemctl(&["disable", "--now", &unit])?;
    if !ok {
        info!(
            component = "ah-service",
            unit = %unit,
            detail = %err.trim(),
            "systemctl disable reported a non-zero exit; continuing with unit removal"
        );
    }
    let path = unit_path(spec)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("remove systemd unit {}", path.display()));
        }
    }
    let _ = systemctl(&["daemon-reload"])?;
    let _ = systemctl(&["reset-failed", &unit])?;
    Ok(())
}

/// Map `systemctl show` onto [`ServiceState`].
///
/// `ActiveState` alone cannot answer "is this installed?": systemd
/// reports `ActiveState=inactive` for a unit it has never heard of,
/// exactly as it does for an installed-but-stopped one. `LoadState` is
/// the property that distinguishes them (`not-found` vs `loaded`), so
/// it is queried first and wins.
pub fn status(spec: &ServiceSpec) -> Result<ServiceState> {
    let unit = unit_name(spec);
    let (_ok, load, _err) = systemctl(&["show", "-p", "LoadState", "--value", &unit])?;
    let (_ok, active, _err) = systemctl(&["show", "-p", "ActiveState", "--value", &unit])?;
    Ok(map_show_output(
        load.trim(),
        active.trim(),
        unit_path(spec)?.exists(),
    ))
}

/// Project a `(LoadState, ActiveState)` pair — plus whether our own
/// generated unit file is on disk — onto [`ServiceState`].
///
/// A pure function so the mapping is pinned by unit tests on any host,
/// with no live systemd.
pub fn map_show_output(
    load_state: &str,
    active_state: &str,
    unit_file_exists: bool,
) -> ServiceState {
    match load_state {
        // The authoritative answer: systemd knows of no such unit.
        "not-found" | "bad-setting" | "error" => return ServiceState::NotInstalled,
        // The unit exists but has been deliberately masked. `inactive`
        // would read as a plain "stopped", which is a lie an operator
        // would act on, so surface the raw word instead.
        "masked" => return ServiceState::Other("masked".to_string()),
        _ => {}
    }
    let state = map_active_state(active_state);
    // Older systemd prints nothing at all for an unknown unit and has no
    // usable `LoadState` either; fall back to "did *we* write a unit?".
    if state == ServiceState::NotInstalled && unit_file_exists {
        return ServiceState::Stopped;
    }
    state
}

/// systemd `ActiveState` → [`ServiceState`]. Exposed for unit tests so
/// the mapping is pinned without a live systemd.
///
/// Note that `inactive` maps to [`ServiceState::Stopped`], *not* to
/// [`ServiceState::NotInstalled`] — see [`map_show_output`] for why the
/// two cannot be told apart from `ActiveState` alone.
pub fn map_active_state(active_state: &str) -> ServiceState {
    match active_state {
        "active" | "reloading" => ServiceState::Running,
        "activating" => ServiceState::StartPending,
        "deactivating" => ServiceState::StopPending,
        "inactive" => ServiceState::Stopped,
        // Older systemd prints nothing at all for an unknown unit.
        "" => ServiceState::NotInstalled,
        other => ServiceState::Other(other.to_string()),
    }
}

/// `systemctl restart`.
pub fn restart(spec: &ServiceSpec) -> Result<()> {
    let unit = unit_name(spec);
    let (ok, _out, err) = systemctl(&["restart", &unit])?;
    if !ok {
        bail!("systemctl restart {unit} failed: {}", err.trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ServiceSpec {
        ServiceSpec {
            name: "ah-enrollment-daemon".into(),
            display_name: "Agent Harbor Enrollment Daemon".into(),
            description: "d".into(),
            program: PathBuf::from("/usr/bin/ah"),
            args: vec![
                "server".into(),
                "enrollment-agent".into(),
                "--state-dir".into(),
                "/var/lib/ah/enrollment daemon".into(),
            ],
            pid_file: PathBuf::from("/var/lib/ah/enrollment-daemon.pid"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unit_name_appends_the_service_suffix() {
        assert_eq!(unit_name(&spec()), "ah-enrollment-daemon.service");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rendered_unit_has_the_required_sections_and_execstart() {
        let unit = render_unit(&spec());
        assert!(unit.contains("[Unit]"), "{unit}");
        assert!(unit.contains("[Service]"), "{unit}");
        assert!(unit.contains("[Install]"), "{unit}");
        assert!(unit.contains("Type=simple"), "{unit}");
        assert!(
            unit.contains(r#"ExecStart=/usr/bin/ah server enrollment-agent --state-dir "/var/lib/ah/enrollment daemon""#),
            "{unit}"
        );
        // `PIDFile=` is only honoured for `Type=forking`; emitting it on
        // a `Type=simple` unit earns a systemd startup warning.
        assert!(!unit.contains("PIDFile="), "{unit}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn systemd_quoting_escapes_backslashes_everywhere_not_only_before_quotes() {
        // The Windows quoter would leave a lone backslash unescaped;
        // systemd would then eat it as an escape introducer.
        assert_eq!(systemd_quote(r"/var/lib/a\b c"), r#""/var/lib/a\\b c""#);
        assert_eq!(systemd_quote(r#"say "hi""#), r#""say \"hi\"""#);
        // Plain tokens are left alone.
        assert_eq!(systemd_quote("/usr/bin/ah"), "/usr/bin/ah");
        assert_eq!(systemd_quote("--state-dir"), "--state-dir");
        // `%` introduces a systemd specifier and `$` a variable, so both
        // need their doubled literal forms.
        assert_eq!(systemd_quote("100%"), r#""100%%""#);
        assert_eq!(systemd_quote("$HOME"), r#""$$HOME""#);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rendered_unit_does_not_fight_lr1_idle_shutdown() {
        let unit = render_unit(&spec());
        assert!(
            unit.contains("Restart=on-failure"),
            "Restart=always would restart a daemon that exited 0 on LR1 \
             idle-shutdown, defeating on-demand activation: {unit}"
        );
        assert!(!unit.contains("Restart=always"), "{unit}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn active_state_mapping_is_pinned() {
        assert_eq!(map_active_state("active"), ServiceState::Running);
        assert_eq!(map_active_state("activating"), ServiceState::StartPending);
        assert_eq!(map_active_state("deactivating"), ServiceState::StopPending);
        assert_eq!(map_active_state("inactive"), ServiceState::Stopped);
        assert_eq!(map_active_state(""), ServiceState::NotInstalled);
        assert_eq!(
            map_active_state("failed"),
            ServiceState::Other("failed".into())
        );
    }

    /// systemd answers `ActiveState=inactive` for a unit it has never
    /// heard of, byte for byte the same as for an installed-but-stopped
    /// one. Only `LoadState` separates them, so `not-installed` must
    /// come from there — reading it off `ActiveState` would make
    /// `ah enroll daemon status` print `stopped` for a unit that was
    /// never installed.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_unit_is_not_installed_even_though_systemd_calls_it_inactive() {
        assert_eq!(
            map_show_output("not-found", "inactive", false),
            ServiceState::NotInstalled
        );
        assert_eq!(
            map_show_output("loaded", "inactive", true),
            ServiceState::Stopped
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn load_state_wins_over_active_state() {
        // A masked unit is not a stopped one; say so rather than
        // reporting a state an operator would act on.
        assert_eq!(
            map_show_output("masked", "inactive", true),
            ServiceState::Other("masked".into())
        );
        assert_eq!(
            map_show_output("loaded", "active", true),
            ServiceState::Running
        );
        assert_eq!(
            map_show_output("loaded", "activating", true),
            ServiceState::StartPending
        );
        assert_eq!(
            map_show_output("loaded", "failed", true),
            ServiceState::Other("failed".into())
        );
    }

    /// Older systemd prints nothing at all for a unit it does not know,
    /// and gives no usable `LoadState` either. Fall back to "did we
    /// write the unit file?" rather than reporting a bare
    /// `not-installed` for a unit that is sitting right there on disk.
    #[test]
    #[serial_test::parallel(env)]
    fn an_empty_show_falls_back_to_whether_our_unit_file_exists() {
        assert_eq!(map_show_output("", "", false), ServiceState::NotInstalled);
        assert_eq!(map_show_output("", "", true), ServiceState::Stopped);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn scope_is_user_for_non_root() {
        let scope = systemctl_scope();
        if running_as_root() {
            assert!(scope.is_empty(), "root must drive the system manager");
        } else {
            assert_eq!(scope, vec!["--user".to_string()]);
        }
    }
    /// The per-user unit directory must resolve the REAL user home, not `$HOME`.
    ///
    /// `systemctl --user enable` is executed by the systemd *user manager* for
    /// this uid, and that manager has its own environment. Writing the unit into
    /// an agent-sandbox `$HOME` — Claude Code sets one, and
    /// `ah agent start --home-isolation ah` sets another — produces a file
    /// systemd never reads and an `enable` that fails or enables nothing, while
    /// the CLI reports success. `dirs::home_dir()` read `$HOME` first on unix,
    /// so it had exactly that failure mode; `resolve_real_user_home()` goes to
    /// the passwd database instead.
    #[test]
    #[serial_test::serial(env)]
    fn unit_dir_ignores_an_ambient_home_override() {
        let _env = crate::test_env::EnvSnapshot::take();
        if running_as_root() {
            // The root branch returns a fixed system path and never consults a
            // home at all; nothing to assert.
            return;
        }
        let decoy = tempfile::TempDir::new().expect("create decoy home");
        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("HOME", decoy.path());

        let dir = unit_dir().expect("a real user home must resolve");
        assert!(
            !dir.starts_with(decoy.path()),
            "the systemd user unit dir followed an ambient HOME override to {}; systemd would never read it there",
            dir.display()
        );
    }

    /// The explicit test hook still redirects it, so a test that genuinely wants
    /// to relocate the unit can — deliberately, not by inheriting `$HOME`.
    #[test]
    #[serial_test::serial(env)]
    fn unit_dir_honors_the_explicit_test_home_override() {
        let _env = crate::test_env::EnvSnapshot::take();
        if running_as_root() {
            return;
        }
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let dir = unit_dir().expect("the override must resolve");

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);

        assert_eq!(dir, isolated.path().join(".config/systemd/user"));
    }
}
