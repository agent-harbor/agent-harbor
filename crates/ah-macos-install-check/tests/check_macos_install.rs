// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah system check-macos-install`'s decisions (BPP-M4 (c), specs/Packaging.md
//! PKG-AREQ8 items 4 to 7 and 12), run against a scripted Mac.
//!
//! Mock justification. Two things are replaced, because the real ones change
//! or depend on system state a test must not touch and Linux does not have:
//!
//! - [`InstallHost`] answers `codesign`, `spctl`, `launchctl`, `pluginkit`
//!   and `security cms` with recorded output of the shapes those tools print
//!   (`parse.rs` documents each). Running them for real needs a Mac with the
//!   signed app installed, its daemon loaded as root and its login item in
//!   the user's launchd domain.
//! - The snapshot provider is a directory-copying stand-in for the
//!   AgentHarborFS FSKit provider: workspaces, snapshots and branches are
//!   real directories under the test's temporary home, so the round trip's
//!   writes, reads and cleanup are checked on a real filesystem; only the
//!   FSKit mount itself is not real.
//!
//! The bundle, the LaunchDaemons directory, the textfile directory and the
//! user's home are real directories under a temporary root, so the check's
//! own file reads and writes (the bundle layout, the profiles it finds, the
//! metric it writes, the round trip's directory) are real. The real run is
//! the post-deploy check on m4, then m3 (BPP-M4 Verification).

use ah_fs_snapshots_traits::{
    Error, FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result as FsResult,
    SnapshotInfo, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_macos_install_check::metrics::{PROFILE_EXPIRY_METRIC, PROFILE_METRIC_FILE};
use ah_macos_install_check::*;
use chrono::{DateTime, Duration, Utc};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const TEAM: &str = "ABCDE12345";
const UID: u32 = 501;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-23T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

// --- the scripted Mac ---------------------------------------------------------

#[derive(Clone)]
struct Mac {
    app: PathBuf,
    app_signature_ok: bool,
    app_team: Option<String>,
    spctl_ok: bool,
    fskit: FskitObservation,
    /// `launchctl print` output per target; absent = "Could not find service".
    services: HashMap<String, String>,
    disabled: Vec<String>,
    /// CDHash and team per described pid.
    pids: HashMap<u32, (String, String)>,
    /// CDHash per described file.
    files: HashMap<PathBuf, String>,
    /// Decoded profile per path.
    profiles: HashMap<PathBuf, String>,
}

struct Host {
    mac: Mac,
    calls: RefCell<Vec<String>>,
}

fn out(status: i32, stdout: &str, stderr: &str) -> io::Result<CommandOutput> {
    Ok(CommandOutput {
        status: Some(status),
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

impl InstallHost for Host {
    fn codesign_verify(&mut self, path: &Path) -> io::Result<CommandOutput> {
        self.calls.borrow_mut().push(format!("codesign --verify {}", path.display()));
        if self.mac.app_signature_ok {
            out(0, "", &format!("{}: valid on disk\n", path.display()))
        } else {
            out(
                1,
                "",
                &format!(
                    "{}: a sealed resource is missing or invalid\n",
                    path.display()
                ),
            )
        }
    }
    fn codesign_describe(&mut self, target: CodeTarget<'_>) -> io::Result<CommandOutput> {
        match target {
            CodeTarget::Path(p) if p == self.mac.app => {
                let team = self.mac.app_team.clone().unwrap_or_else(|| "not set".into());
                out(
                    0,
                    "",
                    &format!(
                        "Executable={}\nCDHash=aaaa\nTeamIdentifier={team}\n",
                        p.display()
                    ),
                )
            }
            CodeTarget::Path(p) => match self.mac.files.get(p) {
                Some(hash) => out(0, "", &format!("CDHash={hash}\nTeamIdentifier={TEAM}\n")),
                None => out(
                    1,
                    "",
                    &format!("{}: No such file or directory\n", p.display()),
                ),
            },
            CodeTarget::Pid(pid) => match self.mac.pids.get(&pid) {
                Some((hash, team)) => {
                    out(0, "", &format!("CDHash={hash}\nTeamIdentifier={team}\n"))
                }
                None => out(1, "", &format!("{pid}: no such process\n")),
            },
        }
    }
    fn spctl_assess(&mut self, app: &Path) -> io::Result<CommandOutput> {
        if self.mac.spctl_ok {
            out(
                0,
                "",
                &format!(
                    "{}: accepted\nsource=Notarized Developer ID\n",
                    app.display()
                ),
            )
        } else {
            out(3, "", &format!("{}: rejected\n", app.display()))
        }
    }
    fn fskit_extension(&mut self) -> io::Result<FskitObservation> {
        Ok(self.mac.fskit)
    }
    fn launchctl_print(&mut self, target: &str) -> io::Result<CommandOutput> {
        self.calls.borrow_mut().push(format!("launchctl print {target}"));
        match self.mac.services.get(target) {
            Some(text) => out(0, text, ""),
            None => out(
                113,
                "",
                &format!("Could not find service \"{target}\" in domain\n"),
            ),
        }
    }
    fn launchctl_print_disabled(&mut self, domain: &str) -> io::Result<CommandOutput> {
        let mut text = "disabled services = {\n\t\"com.apple.x\" => enabled\n".to_string();
        for label in &self.mac.disabled {
            text.push_str(&format!("\t\"{label}\" => disabled\n"));
        }
        text.push_str("}\n");
        let _ = domain;
        out(0, &text, "")
    }
    fn decode_profile(&mut self, path: &Path) -> io::Result<CommandOutput> {
        match self.mac.profiles.get(path) {
            Some(xml) => out(0, xml, ""),
            None => out(1, "", "security: unable to decode\n"),
        }
    }
}

fn service(target: &str, program: &str, pid: u32) -> String {
    format!(
        "{target} = {{\n\tactive count = 1\n\tstate = running\n\tprogram = {program}\n\targuments = {{\n\t\t{program}\n\t}}\n\tpid = {pid}\n}}\n"
    )
}

fn profile_xml(name: &str, expires: DateTime<Utc>) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<plist version=\"1.0\"><dict>\n\t<key>Entitlements</key>\n\t<dict><key>Name</key><string>nested</string></dict>\n\t<key>ExpirationDate</key>\n\t<date>{}</date>\n\t<key>Name</key>\n\t<string>{name}</string>\n</dict></plist>\n",
        expires.format("%Y-%m-%dT%H:%M:%SZ")
    )
}

// --- the stand-in snapshot provider ---------------------------------------------

#[derive(Default)]
struct DirProvider {
    root: PathBuf,
    state: Mutex<ProviderState>,
    fail_mount: bool,
    /// Branches show the workspace's current content, not the snapshot's.
    branch_sees_live_workspace: bool,
}

#[derive(Default)]
struct ProviderState {
    next: u32,
    workspaces: HashMap<String, PathBuf>,
    snapshots: HashMap<String, PathBuf>,
    cleaned: Vec<String>,
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()))?;
        } else {
            fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

impl DirProvider {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            ..Default::default()
        }
    }
    fn fresh(&self, kind: &str) -> (String, PathBuf) {
        let mut s = self.state.lock().unwrap();
        s.next += 1;
        let id = format!("{kind}-{}", s.next);
        (id.clone(), self.root.join(&id))
    }
    fn cleaned(&self) -> Vec<String> {
        self.state.lock().unwrap().cleaned.clone()
    }
}

impl FsSnapshotProvider for DirProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }
    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec![],
            metadata: HashMap::new(),
        }
    }
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> FsResult<PreparedWorkspace> {
        if self.fail_mount {
            return Err(Error::provider(
                "mount -F -t AgentHarborFS failed: extension not loaded",
            ));
        }
        let (token, dir) = self.fresh("ws");
        copy_dir(repo, &dir)?;
        self.state.lock().unwrap().workspaces.insert(token.clone(), dir.clone());
        Ok(PreparedWorkspace {
            exec_path: dir,
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: token,
        })
    }
    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> FsResult<SnapshotRef> {
        let (id, dir) = self.fresh("snap");
        copy_dir(&ws.exec_path, &dir)?;
        let mut meta = HashMap::new();
        meta.insert("ws".to_string(), ws.exec_path.display().to_string());
        self.state.lock().unwrap().snapshots.insert(id.clone(), dir);
        Ok(SnapshotRef {
            id,
            label: label.map(str::to_string),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta,
        })
    }
    fn mount_readonly(&self, _snap: &SnapshotRef) -> FsResult<PathBuf> {
        Err(Error::provider("not used"))
    }
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> FsResult<PreparedWorkspace> {
        let source = if self.branch_sees_live_workspace {
            PathBuf::from(&snap.meta["ws"])
        } else {
            self.state.lock().unwrap().snapshots[&snap.id].clone()
        };
        let (token, dir) = self.fresh("branch");
        copy_dir(&source, &dir)?;
        self.state.lock().unwrap().workspaces.insert(token.clone(), dir.clone());
        Ok(PreparedWorkspace {
            exec_path: dir,
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: token,
        })
    }
    fn list_snapshots(&self, _directory: &Path) -> FsResult<Vec<SnapshotInfo>> {
        Ok(vec![])
    }
    fn cleanup(&self, token: &str) -> FsResult<()> {
        let mut s = self.state.lock().unwrap();
        if let Some(dir) = s.workspaces.remove(token) {
            fs::remove_dir_all(dir)?;
        }
        s.cleaned.push(token.to_string());
        Ok(())
    }
}

// --- fixtures -------------------------------------------------------------------

struct World {
    _root: tempfile::TempDir,
    inputs: CheckInputs,
    mac: Mac,
    provider_root: PathBuf,
}

/// A healthy install: a notarized, team-signed bundle with every component,
/// the extension enabled, the login item and the staged daemon running the
/// bundle's builds, one profile 200 days from expiry, and a textfile directory.
fn healthy() -> World {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("Applications/Agent Harbor.app");
    for dir in [
        "Contents/MacOS",
        "Contents/Resources/cli",
        FSKIT_APPEX_REL,
        "Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS",
    ] {
        fs::create_dir_all(app.join(dir)).unwrap();
    }
    fs::write(app.join("Contents/Info.plist"), "<plist/>").unwrap();
    fs::write(app.join(BUNDLED_DAEMON_REL), "daemon").unwrap();
    fs::write(app.join(LOGIN_ITEM_EXECUTABLE_REL), "background").unwrap();
    let profile = app.join("Contents/embedded.provisionprofile");
    fs::write(&profile, "cms blob").unwrap();

    let home = root.path().join("Users/fleet");
    fs::create_dir_all(&home).unwrap();
    let launch_daemons = root.path().join("Library/LaunchDaemons");
    fs::create_dir_all(&launch_daemons).unwrap();
    fs::write(launch_daemons.join(DAEMON_PLIST_FILE), "<plist/>").unwrap();
    let textfile = root.path().join("textfile");
    fs::create_dir_all(&textfile).unwrap();
    let provider_root = root.path().join("provider");
    fs::create_dir_all(&provider_root).unwrap();

    let inputs = CheckInputs {
        app: app.clone(),
        expected_team: None,
        home,
        uid: UID,
        launch_daemons_dir: launch_daemons,
        daemon_program: PathBuf::from(DEFAULT_DAEMON_PROGRAM),
        textfile_dir: textfile,
        now: now(),
    };
    let login_target = format!("gui/{UID}/{LOGIN_ITEM_LABEL}");
    let daemon_target = format!("system/{DAEMON_LABEL}");
    let mac = Mac {
        app: app.clone(),
        app_signature_ok: true,
        app_team: Some(TEAM.into()),
        spctl_ok: true,
        fskit: FskitObservation {
            setting_lists_module: Some(true),
            module: FskitModuleState::Listed { elected: true },
        },
        services: HashMap::from([
            (
                login_target.clone(),
                service(
                    &login_target,
                    &app.join(LOGIN_ITEM_EXECUTABLE_REL).display().to_string(),
                    700,
                ),
            ),
            (
                daemon_target.clone(),
                service(&daemon_target, DEFAULT_DAEMON_PROGRAM, 800),
            ),
        ]),
        disabled: vec![],
        pids: HashMap::from([
            (700, ("bg01".to_string(), TEAM.to_string())),
            (800, ("dm01".to_string(), TEAM.to_string())),
        ]),
        files: HashMap::from([
            (app.join(LOGIN_ITEM_EXECUTABLE_REL), "bg01".to_string()),
            (app.join(BUNDLED_DAEMON_REL), "dm01".to_string()),
        ]),
        profiles: HashMap::from([(
            profile,
            profile_xml("Agent Harbor FSKit", now() + Duration::days(200)),
        )]),
    };
    World {
        _root: root,
        inputs,
        mac,
        provider_root,
    }
}

fn run(world: &World) -> (Report, Vec<String>) {
    run_with(world, DirProvider::new(&world.provider_root))
}

fn run_with(world: &World, provider: DirProvider) -> (Report, Vec<String>) {
    let mut host = Host {
        mac: world.mac.clone(),
        calls: RefCell::new(vec![]),
    };
    let report = run_check(&mut host, &provider, &world.inputs);
    (report, provider.cleaned())
}

fn status_of(report: &Report, component: &str) -> Vec<(Status, String)> {
    report
        .components
        .iter()
        .filter(|c| c.component == component)
        .map(|c| (c.status, c.message.clone()))
        .collect()
}

fn only(report: &Report, component: &str) -> (Status, String) {
    let found = status_of(report, component);
    assert_eq!(found.len(), 1, "{component}: {:#?}", report.components);
    found.into_iter().next().unwrap()
}

// --- tests ----------------------------------------------------------------------

#[test]
fn a_healthy_install_passes_every_component_and_exits_zero() {
    let world = healthy();
    let (report, cleaned) = run(&world);
    assert_eq!(report.result, Outcome::Passed, "{:#?}", report.components);
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.team_id.as_deref(), Some(TEAM));
    let names: Vec<&str> = report.components.iter().map(|c| c.component.as_str()).collect();
    assert_eq!(
        names,
        vec![
            component::APP,
            component::FSKIT_EXTENSION,
            component::FSKIT_MOUNT,
            component::LOGIN_ITEM,
            component::DAEMON,
            component::PROFILE,
            component::PROFILE_METRIC,
        ]
    );
    assert!(report.components.iter().all(|c| c.status == Status::Ok));
    assert!(only(&report, component::APP).1.contains("Notarized Developer ID"));

    // The round trip ran under the user's home and left nothing behind.
    assert_eq!(cleaned, vec!["branch-3".to_string(), "ws-1".to_string()]);
    let check_dir = world.inputs.home.join(FS_CHECK_DIR_REL);
    assert_eq!(fs::read_dir(&check_dir).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(&world.provider_root)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("ws"))
            .count(),
        0
    );

    // The expiry metric is in the textfile directory.
    let metric = fs::read_to_string(world.inputs.textfile_dir.join(PROFILE_METRIC_FILE)).unwrap();
    let expiry = (now() + Duration::days(200)).timestamp();
    assert!(
        metric.contains(&format!("{PROFILE_EXPIRY_METRIC}{{")),
        "{metric}"
    );
    assert!(metric.contains(&format!("profile=\"Agent Harbor FSKit\",path=\"Contents/embedded.provisionprofile\"}} {expiry}\n")), "{metric}");
    let lines = report.human_lines();
    assert!(lines.last().unwrap().starts_with("agent-harbor: check-macos-install passed:"));
}

#[test]
fn an_ad_hoc_or_wrong_team_bundle_fails_the_app() {
    let mut world = healthy();
    world.mac.app_team = None;
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::APP);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("not signed by a team"), "{message}");
    assert_eq!(report.exit_code(), 1);

    let mut world = healthy();
    world.inputs.expected_team = Some("ZZZZZ99999".into());
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::APP);
    assert_eq!(status, Status::Failed);
    assert!(
        message.contains("signed by team ABCDE12345, expected ZZZZZ99999"),
        "{message}"
    );
    // The other components are compared with the expected team too.
    assert_eq!(only(&report, component::DAEMON).0, Status::Failed);
}

#[test]
fn a_rejected_signature_or_assessment_fails_the_app_and_names_the_tool() {
    let mut world = healthy();
    world.mac.app_signature_ok = false;
    world.mac.spctl_ok = false;
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::APP);
    assert_eq!(status, Status::Failed);
    assert!(
        message.contains("codesign --verify --deep --strict rejects it"),
        "{message}"
    );
    assert!(
        message.contains("spctl --assess --type execute rejects it"),
        "{message}"
    );
    let line = report.human_lines()[0].clone();
    assert!(
        line.starts_with("agent-harbor: DEPLOY CHECK FAILED: app: "),
        "{line}"
    );
}

#[test]
fn a_missing_app_fails_loudly() {
    let mut world = healthy();
    fs::remove_dir_all(&world.inputs.app).unwrap();
    world.mac.app = world.inputs.app.clone();
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::APP);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("is not installed"), "{message}");
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn an_extension_that_is_not_enabled_fails_and_the_mount_is_named_not_skipped() {
    for (setting, module, expect) in [
        (
            Some(false),
            FskitModuleState::Listed { elected: true },
            "setting does not list it",
        ),
        (
            None,
            FskitModuleState::Listed { elected: false },
            "no enabled-modules setting",
        ),
        (Some(true), FskitModuleState::Ignored, "ignored"),
        (Some(true), FskitModuleState::NotListed, "not registered"),
    ] {
        let mut world = healthy();
        world.mac.fskit = FskitObservation {
            setting_lists_module: setting,
            module,
        };
        let (report, cleaned) = run(&world);
        let (status, message) = only(&report, component::FSKIT_EXTENSION);
        assert_eq!(status, Status::Failed);
        assert!(message.contains(expect), "{message}");
        assert!(message.contains("system enable-extensions"), "{message}");
        let (status, message) = only(&report, component::FSKIT_MOUNT);
        assert_eq!(status, Status::Failed);
        assert!(message.contains("not attempted"), "{message}");
        assert!(cleaned.is_empty());
        assert_eq!(report.exit_code(), 1);
    }
}

#[test]
fn a_bundle_without_the_extension_fails() {
    let world = healthy();
    fs::remove_dir_all(world.inputs.app.join(FSKIT_APPEX_REL)).unwrap();
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::FSKIT_EXTENSION);
    assert_eq!(status, Status::Failed);
    assert!(
        message.contains("AgentHarborFSKitExtension.appex"),
        "{message}"
    );
}

#[test]
fn a_mount_that_fails_is_reported_with_its_step() {
    let world = healthy();
    let mut provider = DirProvider::new(&world.provider_root);
    provider.fail_mount = true;
    let (report, _) = run_with(&world, provider);
    let (status, message) = only(&report, component::FSKIT_MOUNT);
    assert_eq!(status, Status::Failed);
    assert!(message.starts_with("mount: "), "{message}");
    assert!(message.contains("extension not loaded"), "{message}");
    assert_eq!(
        fs::read_dir(world.inputs.home.join(FS_CHECK_DIR_REL)).unwrap().count(),
        0
    );
}

#[test]
fn a_branch_that_does_not_show_the_snapshot_fails_and_everything_is_still_cleaned_up() {
    let world = healthy();
    let mut provider = DirProvider::new(&world.provider_root);
    provider.branch_sees_live_workspace = true;
    let (report, cleaned) = run_with(&world, provider);
    let (status, message) = only(&report, component::FSKIT_MOUNT);
    assert_eq!(status, Status::Failed);
    assert!(message.starts_with("branch: "), "{message}");
    assert!(message.contains("not the snapshot's"), "{message}");
    assert_eq!(
        cleaned.len(),
        2,
        "the branch and the workspace are cleaned up"
    );
    assert_eq!(
        fs::read_dir(world.inputs.home.join(FS_CHECK_DIR_REL)).unwrap().count(),
        0
    );
}

#[test]
fn an_uninstalled_daemon_is_pending_consent_naming_the_command_and_exits_zero() {
    let mut world = healthy();
    world.mac.services.remove(&format!("system/{DAEMON_LABEL}"));
    fs::remove_file(world.inputs.launch_daemons_dir.join(DAEMON_PLIST_FILE)).unwrap();
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::DAEMON);
    assert_eq!(status, Status::PendingConsent);
    let install = format!(
        "sudo \"{}\" install",
        world.inputs.app.join(BUNDLED_DAEMON_REL).display()
    );
    assert!(message.contains(&install), "{message}");
    assert_eq!(report.result, Outcome::PendingConsent);
    assert_eq!(report.exit_code(), 0);
    assert!(report.human_lines().contains(&format!(
        "agent-harbor: pending consent: privileged daemon: {message}"
    )));
}

#[test]
fn an_installed_but_unloaded_daemon_fails() {
    let mut world = healthy();
    world.mac.services.remove(&format!("system/{DAEMON_LABEL}"));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::DAEMON);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("has not loaded"), "{message}");
}

#[test]
fn a_daemon_running_from_inside_the_bundle_fails_and_names_the_reinstall() {
    // What the installer before the fix left: the plist runs the bundle's file.
    let mut world = healthy();
    let target = format!("system/{DAEMON_LABEL}");
    let in_bundle = world.inputs.app.join(BUNDLED_DAEMON_REL).display().to_string();
    world.mac.services.insert(target.clone(), service(&target, &in_bundle, 800));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::DAEMON);
    assert_eq!(status, Status::Failed);
    assert!(
        message.contains(&format!("launchd runs {in_bundle:?}")),
        "{message}"
    );
    assert!(message.contains("rerun: sudo"), "{message}");
}

#[test]
fn a_daemon_of_another_build_or_team_fails() {
    let mut world = healthy();
    world.mac.pids.insert(800, ("old0".into(), TEAM.into()));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::DAEMON);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("not the installed build"), "{message}");
    assert!(
        message.contains("old0") && message.contains("dm01"),
        "{message}"
    );

    let mut world = healthy();
    world.mac.pids.insert(800, ("dm01".into(), "OTHER00000".into()));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::DAEMON);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("signed by team OTHER00000"), "{message}");
}

#[test]
fn a_stopped_daemon_fails() {
    let mut world = healthy();
    let target = format!("system/{DAEMON_LABEL}");
    world.mac.services.insert(
        target.clone(),
        format!("{target} = {{\n\tstate = not running\n\tprogram = {DEFAULT_DAEMON_PROGRAM}\n}}\n"),
    );
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::DAEMON);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("not running"), "{message}");
}

#[test]
fn a_login_item_switched_off_in_system_settings_is_pending_consent() {
    let mut world = healthy();
    world.mac.services.remove(&format!("gui/{UID}/{LOGIN_ITEM_LABEL}"));
    world.mac.disabled.push(LOGIN_ITEM_LABEL.into());
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::LOGIN_ITEM);
    assert_eq!(status, Status::PendingConsent);
    assert!(message.contains("Login Items"), "{message}");
    assert_eq!(report.exit_code(), 0);
}

#[test]
fn an_unregistered_or_foreign_login_item_fails() {
    let mut world = healthy();
    world.mac.services.remove(&format!("gui/{UID}/{LOGIN_ITEM_LABEL}"));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::LOGIN_ITEM);
    assert_eq!(status, Status::Failed);
    assert!(
        message.contains("launchd has no gui/501/com.agent-harbor.background"),
        "{message}"
    );

    // Registered for another copy (an earlier Nix-installed one).
    let mut world = healthy();
    let target = format!("gui/{UID}/{LOGIN_ITEM_LABEL}");
    world.mac.services.insert(
        target.clone(),
        service(
            &target,
            "/nix/store/abc-agent-harbor/bin/ah-background",
            700,
        ),
    );
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::LOGIN_ITEM);
    assert_eq!(status, Status::Failed);
    assert!(
        message.contains("/nix/store/abc-agent-harbor/bin/ah-background"),
        "{message}"
    );
}

#[test]
fn a_profile_29_days_from_expiry_warns_writes_the_metric_and_exits_zero() {
    let mut world = healthy();
    let profile = world.inputs.app.join("Contents/embedded.provisionprofile");
    let expires = now() + Duration::days(29) + Duration::hours(1);
    world.mac.profiles.insert(profile, profile_xml("AH FSKit Dev", expires));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::PROFILE);
    assert_eq!(status, Status::Warning);
    assert!(message.contains("\"AH FSKit Dev\""), "{message}");
    assert!(
        message.contains(&expires.format("%Y-%m-%d").to_string()),
        "{message}"
    );
    assert!(message.contains("in 29 days"), "{message}");
    assert_eq!(report.exit_code(), 0);
    assert!(
        report
            .human_lines()
            .iter()
            .any(|l| l.starts_with("agent-harbor: DEPLOY CHECK WARNING: provisioning profile: "))
    );
    assert_eq!(report.profiles[0].days_left, 29);
    let metric = fs::read_to_string(world.inputs.textfile_dir.join(PROFILE_METRIC_FILE)).unwrap();
    assert!(
        metric.contains(&format!("}} {}\n", expires.timestamp())),
        "{metric}"
    );
}

#[test]
fn an_expired_profile_fails() {
    let mut world = healthy();
    let profile = world.inputs.app.join("Contents/embedded.provisionprofile");
    world
        .mac
        .profiles
        .insert(profile, profile_xml("AH FSKit", now() - Duration::days(1)));
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::PROFILE);
    assert_eq!(status, Status::Failed);
    assert!(message.contains("expired"), "{message}");
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn every_embedded_profile_is_checked() {
    let mut world = healthy();
    let ext_profile = world
        .inputs
        .app
        .join(FSKIT_APPEX_REL)
        .join("Contents/embedded.provisionprofile");
    fs::create_dir_all(ext_profile.parent().unwrap()).unwrap();
    fs::write(&ext_profile, "cms").unwrap();
    world.mac.profiles.insert(
        ext_profile,
        profile_xml("AH FSKit Extension", now() + Duration::days(5)),
    );
    let (report, _) = run(&world);
    let found = status_of(&report, component::PROFILE);
    assert_eq!(found.len(), 2, "{found:?}");
    // Sorted by path: the extension's (Contents/Extensions/…) comes first.
    assert_eq!(found[0].0, Status::Warning);
    assert!(
        found[0].1.contains("AgentHarborFSKitExtension.appex"),
        "{:?}",
        found[0]
    );
    assert_eq!(found[1].0, Status::Ok);
    assert!(
        found[1].1.contains("Contents/embedded.provisionprofile"),
        "{:?}",
        found[1]
    );
}

#[test]
fn no_textfile_directory_is_named_and_an_unwritable_one_warns() {
    let world = healthy();
    fs::remove_dir_all(&world.inputs.textfile_dir).unwrap();
    let (report, _) = run(&world);
    let (status, message) = only(&report, component::PROFILE_METRIC);
    assert_eq!(status, Status::Ok);
    assert!(message.contains("does not exist"), "{message}");

    // A file where the directory should be cannot be written into.
    let world = healthy();
    fs::remove_dir_all(&world.inputs.textfile_dir).unwrap();
    fs::create_dir_all(&world.inputs.textfile_dir).unwrap();
    fs::create_dir(world.inputs.textfile_dir.join(PROFILE_METRIC_FILE)).unwrap();
    let (report, _) = run(&world);
    let (status, _) = only(&report, component::PROFILE_METRIC);
    assert_eq!(status, Status::Warning);
    assert_eq!(report.exit_code(), 0);
}
