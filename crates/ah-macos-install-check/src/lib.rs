// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah system check-macos-install`: the post-deploy check of an installed
//! macOS Agent Harbor app.
//!
//! specs/Packaging.md PKG-AREQ8 makes the product own this check (item 5) so
//! that the fleet deploy (zah/dotfiles `scripts/agent-harbor-fleet-app.sh`,
//! which only calls it) and an end user's install share one implementation.
//! BPP-M4 (c) in milestones/2026-11-02-Background-Process-Packaging.milestones.org
//! lists what it proves. [`run_check`] checks, in order:
//!
//! 1. `app`: the bundle is installed at the expected place,
//!    `codesign --verify --deep --strict` and `spctl --assess --type execute`
//!    accept it, and it is signed by a team (the expected one, when given);
//! 2. `FSKit extension`: the extension is in the bundle, the per-user
//!    enabled-modules setting lists it and `pluginkit` does not mark it
//!    ignored (the checks of `ah system enable-extensions`,
//!    agentharborfs `fskit_enablement`);
//! 3. `FSKit mount`: a real mount, write, snapshot and branch under the
//!    user's home, cleaned up afterwards ([`fs_roundtrip`]);
//! 4. `Background Process login item`: launchd runs
//!    `gui/<uid>/com.agent-harbor.background` from the installed bundle, and
//!    the running process is that build (its code directory hash) and team;
//! 5. `privileged daemon`: launchd runs `system/com.agentharbor.daemon` from
//!    the staged `privileged/current`, and the running process is the
//!    bundle's build and team;
//! 6. `provisioning profile`: every profile embedded in the bundle, with a
//!    warning from 30 days before its expiry and a failure once expired
//!    (item 12), and the expiries written as a node-exporter textfile metric.
//!
//! A step waiting for a one-time consent (the administrator password the
//! daemon's installer needs, a login item switched off in System Settings)
//! is `pending consent`, named with what to do, and not a failure (item 7).
//! Everything else that is not as expected is a failure (item 6).
//!
//! The system is reached only through [`InstallHost`] and the
//! [`FsSnapshotProvider`] the caller passes, so the decisions are tested on
//! any platform; `ah-cli` implements both on macOS.

pub mod fs_roundtrip;
pub mod metrics;
pub mod parse;
pub mod report;

pub use fs_roundtrip::fs_roundtrip;
pub use report::{ComponentResult, Outcome, ProfileInfo, Report, Status};

use ah_fs_snapshots_traits::FsSnapshotProvider;
use chrono::{DateTime, Utc};
use parse::{
    LaunchdService, codesign_field, codesign_team, launchd_label_disabled, parse_launchctl_print,
    parse_profile_plist,
};
use std::io;
use std::path::{Path, PathBuf};

/// Where an installed app lives.
pub const DEFAULT_APP_PATH: &str = "/Applications/Agent Harbor.app";
/// The FSKit extension inside the bundle.
pub const FSKIT_APPEX_REL: &str = "Contents/Extensions/AgentHarborFSKitExtension.appex";
/// The Background Process login item inside the bundle.
pub const LOGIN_ITEM_REL: &str = "Contents/Library/LoginItems/Agent Harbor Background Process.app";
/// Its executable.
pub const LOGIN_ITEM_EXECUTABLE_REL: &str =
    "Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background";
/// The login item's launchd label (`ah-core` `resident::autostart::BACKGROUND_APP`).
pub const LOGIN_ITEM_LABEL: &str = "com.agent-harbor.background";
/// The privileged daemon inside the bundle.
pub const BUNDLED_DAEMON_REL: &str = "Contents/Resources/cli/ah-fs-snapshots-daemon";
/// The privileged daemon's launchd label.
pub const DAEMON_LABEL: &str = "com.agentharbor.daemon";
/// The installed LaunchDaemon plist's file name.
pub const DAEMON_PLIST_FILE: &str = "com.agentharbor.daemon.plist";
/// The program the LaunchDaemon runs (`ah-fs-snapshots-daemon install` stages it).
pub const DEFAULT_DAEMON_PROGRAM: &str =
    "/Library/Application Support/Agent Harbor/privileged/current/bin/ah-fs-snapshots-daemon";
/// Where `metacraft-labs/infra`'s Darwin collectors write node-exporter textfiles
/// (PKG-AREQ8 item 12).
pub const DEFAULT_TEXTFILE_DIR: &str = "/private/var/lib/prometheus-node-exporter/textfile";
/// A profile this close to its expiry is a warning (PKG-AREQ8 item 12).
pub const PROFILE_WARNING_DAYS: i64 = 30;
/// Where the round trip runs, relative to the user's home.
pub const FS_CHECK_DIR_REL: &str = "Library/Caches/agent-harbor/check-macos-install";

/// Component names, the same in every run and in the JSON report.
pub mod component {
    pub const APP: &str = "app";
    pub const FSKIT_EXTENSION: &str = "FSKit extension";
    pub const FSKIT_MOUNT: &str = "FSKit mount";
    pub const LOGIN_ITEM: &str = "Background Process login item";
    pub const DAEMON: &str = "privileged daemon";
    pub const PROFILE: &str = "provisioning profile";
    pub const PROFILE_METRIC: &str = "provisioning profile metric";
}

/// A command's result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// The exit status; `None` when a signal ended it.
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }

    /// stderr, or stdout when stderr is empty, on one line.
    pub fn diagnostic(&self) -> String {
        let text = if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// What `codesign -d` describes: a file or a running process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTarget<'a> {
    Path(&'a Path),
    Pid(u32),
}

/// What `pluginkit -m` says about the FSKit module
/// (agentharborfs `fskit_enablement::ModuleState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FskitModuleState {
    NotListed,
    Ignored,
    Listed { elected: bool },
}

/// The FSKit extension's enablement as the host observed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FskitObservation {
    /// Whether `enabledModules.plist` lists the module; `None` when the
    /// setting does not exist.
    pub setting_lists_module: Option<bool>,
    pub module: FskitModuleState,
}

/// The system operations the check needs. `ah-cli` runs the real tools on
/// macOS; tests script them.
pub trait InstallHost {
    /// `codesign --verify --deep --strict <path>`
    fn codesign_verify(&mut self, path: &Path) -> io::Result<CommandOutput>;
    /// `codesign -dvvv <path|pid>`
    fn codesign_describe(&mut self, target: CodeTarget<'_>) -> io::Result<CommandOutput>;
    /// `spctl --assess --type execute -vv <app>`
    fn spctl_assess(&mut self, app: &Path) -> io::Result<CommandOutput>;
    /// The FSKit module's enablement (the setting and `pluginkit -m`).
    fn fskit_extension(&mut self) -> io::Result<FskitObservation>;
    /// `launchctl print <target>`
    fn launchctl_print(&mut self, target: &str) -> io::Result<CommandOutput>;
    /// `launchctl print-disabled <domain>`
    fn launchctl_print_disabled(&mut self, domain: &str) -> io::Result<CommandOutput>;
    /// `security cms -D -i <profile>`
    fn decode_profile(&mut self, path: &Path) -> io::Result<CommandOutput>;
}

/// What and where to check.
#[derive(Debug, Clone)]
pub struct CheckInputs {
    /// The installed app (`/Applications/Agent Harbor.app`).
    pub app: PathBuf,
    /// The team every component must be signed by; without it, the app's
    /// own team (which must exist) is the reference.
    pub expected_team: Option<String>,
    /// The user's home; the FSKit round trip runs under it.
    pub home: PathBuf,
    /// The user's id (launchd's `gui/<uid>` domain).
    pub uid: u32,
    /// `/Library/LaunchDaemons`.
    pub launch_daemons_dir: PathBuf,
    /// The program the LaunchDaemon must run.
    pub daemon_program: PathBuf,
    /// The node-exporter textfile directory.
    pub textfile_dir: PathBuf,
    /// The time the check runs at.
    pub now: DateTime<Utc>,
}

impl CheckInputs {
    /// The installed layout, for `uid` and `home`.
    pub fn system(uid: u32, home: PathBuf, now: DateTime<Utc>) -> Self {
        Self {
            app: PathBuf::from(DEFAULT_APP_PATH),
            expected_team: None,
            home,
            uid,
            launch_daemons_dir: PathBuf::from("/Library/LaunchDaemons"),
            daemon_program: PathBuf::from(DEFAULT_DAEMON_PROGRAM),
            textfile_dir: PathBuf::from(DEFAULT_TEXTFILE_DIR),
            now,
        }
    }

    fn daemon_install_command(&self) -> String {
        format!(
            "sudo \"{}\" install",
            self.app.join(BUNDLED_DAEMON_REL).display()
        )
    }
}

/// Run every check and return the report. Never stops early: each component
/// is reported, so one failure does not hide another.
pub fn run_check(
    host: &mut dyn InstallHost,
    fs_provider: &dyn FsSnapshotProvider,
    inputs: &CheckInputs,
) -> Report {
    let mut report = Report::new(inputs.now, inputs.app.clone());

    let team = check_app(host, inputs, &mut report);
    report.team_id = team.clone();

    let extension_ok = check_fskit_extension(host, inputs, &mut report);
    check_fskit_mount(fs_provider, inputs, extension_ok, &mut report);
    check_login_item(host, inputs, team.as_deref(), &mut report);
    check_daemon(host, inputs, team.as_deref(), &mut report);
    check_profiles(host, inputs, &mut report);
    report
}

fn failed(report: &mut Report, component: &str, message: impl Into<String>) {
    report.push(ComponentResult::new(Status::Failed, component, message));
}

/// The app's bundle, signature and team. Returns the team the other
/// components are compared with.
fn check_app(
    host: &mut dyn InstallHost,
    inputs: &CheckInputs,
    report: &mut Report,
) -> Option<String> {
    let app = &inputs.app;
    if !app.join("Contents/Info.plist").is_file() {
        failed(
            report,
            component::APP,
            format!(
                "{} is not installed (no Contents/Info.plist)",
                app.display()
            ),
        );
        return inputs.expected_team.clone();
    }
    let mut problems = Vec::new();
    match host.codesign_verify(app) {
        Ok(out) if out.success() => {}
        Ok(out) => problems.push(format!(
            "codesign --verify --deep --strict rejects it: {}",
            out.diagnostic()
        )),
        Err(e) => problems.push(format!("codesign --verify could not run: {e}")),
    }
    let team = match host.codesign_describe(CodeTarget::Path(app)) {
        Ok(out) => codesign_team(&out.stderr).or_else(|| codesign_team(&out.stdout)),
        Err(e) => {
            problems.push(format!("codesign -d could not run: {e}"));
            None
        }
    };
    match (&team, &inputs.expected_team) {
        (None, _) => problems.push("it is not signed by a team (ad hoc or unsigned)".into()),
        (Some(t), Some(expected)) if t != expected => {
            problems.push(format!("it is signed by team {t}, expected {expected}"))
        }
        _ => {}
    }
    let mut assessment = String::new();
    match host.spctl_assess(app) {
        Ok(out) if out.success() => {
            // spctl prints e.g. "source=Notarized Developer ID" on stderr.
            assessment = codesign_field(&out.stderr, "source")
                .map(|s| format!(", spctl: {s}"))
                .unwrap_or_default();
        }
        Ok(out) => problems.push(format!(
            "spctl --assess --type execute rejects it: {}",
            out.diagnostic()
        )),
        Err(e) => problems.push(format!("spctl could not run: {e}")),
    }
    if problems.is_empty() {
        report.push(ComponentResult::new(
            Status::Ok,
            component::APP,
            format!(
                "{} is signed by team {}{assessment}",
                app.display(),
                team.as_deref().unwrap_or("?")
            ),
        ));
    } else {
        failed(
            report,
            component::APP,
            format!("{}: {}", app.display(), problems.join("; ")),
        );
    }
    inputs.expected_team.clone().or(team)
}

fn check_fskit_extension(
    host: &mut dyn InstallHost,
    inputs: &CheckInputs,
    report: &mut Report,
) -> bool {
    let appex = inputs.app.join(FSKIT_APPEX_REL);
    if !appex.is_dir() {
        failed(
            report,
            component::FSKIT_EXTENSION,
            format!("the bundle has no {}", appex.display()),
        );
        return false;
    }
    let observation = match host.fskit_extension() {
        Ok(o) => o,
        Err(e) => {
            failed(
                report,
                component::FSKIT_EXTENSION,
                format!("cannot read its state: {e}"),
            );
            return false;
        }
    };
    let mut problems = Vec::new();
    match observation.setting_lists_module {
        Some(true) => {}
        Some(false) => problems.push("the enabled-modules setting does not list it"),
        None => problems.push("there is no enabled-modules setting"),
    }
    match observation.module {
        FskitModuleState::Listed { .. } => {}
        FskitModuleState::Ignored => problems.push("pluginkit lists it as ignored (-)"),
        FskitModuleState::NotListed => problems.push("pluginkit does not list it (not registered)"),
    }
    if problems.is_empty() {
        report.push(ComponentResult::new(
            Status::Ok,
            component::FSKIT_EXTENSION,
            "enabled (setting and pluginkit)",
        ));
        true
    } else {
        failed(
            report,
            component::FSKIT_EXTENSION,
            format!(
                "not enabled: {}; run: \"{}\" system enable-extensions",
                problems.join("; "),
                inputs.app.join("Contents/Resources/cli/ah").display()
            ),
        );
        false
    }
}

fn check_fskit_mount(
    provider: &dyn FsSnapshotProvider,
    inputs: &CheckInputs,
    extension_ok: bool,
    report: &mut Report,
) {
    if !extension_ok {
        failed(
            report,
            component::FSKIT_MOUNT,
            "not attempted, because the FSKit extension is not enabled",
        );
        return;
    }
    let nanos = inputs.now.timestamp_nanos_opt().unwrap_or_default();
    let run = format!("run-{}-{nanos}", std::process::id());
    let base = inputs.home.join(FS_CHECK_DIR_REL).join(&run);
    if let Some(parent) = base.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            failed(
                report,
                component::FSKIT_MOUNT,
                format!("prepare: create {}: {e}", parent.display()),
            );
            return;
        }
    }
    match fs_roundtrip(
        provider,
        &base,
        &format!("agent-harbor install check {run}"),
    ) {
        Ok(summary) => report.push(ComponentResult::new(
            Status::Ok,
            component::FSKIT_MOUNT,
            summary,
        )),
        Err(e) => failed(report, component::FSKIT_MOUNT, e),
    }
}

/// A launchd service that must run a given build: shared by the login item
/// and the daemon.
struct ServiceExpectation<'a> {
    component: &'static str,
    service: &'a LaunchdService,
    /// The program launchd must run (exactly, or under this directory).
    program_ok: &'a dyn Fn(&str) -> bool,
    expected_program: String,
    /// The bundle's copy of the binary, whose build the process must be.
    bundle_binary: PathBuf,
    team: Option<&'a str>,
    remedy: String,
}

/// Check a loaded service: the line to report when it is as expected, else
/// the failure.
fn check_running_service(
    host: &mut dyn InstallHost,
    e: &ServiceExpectation<'_>,
) -> Result<String, String> {
    if !e.service.is_running() {
        return Err(format!(
            "loaded but not running (state = {}); {}",
            e.service.state.as_deref().unwrap_or("?"),
            e.remedy
        ));
    }
    let program = e.service.program.as_deref().unwrap_or("");
    if !(e.program_ok)(program) {
        return Err(format!(
            "launchd runs {program:?}, not {}; {}",
            e.expected_program, e.remedy
        ));
    }
    let pid = e.service.pid.unwrap_or_default();
    let describe =
        |host: &mut dyn InstallHost, target| -> Result<(Option<String>, Option<String>), String> {
            let out = host
                .codesign_describe(target)
                .map_err(|err| format!("codesign -d could not run: {err}"))?;
            let text = format!("{}\n{}", out.stderr, out.stdout);
            Ok((codesign_field(&text, "CDHash"), codesign_team(&text)))
        };
    let (running_hash, running_team) = describe(host, CodeTarget::Pid(pid))?;
    let (bundle_hash, _) = describe(host, CodeTarget::Path(&e.bundle_binary))?;
    match (&running_hash, &bundle_hash) {
        (Some(r), Some(b)) if r == b => {}
        _ => {
            return Err(format!(
                "the running process (pid {pid}) is not the installed build: its code directory hash is {}, {}'s is {}; {}",
                running_hash.as_deref().unwrap_or("unreadable"),
                e.bundle_binary.display(),
                bundle_hash.as_deref().unwrap_or("unreadable"),
                e.remedy
            ));
        }
    }
    if let Some(team) = e.team {
        if running_team.as_deref() != Some(team) {
            return Err(format!(
                "the running process (pid {pid}) is signed by team {}, not {team}",
                running_team.as_deref().unwrap_or("none")
            ));
        }
    }
    Ok(format!(
        "running (pid {pid}) {program}, the installed build{}",
        e.team.map(|t| format!(", team {t}")).unwrap_or_default()
    ))
}

fn check_login_item(
    host: &mut dyn InstallHost,
    inputs: &CheckInputs,
    team: Option<&str>,
    report: &mut Report,
) {
    let bundle_item = inputs.app.join(LOGIN_ITEM_REL);
    if !bundle_item.is_dir() {
        failed(
            report,
            component::LOGIN_ITEM,
            format!("the bundle has no {}", bundle_item.display()),
        );
        return;
    }
    let domain = format!("gui/{}", inputs.uid);
    let target = format!("{domain}/{LOGIN_ITEM_LABEL}");
    let executable = inputs.app.join(LOGIN_ITEM_EXECUTABLE_REL);
    let remedy = format!(
        "launch Agent Harbor once, or run: \"{}\" install --binary \"{}\"",
        executable.display(),
        executable.display()
    );
    let printed = match host.launchctl_print(&target) {
        Ok(out) => out,
        Err(e) => {
            return failed(
                report,
                component::LOGIN_ITEM,
                format!("launchctl print could not run: {e}"),
            );
        }
    };
    if !printed.success() {
        // Not loaded: switched off by the user (a consent), or never registered.
        let disabled = host
            .launchctl_print_disabled(&domain)
            .map(|o| launchd_label_disabled(&o.stdout, LOGIN_ITEM_LABEL))
            .unwrap_or(false);
        if disabled {
            report.push(ComponentResult::new(
                Status::PendingConsent,
                component::LOGIN_ITEM,
                "switched off: turn on \"Agent Harbor Background Process\" in System Settings > General > Login Items & Extensions (Allow in the Background)",
            ));
        } else {
            failed(
                report,
                component::LOGIN_ITEM,
                format!("launchd has no {target}; {remedy}"),
            );
        }
        return;
    }
    let service = parse_launchctl_print(&printed.stdout);
    let prefix = format!("{}/", bundle_item.display());
    let program_ok = |p: &str| p.starts_with(&prefix);
    let expectation = ServiceExpectation {
        component: component::LOGIN_ITEM,
        service: &service,
        program_ok: &program_ok,
        expected_program: format!("a program in {}", bundle_item.display()),
        bundle_binary: executable.clone(),
        team,
        remedy,
    };
    match check_running_service(host, &expectation) {
        Ok(msg) => report.push(ComponentResult::new(Status::Ok, expectation.component, msg)),
        Err(msg) => failed(report, expectation.component, msg),
    }
}

fn check_daemon(
    host: &mut dyn InstallHost,
    inputs: &CheckInputs,
    team: Option<&str>,
    report: &mut Report,
) {
    let install = inputs.daemon_install_command();
    let target = format!("system/{DAEMON_LABEL}");
    let printed = match host.launchctl_print(&target) {
        Ok(out) => out,
        Err(e) => {
            return failed(
                report,
                component::DAEMON,
                format!("launchctl print could not run: {e}"),
            );
        }
    };
    if !printed.success() {
        let plist = inputs.launch_daemons_dir.join(DAEMON_PLIST_FILE);
        if plist.exists() {
            failed(
                report,
                component::DAEMON,
                format!(
                    "{} is installed but launchd has not loaded {target}; rerun: {install}",
                    plist.display()
                ),
            );
        } else {
            // Installing it needs an administrator (PKG-AREQ8 item 7).
            report.push(ComponentResult::new(
                Status::PendingConsent,
                component::DAEMON,
                format!("not installed; an administrator must run: {install}"),
            ));
        }
        return;
    }
    let service = parse_launchctl_print(&printed.stdout);
    let expected = inputs.daemon_program.clone();
    let program_ok = |p: &str| Path::new(p) == expected;
    let expectation = ServiceExpectation {
        component: component::DAEMON,
        service: &service,
        program_ok: &program_ok,
        expected_program: expected.display().to_string(),
        bundle_binary: inputs.app.join(BUNDLED_DAEMON_REL),
        team,
        remedy: format!("rerun: {install}"),
    };
    match check_running_service(host, &expectation) {
        Ok(msg) => report.push(ComponentResult::new(Status::Ok, expectation.component, msg)),
        Err(msg) => failed(report, expectation.component, msg),
    }
}

/// Every `embedded.provisionprofile` in the bundle, sorted, relative to it.
/// Symlinks are not followed (a bundle's framework links point inside it).
fn embedded_profiles(app: &Path) -> io::Result<Vec<PathBuf>> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                walk(base, &path, out)?;
            } else if kind.is_file() && entry.file_name() == "embedded.provisionprofile" {
                out.push(path.strip_prefix(base).unwrap_or(&path).to_path_buf());
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(app, app, &mut out)?;
    out.sort();
    Ok(out)
}

fn check_profiles(host: &mut dyn InstallHost, inputs: &CheckInputs, report: &mut Report) {
    if !inputs.app.is_dir() {
        // The app's own failure already says it is missing.
        return;
    }
    let paths = match embedded_profiles(&inputs.app) {
        Ok(p) => p,
        Err(e) => {
            return failed(
                report,
                component::PROFILE,
                format!("cannot list the bundle: {e}"),
            );
        }
    };
    for rel in &paths {
        let decoded = host.decode_profile(&inputs.app.join(rel));
        let fields = match decoded {
            Ok(out) if out.success() => parse_profile_plist(&out.stdout),
            Ok(out) => Err(format!("security cms -D failed: {}", out.diagnostic())),
            Err(e) => Err(format!("security cms -D could not run: {e}")),
        };
        let fields = match fields {
            Ok(f) => f,
            Err(e) => {
                failed(
                    report,
                    component::PROFILE,
                    format!("{}: {e}", rel.display()),
                );
                continue;
            }
        };
        let name = fields.name.unwrap_or_else(|| rel.display().to_string());
        let remaining = fields.expiration - inputs.now;
        let days_left = remaining.num_days();
        let date = fields.expiration.format("%Y-%m-%d");
        let what = format!("\"{name}\" ({}) expires {date}", rel.display());
        let result = if remaining <= chrono::Duration::zero() {
            ComponentResult::new(
                Status::Failed,
                component::PROFILE,
                format!("{what}: expired; re-sign with renewed profiles"),
            )
        } else if days_left <= PROFILE_WARNING_DAYS {
            ComponentResult::new(
                Status::Warning,
                component::PROFILE,
                format!("{what}, in {days_left} days; renew it and re-sign before then"),
            )
        } else {
            ComponentResult::new(
                Status::Ok,
                component::PROFILE,
                format!("{what}, in {days_left} days"),
            )
        };
        report.push(result);
        report.profiles.push(ProfileInfo {
            name,
            path: rel.clone(),
            expires_at: fields.expiration,
            days_left,
        });
    }
    if paths.is_empty() {
        report.push(ComponentResult::new(
            Status::Ok,
            component::PROFILE,
            "the bundle embeds no provisioning profile",
        ));
    }
    match metrics::write_profile_metrics(&inputs.textfile_dir, &inputs.app, &report.profiles) {
        Ok(metrics::MetricWrite::Written(path)) => report.push(ComponentResult::new(
            Status::Ok,
            component::PROFILE_METRIC,
            format!("wrote {}", path.display()),
        )),
        Ok(metrics::MetricWrite::NoTextfileDir) => report.push(ComponentResult::new(
            Status::Ok,
            component::PROFILE_METRIC,
            format!(
                "not written: {} does not exist (no node-exporter on this Mac)",
                inputs.textfile_dir.display()
            ),
        )),
        Err(e) => report.push(ComponentResult::new(
            Status::Warning,
            component::PROFILE_METRIC,
            format!(
                "cannot write the expiry metric to {}: {e}",
                inputs.textfile_dir.display()
            ),
        )),
    }
}
