// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-899: agent-config delivery refuses symlinked path components at write
//! time and in teardown, for the files it creates and for the managed-home
//! settings files rule 2 merges into (`specs/Shared-Agent-Configuration/README.md`
//! § "Delivery: where translated artifacts go": a path that passes through a
//! symbolic link is refused).
//!
//! Each test plans with the real planner, then puts a symbolic link where the
//! plan expects a directory or a file before the delivery step runs, and
//! checks that the step refuses it and leaves what lies behind the link
//! byte-for-byte as it was. No mocks: real temporary directories and real
//! git repositories.

#![cfg(unix)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{
    AgentHome, DeliveryContext, DeliveryError, DeliveryPlan, DeliveryPlanner, DeliveryRule,
    LaunchSite, NativeSites, deliver,
};
use ah_agents::agent_config::keyed_files::{KeyedFile, KeyedFormat, KeyedMerge};

/// A per-test log under `.result/agent-config-delivery-beneath-tests/`, whose
/// path a failing assertion names.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.result/agent-config-delivery-beneath-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

fn git(dir: &Path, args: &[&str]) {
    use ah_process_output::ReliableOutput as _;
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_init(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "t@example.invalid"]);
    git(dir, &["config", "user.name", "T"]);
}

const SITES: NativeSites = NativeSites {
    launch: None,
    home: Some(".agent/commands"),
    workspace: Some(".agent/commands"),
};

/// A launch rooted in `root`: session directory `root/sessions/s1`, workspace
/// `root/ws`.
fn context(root: &Path, home: AgentHome) -> DeliveryContext {
    DeliveryContext {
        session_dir: root.join("sessions/s1"),
        home,
        workspace: root.join("ws"),
        first_turn: true,
    }
}

/// Plan one file, `new.md`, under `sites`, and check the rule it took.
fn plan_one(ctx: &DeliveryContext, sites: &NativeSites, rule: DeliveryRule) -> DeliveryPlan {
    let mut planner = DeliveryPlanner::new(ctx);
    let placed = planner.place(sites, Path::new("new.md"), b"delivered".to_vec()).unwrap();
    assert_eq!(placed.rule, rule);
    planner.finish()
}

/// Replace the directory `dir` with a symbolic link to `target`.
fn replace_with_link(dir: &Path, target: &Path) {
    fs::remove_dir_all(dir).unwrap();
    std::os::unix::fs::symlink(target, dir).unwrap();
}

/// Every file below `dir` with its bytes, for before-and-after comparison.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

/// The refusal must name the symbolic link it met.
fn assert_refused_at(error: &DeliveryError, link: &Path, log: &TestLog) {
    match error {
        DeliveryError::SymbolicLink { path } => {
            assert_eq!(path, link, "log: {}", log.path.display());
        }
        other => panic!(
            "expected a symbolic-link refusal at {}, got {other} (log: {})",
            link.display(),
            log.path.display()
        ),
    }
    assert!(
        error.to_string().contains("symbolic link"),
        "{error} (log: {})",
        log.path.display()
    );
}

/// SEC-899: a rule-3 file whose directory was replaced by a symbolic link to
/// a directory outside the workspace after planning is refused, and nothing
/// is created outside.
#[test]
fn delivery_refuses_a_symlinked_component_at_write_time() {
    let mut log = TestLog::new("delivery_refuses_a_symlinked_component_at_write_time");
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("ws");
    git_init(&ws);
    fs::create_dir_all(ws.join(".agent")).unwrap();
    let exclude_before = fs::read(ws.join(".git/info/exclude")).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
    let plan = plan_one(&ctx, &SITES, DeliveryRule::Workspace);
    log.record("plan", &plan);

    replace_with_link(&ws.join(".agent"), &outside);
    let error = deliver(&plan).unwrap_err();
    log.record("error", &error);
    assert_refused_at(&error, &ws.join(".agent"), &log);
    assert!(snapshot(&outside).is_empty(), "log: {}", log.path.display());
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "no directory is created outside (log: {})",
        log.path.display()
    );
    assert_eq!(
        fs::read(ws.join(".git/info/exclude")).unwrap(),
        exclude_before
    );
}

/// SEC-899: the same for rule 2: a managed home's directory replaced by a
/// symbolic link after planning is refused.
#[test]
fn delivery_refuses_a_symlinked_component_of_the_managed_home_at_write_time() {
    let mut log =
        TestLog::new("delivery_refuses_a_symlinked_component_of_the_managed_home_at_write_time");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".agent/commands")).unwrap();
    let outside = root.path().join("users-own-config");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.md"), b"the user's").unwrap();
    let before = snapshot(&outside);
    let ctx = context(root.path(), AgentHome::Managed(home.clone()));
    let plan = plan_one(&ctx, &SITES, DeliveryRule::ManagedHome);
    log.record("plan", &plan);

    replace_with_link(&home.join(".agent/commands"), &outside);
    let error = deliver(&plan).unwrap_err();
    log.record("error", &error);
    assert_refused_at(&error, &home.join(".agent/commands"), &log);
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
}

/// SEC-899: the same for rule 1: a session directory that is a symbolic link
/// by the time delivery creates it is refused as one, and nothing is created
/// where it points.
#[test]
fn delivery_refuses_a_symlinked_session_directory_at_write_time() {
    let mut log = TestLog::new("delivery_refuses_a_symlinked_session_directory_at_write_time");
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
    let sites = NativeSites {
        launch: Some(LaunchSite {
            dir: "add",
            inner: ".agent/commands",
            args: |dir| vec!["--add-dir".to_string(), dir.display().to_string()],
        }),
        ..NativeSites::default()
    };
    let plan = plan_one(&ctx, &sites, DeliveryRule::LaunchArgument);
    log.record("plan", &plan);

    fs::create_dir_all(root.path().join("sessions")).unwrap();
    std::os::unix::fs::symlink(&outside, &ctx.session_dir).unwrap();
    let error = deliver(&plan).unwrap_err();
    log.record("error", &error);
    assert_refused_at(&error, &ctx.session_dir, &log);
    assert!(snapshot(&outside).is_empty(), "log: {}", log.path.display());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
}

/// Plan a rule-3 file in a fresh repository, let `place_link` put a symbolic link
/// somewhere on the way to `info/exclude` (it returns the link and the
/// directory it points into), deliver, and check that delivery is refused at
/// the link, that what the link points to is unchanged, and that the
/// delivered file is gone again.
fn assert_exclude_refused(name: &str, place_link: impl FnOnce(&Path, &Path) -> (PathBuf, PathBuf)) {
    let mut log = TestLog::new(name);
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("ws");
    git_init(&ws);
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
    let plan = plan_one(&ctx, &SITES, DeliveryRule::Workspace);
    log.record("plan", &plan);

    let (link, behind) = place_link(&ws, &outside);
    let before = snapshot(&behind);
    log.record("behind the link before", &before);
    let error = deliver(&plan).unwrap_err();
    log.record("error", &error);
    assert_refused_at(&error, &link, &log);
    assert_eq!(
        snapshot(&behind),
        before,
        "the file behind the link is untouched (log: {})",
        log.path.display()
    );
    assert!(
        !ws.join(".agent/commands/new.md").exists(),
        "a refused delivery removes what it wrote (log: {})",
        log.path.display()
    );
}

/// SEC-899: the exclude file must be a regular file inside the repository's
/// git directory; a `.git` that is a symbolic link is refused.
#[test]
fn delivery_refuses_a_symlinked_git_directory() {
    assert_exclude_refused(
        "delivery_refuses_a_symlinked_git_directory",
        |ws, outside| {
            let real = outside.join("real-git");
            fs::rename(ws.join(".git"), &real).unwrap();
            std::os::unix::fs::symlink(&real, ws.join(".git")).unwrap();
            (ws.join(".git"), real)
        },
    );
}

/// SEC-899: a `.git/info` that is a symbolic link is refused.
#[test]
fn delivery_refuses_a_symlinked_git_info_directory() {
    assert_exclude_refused(
        "delivery_refuses_a_symlinked_git_info_directory",
        |ws, outside| {
            let real = outside.join("info");
            fs::rename(ws.join(".git/info"), &real).unwrap();
            std::os::unix::fs::symlink(&real, ws.join(".git/info")).unwrap();
            (ws.join(".git/info"), real)
        },
    );
}

/// SEC-899: a `.git/info/exclude` that is a symbolic link is refused.
#[test]
fn delivery_refuses_a_symlinked_exclude_file() {
    assert_exclude_refused(
        "delivery_refuses_a_symlinked_exclude_file",
        |ws, outside| {
            let real = outside.join("exclude");
            fs::write(&real, b"# someone else's file\nno-newline").unwrap();
            fs::remove_file(ws.join(".git/info/exclude")).unwrap();
            std::os::unix::fs::symlink(&real, ws.join(".git/info/exclude")).unwrap();
            (ws.join(".git/info/exclude"), outside.to_path_buf())
        },
    );
}

/// SEC-899: teardown reaches a delivered file the way delivery did. When the
/// file's directory has become a symbolic link to a directory holding a file
/// of the same name, that file survives and teardown reports the link; the
/// session's exclude block is still removed.
#[test]
fn teardown_leaves_a_symlinked_component_and_reports_it() {
    let mut log = TestLog::new("teardown_leaves_a_symlinked_component_and_reports_it");
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("ws");
    git_init(&ws);
    let exclude = ws.join(".git/info/exclude");
    let exclude_before = fs::read(&exclude).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("new.md"), b"not Agent Harbor's").unwrap();
    let before = snapshot(&outside);
    let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
    let plan = plan_one(&ctx, &SITES, DeliveryRule::Workspace);
    let mut delivered = deliver(&plan).unwrap();
    assert_eq!(
        fs::read(ws.join(".agent/commands/new.md")).unwrap(),
        b"delivered"
    );

    fs::rename(ws.join(".agent/commands"), root.path().join("displaced")).unwrap();
    std::os::unix::fs::symlink(&outside, ws.join(".agent/commands")).unwrap();
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::SymbolicLink { path } if *path == ws.join(".agent/commands")
        )),
        "teardown reports the link (log: {})",
        log.path.display()
    );
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
    assert!(
        ws.join(".agent/commands").symlink_metadata().unwrap().file_type().is_symlink(),
        "the link is left where it is"
    );
    assert_eq!(fs::read(&exclude).unwrap(), exclude_before);
    assert!(delivered.teardown().is_empty(), "teardown runs once");
}

/// The walk to `info/exclude` starts at the git directory git names: from a
/// linked worktree (`.git` is a file) that is the main repository's, and
/// from a subdirectory of a repository its path passes through `..`. Both
/// deliver, exclude and restore as before.
#[test]
fn delivery_excludes_from_a_worktree_and_a_subdirectory() {
    let mut log = TestLog::new("delivery_excludes_from_a_worktree_and_a_subdirectory");
    let root = tempfile::tempdir().unwrap();
    let main = root.path().join("main");
    git_init(&main);
    fs::write(main.join("README"), "r").unwrap();
    git(&main, &["add", "README"]);
    git(&main, &["commit", "-q", "-m", "init"]);
    let ws = root.path().join("ws");
    git(&main, &["worktree", "add", "-q", ws.to_str().unwrap()]);
    assert!(ws.join(".git").is_file(), "a linked worktree has a gitfile");
    let exclude = main.join(".git/info/exclude");
    let before = fs::read(&exclude).unwrap();

    let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
    let plan = plan_one(&ctx, &SITES, DeliveryRule::Workspace);
    log.record("worktree plan", &plan);
    let mut delivered = deliver(&plan).unwrap();
    let during = fs::read_to_string(&exclude).unwrap();
    assert!(during.contains("/.agent/commands/new.md"), "{during}");
    assert!(delivered.teardown().is_empty());
    assert_eq!(fs::read(&exclude).unwrap(), before);
    assert!(!ws.join(".agent/commands/new.md").exists());

    let sub = main.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let ctx = DeliveryContext {
        workspace: sub.clone(),
        ..context(root.path(), AgentHome::Host(root.path().join("home")))
    };
    let plan = plan_one(&ctx, &SITES, DeliveryRule::Workspace);
    log.record("subdirectory plan", &plan);
    let mut delivered = deliver(&plan).unwrap();
    let during = fs::read_to_string(&exclude).unwrap();
    assert!(during.contains("/sub/.agent/commands/new.md"), "{during}");
    assert!(delivered.teardown().is_empty());
    assert_eq!(fs::read(&exclude).unwrap(), before);
}

/// Plan, with the real planner, a rule-2 merge of `{"notifications": false}`
/// into `relative` in the managed home `home` (launch rooted in `root`),
/// written by delivery itself (`write`) or by the launcher's rewrite.
fn plan_merge(root: &Path, home: &Path, relative: &str, write: bool) -> DeliveryPlan {
    let ctx = context(root, AgentHome::Managed(home.to_path_buf()));
    let mut planner = DeliveryPlanner::new(&ctx);
    planner
        .merge_into_managed_file(
            home,
            KeyedFile {
                home: home.to_path_buf(),
                path: home.join(relative),
                format: KeyedFormat::Json,
                values: serde_json::json!({"notifications": false}),
                write,
                merge: KeyedMerge::Keys,
            },
        )
        .expect("the merge is planned");
    let plan = planner.finish();
    assert_eq!(plan.keyed_files.len(), 1, "{plan:?}");
    plan
}

/// SEC-899: the settings merge refuses a directory of the settings file's
/// path that became a symbolic link after planning: an existing file behind
/// it is neither read nor rewritten, and no directory is created behind it
/// for a file that is still missing.
#[test]
fn the_settings_merge_refuses_a_symlinked_directory_component() {
    let mut log = TestLog::new("the_settings_merge_refuses_a_symlinked_directory_component");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    fs::write(home.join(".cursor/cli-config.json"), br#"{"authInfo": {}}"#).unwrap();
    let outside = root.path().join("users-own-cursor");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("cli-config.json"),
        br#"{"notifications": "the user's own", "keep": 1}"#,
    )
    .unwrap();
    let before = snapshot(&outside);

    // The file exists: it would be rewritten behind the link.
    let plan = plan_merge(root.path(), &home, ".cursor/cli-config.json", true);
    log.record("plan", &plan);
    replace_with_link(&home.join(".cursor"), &outside);
    let error = deliver(&plan).unwrap_err();
    log.record("error", &error);
    assert_refused_at(&error, &home.join(".cursor"), &log);
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());

    // The file and its directory are missing: the directory would be
    // created behind the link.
    fs::create_dir_all(home.join(".config")).unwrap();
    let plan = plan_merge(root.path(), &home, ".config/agent/settings.json", true);
    log.record("plan of a missing file", &plan);
    replace_with_link(&home.join(".config"), &outside);
    let error = deliver(&plan).unwrap_err();
    log.record("error for a missing file", &error);
    assert_refused_at(&error, &home.join(".config"), &log);
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
    assert!(
        !outside.join("agent").exists(),
        "no directory is created behind the link (log: {})",
        log.path.display()
    );
}

/// SEC-899: the settings merge refuses a settings file that became a
/// symbolic link to a file outside the managed home after planning, whether
/// delivery writes the file or only records its values for the launcher's
/// rewrite; the file outside keeps its bytes and the link stays.
#[test]
fn the_settings_merge_refuses_a_symlinked_settings_file() {
    let mut log = TestLog::new("the_settings_merge_refuses_a_symlinked_settings_file");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let file = home.join(".cursor/cli-config.json");
    fs::write(&file, br#"{"authInfo": {}}"#).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let target = outside.join("settings.json");
    fs::write(&target, br#"{"notifications": "the user's own"}"#).unwrap();
    let before = snapshot(&outside);

    let plan = plan_merge(root.path(), &home, ".cursor/cli-config.json", true);
    log.record("plan", &plan);
    // A file the launcher rewrites is only read at delivery; that read is
    // refused the same way.
    let recording = plan_merge(root.path(), &home, ".cursor/cli-config.json", false);
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    let error = deliver(&plan).unwrap_err();
    log.record("error", &error);
    assert_refused_at(&error, &file, &log);
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
    assert!(file.symlink_metadata().unwrap().file_type().is_symlink());

    let error = deliver(&recording).unwrap_err();
    log.record("error when only recording", &error);
    assert_refused_at(&error, &file, &log);
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
}

/// SEC-899: teardown reaches the settings file the way delivery did. When
/// the directory of a file delivery created has become a symbolic link to a
/// directory holding a file of the same name with only the session's value,
/// that file is not removed, and teardown reports the link.
#[test]
fn settings_teardown_leaves_a_symlinked_directory_component_and_reports_it() {
    let mut log =
        TestLog::new("settings_teardown_leaves_a_symlinked_directory_component_and_reports_it");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    // Exactly what the session writes: removing the session's value would
    // leave it empty, and a file delivery created is then removed.
    fs::write(
        outside.join("cli-config.json"),
        br#"{"notifications": false}"#,
    )
    .unwrap();
    let before = snapshot(&outside);

    let plan = plan_merge(root.path(), &home, ".cursor/cli-config.json", true);
    let mut delivered = deliver(&plan).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(home.join(".cursor/cli-config.json")).unwrap()
        )
        .unwrap(),
        serde_json::json!({"notifications": false})
    );
    fs::rename(home.join(".cursor"), root.path().join("displaced")).unwrap();
    std::os::unix::fs::symlink(&outside, home.join(".cursor")).unwrap();
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert_eq!(
        snapshot(&outside),
        before,
        "the file behind the link survives (log: {})",
        log.path.display()
    );
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::SymbolicLink { path } if *path == home.join(".cursor")
        )),
        "teardown reports the link (log: {})",
        log.path.display()
    );
}

/// SEC-899: when a settings file that existed before the session has become
/// a symbolic link to a file outside the managed home, teardown does not
/// rewrite that file, leaves the link, and reports it.
#[test]
fn settings_teardown_leaves_a_symlinked_settings_file_and_reports_it() {
    let mut log = TestLog::new("settings_teardown_leaves_a_symlinked_settings_file_and_reports_it");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let file = home.join(".cursor/cli-config.json");
    fs::write(&file, br#"{"authInfo": {}}"#).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("settings.json"),
        br#"{"notifications": false, "keep": 1}"#,
    )
    .unwrap();
    let before = snapshot(&outside);

    let plan = plan_merge(root.path(), &home, ".cursor/cli-config.json", true);
    let mut delivered = deliver(&plan).unwrap();
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(outside.join("settings.json"), &file).unwrap();
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert_eq!(
        snapshot(&outside),
        before,
        "the file behind the link is not rewritten (log: {})",
        log.path.display()
    );
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::SymbolicLink { path } if *path == file
        )),
        "teardown reports the link (log: {})",
        log.path.display()
    );
    assert!(file.symlink_metadata().unwrap().file_type().is_symlink());
}

/// Whether `path` is a regular file with exactly one name.
fn assert_single_regular_file(path: &Path, log: &TestLog) {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = fs::symlink_metadata(path).unwrap();
    assert!(
        metadata.file_type().is_file(),
        "{} is a regular file (log: {})",
        path.display(),
        log.path.display()
    );
    assert_eq!(
        metadata.nlink(),
        1,
        "{} has one name (log: {})",
        path.display(),
        log.path.display()
    );
}

/// The permission bits of `path`.
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// SEC-899: teardown puts a settings file the session added keys to (so the
/// restored document is shorter than the merged one) back byte for byte as
/// it was, with its permissions, as a regular file with one name at the
/// same path. The file is in the merge's own rendering: restore re-renders
/// the document key by key, so only such a file comes back byte for byte.
#[test]
fn settings_teardown_restores_the_original_bytes() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::new("settings_teardown_restores_the_original_bytes");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let file = home.join(".cursor/cli-config.json");
    // Written in the merge's own rendering, so that restoring the agent's
    // values reproduces it exactly.
    let original = serde_json::to_string_pretty(
        &serde_json::json!({"authInfo": {"email": "e@example.invalid"}, "notifications": true}),
    )
    .unwrap();
    fs::write(&file, &original).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();

    let ctx = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&ctx);
    planner
        .merge_into_managed_file(
            &home,
            KeyedFile {
                home: home.clone(),
                path: file.clone(),
                format: KeyedFormat::Json,
                values: serde_json::json!({
                    "notifications": false,
                    "attribution": {"attributeCommitsToAgent": false},
                }),
                write: true,
                merge: KeyedMerge::Keys,
            },
        )
        .expect("the merge is planned");
    let mut delivered = deliver(&planner.finish()).unwrap();
    let during = fs::read_to_string(&file).unwrap();
    log.record("during", &during);
    assert!(
        during.len() > original.len(),
        "the session's values were merged in (log: {})",
        log.path.display()
    );
    assert_eq!(mode(&file), 0o640, "log: {}", log.path.display());

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(errors.is_empty(), "log: {}", log.path.display());
    let after = fs::read_to_string(&file).unwrap();
    log.record("after", &after);
    assert_eq!(after, original, "log: {}", log.path.display());
    assert_eq!(mode(&file), 0o640, "log: {}", log.path.display());
    assert_single_regular_file(&file, &log);
}

/// SEC-899: a file delivery rewrites is replaced as a whole, never written
/// in place: a reader that opened the settings file or `info/exclude`
/// before the rewrite still reads the bytes it opened, at delivery and at
/// teardown. Each file keeps its permissions, and `info/exclude` comes back
/// byte for byte.
#[test]
fn rewrites_replace_the_file_and_keep_its_mode() {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::new("rewrites_replace_the_file_and_keep_its_mode");
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("ws");
    git_init(&ws);
    let exclude = ws.join(".git/info/exclude");
    fs::write(&exclude, b"# the user's own\nno-newline").unwrap();
    fs::set_permissions(&exclude, fs::Permissions::from_mode(0o640)).unwrap();
    let exclude_before = fs::read(&exclude).unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let settings = home.join(".cursor/cli-config.json");
    let settings_before =
        serde_json::to_string_pretty(&serde_json::json!({"authInfo": {}})).unwrap();
    fs::write(&settings, &settings_before).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();

    let ctx = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&ctx);
    let workspace_only = NativeSites {
        workspace: Some(".agent/commands"),
        ..NativeSites::default()
    };
    let placed = planner
        .place(&workspace_only, Path::new("new.md"), b"delivered".to_vec())
        .unwrap();
    assert_eq!(placed.rule, DeliveryRule::Workspace);
    planner
        .merge_into_managed_file(
            &home,
            KeyedFile {
                home: home.clone(),
                path: settings.clone(),
                format: KeyedFormat::Json,
                values: serde_json::json!({"notifications": false}),
                write: true,
                merge: KeyedMerge::Keys,
            },
        )
        .expect("the merge is planned");
    let plan = planner.finish();
    log.record("plan", &plan);

    let read_through = |mut handle: fs::File| {
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes).unwrap();
        bytes
    };
    let exclude_reader = fs::File::open(&exclude).unwrap();
    let settings_reader = fs::File::open(&settings).unwrap();
    let mut delivered = deliver(&plan).unwrap();
    let exclude_during = fs::read(&exclude).unwrap();
    let settings_during = fs::read(&settings).unwrap();
    log.record(
        "during",
        (
            String::from_utf8_lossy(&exclude_during),
            String::from_utf8_lossy(&settings_during),
        ),
    );
    assert_ne!(exclude_during, exclude_before);
    assert_ne!(settings_during, settings_before.as_bytes());
    assert_eq!(
        read_through(exclude_reader),
        exclude_before,
        "info/exclude was replaced, not written in place (log: {})",
        log.path.display()
    );
    assert_eq!(
        read_through(settings_reader),
        settings_before.as_bytes(),
        "the settings file was replaced, not written in place (log: {})",
        log.path.display()
    );
    assert_eq!(mode(&exclude), 0o640, "log: {}", log.path.display());
    assert_eq!(mode(&settings), 0o600, "log: {}", log.path.display());

    let exclude_reader = fs::File::open(&exclude).unwrap();
    let settings_reader = fs::File::open(&settings).unwrap();
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(errors.is_empty(), "log: {}", log.path.display());
    assert_eq!(
        read_through(exclude_reader),
        exclude_during,
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        read_through(settings_reader),
        settings_during,
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read(&exclude).unwrap(),
        exclude_before,
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read_to_string(&settings).unwrap(),
        settings_before,
        "log: {}",
        log.path.display()
    );
    assert_eq!(mode(&exclude), 0o640, "log: {}", log.path.display());
    assert_eq!(mode(&settings), 0o600, "log: {}", log.path.display());
    assert_single_regular_file(&exclude, &log);
    assert_single_regular_file(&settings, &log);
    let leftovers: Vec<_> = fs::read_dir(ws.join(".git/info"))
        .unwrap()
        .chain(fs::read_dir(home.join(".cursor")).unwrap())
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "{leftovers:?} (log: {})",
        log.path.display()
    );
}

/// The delivery roots a launch writes below, each set up so that the plan
/// records it: the workspace (rule 3), the managed home (a rule-2 file, and
/// the settings merge), and the directory holding the session directory
/// (rule 1).
#[derive(Clone, Copy, Debug)]
enum RootCase {
    Workspace,
    HomeFile,
    SettingsMerge,
    SessionParent,
}

const ROOT_CASES: [RootCase; 4] = [
    RootCase::Workspace,
    RootCase::HomeFile,
    RootCase::SettingsMerge,
    RootCase::SessionParent,
];

/// Plan `case` in `root` with the real planner; the plan and the root it
/// writes below.
fn plan_root_case(root: &Path, case: RootCase) -> (DeliveryPlan, PathBuf) {
    let home = root.join("home");
    match case {
        RootCase::Workspace => {
            git_init(&root.join("ws"));
            let ctx = context(root, AgentHome::Host(home));
            (
                plan_one(&ctx, &SITES, DeliveryRule::Workspace),
                root.join("ws"),
            )
        }
        RootCase::HomeFile => {
            fs::create_dir_all(&home).unwrap();
            let ctx = context(root, AgentHome::Managed(home.clone()));
            (plan_one(&ctx, &SITES, DeliveryRule::ManagedHome), home)
        }
        RootCase::SettingsMerge => {
            fs::create_dir_all(home.join(".cursor")).unwrap();
            fs::write(home.join(".cursor/cli-config.json"), br#"{"authInfo": {}}"#).unwrap();
            (
                plan_merge(root, &home, ".cursor/cli-config.json", true),
                home,
            )
        }
        RootCase::SessionParent => {
            fs::create_dir_all(root.join("sessions")).unwrap();
            let ctx = context(root, AgentHome::Host(home));
            let sites = NativeSites {
                launch: Some(LaunchSite {
                    dir: "add",
                    inner: ".agent/commands",
                    args: |dir| vec!["--add-dir".to_string(), dir.display().to_string()],
                }),
                ..NativeSites::default()
            };
            (
                plan_one(&ctx, &sites, DeliveryRule::LaunchArgument),
                root.join("sessions"),
            )
        }
    }
}

/// SEC-899: a delivery root that became a symbolic link after planning (to
/// the very directory that was planned, moved aside) is refused, and nothing
/// is written behind it.
#[test]
fn delivery_refuses_a_delivery_root_replaced_by_a_symbolic_link() {
    let mut log = TestLog::new("delivery_refuses_a_delivery_root_replaced_by_a_symbolic_link");
    for case in ROOT_CASES {
        let tmp = tempfile::tempdir().unwrap();
        let (plan, root) = plan_root_case(tmp.path(), case);
        log.record(&format!("{case:?} plan"), &plan);
        let moved = tmp.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &root).unwrap();
        let before = snapshot(&moved);
        let error = deliver(&plan).unwrap_err();
        log.record(&format!("{case:?} error"), &error);
        assert_refused_at(&error, &root, &log);
        assert_eq!(
            snapshot(&moved),
            before,
            "{case:?} (log: {})",
            log.path.display()
        );
        assert_eq!(
            fs::read_dir(&moved).unwrap().count(),
            usize::from(!matches!(
                case,
                RootCase::HomeFile | RootCase::SessionParent
            )),
            "{case:?}: nothing is created behind the link (log: {})",
            log.path.display()
        );
    }
}

/// SEC-899: a delivery root that is another directory than the one planned
/// (the planned one moved aside, a new one made in its place) is refused as
/// not the planned delivery root, and nothing is written in either.
#[test]
fn delivery_refuses_a_delivery_root_that_is_not_the_planned_directory() {
    let mut log =
        TestLog::new("delivery_refuses_a_delivery_root_that_is_not_the_planned_directory");
    for case in ROOT_CASES {
        let tmp = tempfile::tempdir().unwrap();
        let (plan, root) = plan_root_case(tmp.path(), case);
        log.record(&format!("{case:?} plan"), &plan);
        let moved = tmp.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        fs::create_dir(&root).unwrap();
        let before = snapshot(&moved);
        let error = deliver(&plan).unwrap_err();
        log.record(&format!("{case:?} error"), &error);
        match &error {
            DeliveryError::NotPlannedRoot { path } => {
                assert_eq!(path, &root, "{case:?} (log: {})", log.path.display());
            }
            other => panic!(
                "{case:?}: expected a refusal of the root, got {other} (log: {})",
                log.path.display()
            ),
        }
        assert!(
            error.to_string().contains("is not the planned delivery root"),
            "{error}"
        );
        assert_eq!(
            snapshot(&moved),
            before,
            "{case:?} (log: {})",
            log.path.display()
        );
        assert!(
            fs::read_dir(&root).unwrap().next().is_none(),
            "{case:?}: nothing is created in the other directory (log: {})",
            log.path.display()
        );
    }
}

/// SEC-899: teardown reaches what delivery wrote only from the root it
/// wrote into. When the workspace is another directory by then, holding a
/// file at the delivered file's path, that file survives, and teardown
/// reports the root.
#[test]
fn teardown_refuses_a_delivery_root_that_is_not_the_one_delivery_wrote_into() {
    let mut log =
        TestLog::new("teardown_refuses_a_delivery_root_that_is_not_the_one_delivery_wrote_into");
    let tmp = tempfile::tempdir().unwrap();
    let (plan, ws) = plan_root_case(tmp.path(), RootCase::Workspace);
    let mut delivered = deliver(&plan).unwrap();
    assert_eq!(
        fs::read(ws.join(".agent/commands/new.md")).unwrap(),
        b"delivered"
    );

    fs::rename(&ws, tmp.path().join("moved")).unwrap();
    fs::create_dir_all(ws.join(".agent/commands")).unwrap();
    fs::write(ws.join(".agent/commands/new.md"), b"not Agent Harbor's").unwrap();
    let before = snapshot(&ws);
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::NotPlannedRoot { path } if *path == ws
        )),
        "teardown reports the root (log: {})",
        log.path.display()
    );
    assert_eq!(snapshot(&ws), before, "log: {}", log.path.display());
}

/// SEC-899: a delivered file that has gained another hard link by teardown
/// is not removed: its other name keeps the same bytes, and teardown
/// reports the file.
#[test]
fn teardown_leaves_a_hard_linked_delivered_file_and_reports_it() {
    let mut log = TestLog::new("teardown_leaves_a_hard_linked_delivered_file_and_reports_it");
    let tmp = tempfile::tempdir().unwrap();
    let (plan, ws) = plan_root_case(tmp.path(), RootCase::Workspace);
    let mut delivered = deliver(&plan).unwrap();
    let file = ws.join(".agent/commands/new.md");
    let other = tmp.path().join("other-name.md");
    fs::hard_link(&file, &other).unwrap();

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::HardLinked { path } if *path == file
        )),
        "teardown reports the file (log: {})",
        log.path.display()
    );
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("has more than one hard link")),
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read(&other).unwrap(),
        b"delivered",
        "log: {}",
        log.path.display()
    );
    assert!(
        file.exists(),
        "the file is left (log: {})",
        log.path.display()
    );
}

/// SEC-899: a settings file with another hard link is neither rewritten by
/// the merge nor by its restore: the other name keeps its bytes, and the
/// refusal is reported.
#[test]
fn the_settings_merge_and_restore_refuse_a_hard_linked_settings_file() {
    let mut log = TestLog::new("the_settings_merge_and_restore_refuse_a_hard_linked_settings_file");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let file = home.join(".cursor/cli-config.json");
    fs::write(&file, br#"{"authInfo": {}}"#).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();

    // At the merge.
    let plan = plan_merge(root.path(), &home, ".cursor/cli-config.json", true);
    log.record("plan", &plan);
    fs::hard_link(&file, outside.join("settings.json")).unwrap();
    let before = snapshot(&outside);
    let error = deliver(&plan).unwrap_err();
    log.record("merge error", &error);
    assert!(
        matches!(&error, DeliveryError::HardLinked { path } if *path == file),
        "{error} (log: {})",
        log.path.display()
    );
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
    fs::remove_file(outside.join("settings.json")).unwrap();

    // At the restore.
    let plan = plan_merge(root.path(), &home, ".cursor/cli-config.json", true);
    let mut delivered = deliver(&plan).unwrap();
    let during = fs::read(&file).unwrap();
    fs::hard_link(&file, outside.join("settings.json")).unwrap();
    let errors = delivered.teardown();
    log.record("restore errors", &errors);
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::HardLinked { path } if *path == file
        )),
        "teardown reports the file (log: {})",
        log.path.display()
    );
    assert_eq!(
        fs::read(outside.join("settings.json")).unwrap(),
        during,
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read(&file).unwrap(),
        during,
        "log: {}",
        log.path.display()
    );
}

/// SEC-899: an `info/exclude` with another hard link is neither rewritten
/// at delivery nor at teardown: the other name keeps its bytes, and the
/// refusal is reported.
#[test]
fn delivery_and_teardown_refuse_a_hard_linked_exclude_file() {
    let mut log = TestLog::new("delivery_and_teardown_refuse_a_hard_linked_exclude_file");
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();

    // At delivery.
    let (plan, ws) = plan_root_case(tmp.path(), RootCase::Workspace);
    log.record("plan", &plan);
    let exclude = ws.join(".git/info/exclude");
    fs::hard_link(&exclude, outside.join("exclude")).unwrap();
    let before = snapshot(&outside);
    let error = deliver(&plan).unwrap_err();
    log.record("delivery error", &error);
    assert!(
        matches!(&error, DeliveryError::HardLinked { path } if *path == exclude),
        "{error} (log: {})",
        log.path.display()
    );
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
    assert!(
        !ws.join(".agent/commands/new.md").exists(),
        "a refused delivery removes what it wrote (log: {})",
        log.path.display()
    );
    fs::remove_file(outside.join("exclude")).unwrap();

    // At teardown.
    let mut delivered = deliver(&plan).unwrap();
    let during = fs::read(&exclude).unwrap();
    fs::hard_link(&exclude, outside.join("exclude")).unwrap();
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::HardLinked { path } if *path == exclude
        )),
        "teardown reports the file (log: {})",
        log.path.display()
    );
    assert_eq!(
        fs::read(outside.join("exclude")).unwrap(),
        during,
        "log: {}",
        log.path.display()
    );
}

/// Deliver a rule-1 plan (the session directory `root/sessions/s1`) and
/// return it with the delivered session directory.
fn deliver_session_directory(
    root: &Path,
    log: &mut TestLog,
) -> (
    ah_agents::agent_config::delivery::DeliveredAgentConfig,
    PathBuf,
) {
    let (plan, _) = plan_root_case(root, RootCase::SessionParent);
    log.record("plan", &plan);
    let delivered = deliver(&plan).unwrap();
    let session_dir = plan.session_dir.clone();
    assert_eq!(
        fs::read(session_dir.join("add/.agent/commands/new.md")).unwrap(),
        b"delivered",
        "log: {}",
        log.path.display()
    );
    (delivered, session_dir)
}

/// An outside directory holding files laid out as `layout` names them
/// (relative path, bytes).
fn outside_with(dir: &Path, layout: &[(&str, &[u8])]) {
    for (relative, bytes) in layout {
        let path = dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

/// Teardown after `place_link` put a symbolic link at the session
/// directory's parent or at the session directory itself (it returns the
/// link): the link is reported and left, and the outside directory, laid
/// out like the session directory, keeps every file.
fn assert_session_teardown_refused(name: &str, place_link: impl FnOnce(&Path, &Path) -> PathBuf) {
    let mut log = TestLog::new(name);
    let tmp = tempfile::tempdir().unwrap();
    let (mut delivered, session_dir) = deliver_session_directory(tmp.path(), &mut log);
    let outside = tmp.path().join("outside");
    outside_with(
        &outside,
        &[
            ("s1/add/.agent/commands/new.md", b"not Agent Harbor's"),
            ("s1/keep.txt", b"keep"),
            ("add/.agent/commands/new.md", b"not Agent Harbor's either"),
            ("keep.txt", b"keep too"),
        ],
    );
    let before = snapshot(&outside);
    let link = place_link(&session_dir, &outside);

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.iter().any(|error| matches!(
            error,
            DeliveryError::SymbolicLink { path } if *path == link
        )),
        "teardown reports the link at {} (log: {})",
        link.display(),
        log.path.display()
    );
    assert_eq!(
        snapshot(&outside),
        before,
        "nothing outside is removed (log: {})",
        log.path.display()
    );
    assert!(
        link.symlink_metadata().unwrap().file_type().is_symlink(),
        "the link is left where it is (log: {})",
        log.path.display()
    );
}

/// SEC-899: teardown removes the session directory through the walk from
/// the directory that holds it. When that directory has become a symbolic
/// link to an outside directory holding a directory of the same name,
/// nothing there is removed and teardown reports the link.
#[test]
fn session_teardown_leaves_a_symlinked_session_parent_and_reports_it() {
    assert_session_teardown_refused(
        "session_teardown_leaves_a_symlinked_session_parent_and_reports_it",
        |session_dir, outside| {
            let parent = session_dir.parent().unwrap();
            fs::rename(parent, parent.with_file_name("sessions-moved")).unwrap();
            std::os::unix::fs::symlink(outside, parent).unwrap();
            parent.to_path_buf()
        },
    );
}

/// SEC-899: the same when the session directory itself has become a
/// symbolic link to an outside directory holding files.
#[test]
fn session_teardown_leaves_a_symlinked_session_directory_and_reports_it() {
    assert_session_teardown_refused(
        "session_teardown_leaves_a_symlinked_session_directory_and_reports_it",
        |session_dir, outside| {
            fs::rename(session_dir, session_dir.with_file_name("s1-moved")).unwrap();
            std::os::unix::fs::symlink(outside, session_dir).unwrap();
            session_dir.to_path_buf()
        },
    );
}

/// SEC-899: a symbolic link inside the session directory is removed itself
/// at teardown and never followed: the outside file and directory it points
/// to keep everything.
#[test]
fn session_teardown_removes_a_symbolic_link_inside_it_not_its_target() {
    let mut log = TestLog::new("session_teardown_removes_a_symbolic_link_inside_it_not_its_target");
    let tmp = tempfile::tempdir().unwrap();
    let (mut delivered, session_dir) = deliver_session_directory(tmp.path(), &mut log);
    let outside = tmp.path().join("outside");
    outside_with(
        &outside,
        &[
            ("file.txt", b"the user's"),
            ("dir/inner.txt", b"also the user's"),
        ],
    );
    let before = snapshot(&outside);
    std::os::unix::fs::symlink(outside.join("file.txt"), session_dir.join("file-link")).unwrap();
    std::os::unix::fs::symlink(outside.join("dir"), session_dir.join("add/dir-link")).unwrap();

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.is_empty(),
        "{errors:?} (log: {})",
        log.path.display()
    );
    assert!(
        session_dir.symlink_metadata().is_err(),
        "the session directory is gone (log: {})",
        log.path.display()
    );
    assert_eq!(snapshot(&outside), before, "log: {}", log.path.display());
}

/// SEC-899: normal teardown still removes the whole session directory,
/// whatever the session put in it: nested directories, empty ones, and a
/// file with another hard link outside, whose other name keeps its bytes
/// (only the session directory's name for it is removed).
#[test]
fn session_teardown_removes_the_session_directory_completely() {
    let mut log = TestLog::new("session_teardown_removes_the_session_directory_completely");
    let tmp = tempfile::tempdir().unwrap();
    let (mut delivered, session_dir) = deliver_session_directory(tmp.path(), &mut log);
    outside_with(
        &session_dir,
        &[
            ("a/b/c/deep.txt", b"deep"),
            ("a/top.txt", b"top"),
            (".hidden", b"h"),
        ],
    );
    fs::create_dir_all(session_dir.join("empty/nested")).unwrap();
    let other = tmp.path().join("other-name.txt");
    fs::write(&other, b"linked").unwrap();
    fs::hard_link(&other, session_dir.join("a/linked.txt")).unwrap();

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.is_empty(),
        "{errors:?} (log: {})",
        log.path.display()
    );
    assert!(
        session_dir.symlink_metadata().is_err(),
        "the session directory is gone (log: {})",
        log.path.display()
    );
    assert!(
        session_dir.parent().unwrap().is_dir(),
        "the directory holding it stays (log: {})",
        log.path.display()
    );
    assert_eq!(
        fs::read(&other).unwrap(),
        b"linked",
        "log: {}",
        log.path.display()
    );
    assert!(delivered.teardown().is_empty(), "teardown runs once");
}

/// SEC-899: a hard link inside the session directory to a file elsewhere is
/// removed with the session directory, and only that name goes: the file,
/// in a directory outside the session directory and its parent, keeps its
/// bytes and its mode, and has one name again. Teardown reports nothing.
#[test]
fn session_teardown_removes_a_hard_linked_name_and_keeps_the_file_outside() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let mut log =
        TestLog::new("session_teardown_removes_a_hard_linked_name_and_keeps_the_file_outside");
    let tmp = tempfile::tempdir().unwrap();
    // A directory of its own, outside the session directory and its parent.
    let elsewhere = tempfile::tempdir().unwrap();
    let (mut delivered, session_dir) = deliver_session_directory(tmp.path(), &mut log);
    let outside = elsewhere.path().join("the-users-file.txt");
    fs::write(&outside, b"the user's bytes").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o640)).unwrap();
    fs::create_dir_all(session_dir.join("nested/deeper")).unwrap();
    fs::hard_link(&outside, session_dir.join("nested/deeper/linked.txt")).unwrap();
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 2);

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(
        errors.is_empty(),
        "{errors:?} (log: {})",
        log.path.display()
    );
    assert!(
        session_dir.symlink_metadata().is_err(),
        "the session directory is gone (log: {})",
        log.path.display()
    );
    assert_eq!(
        fs::read(&outside).unwrap(),
        b"the user's bytes",
        "log: {}",
        log.path.display()
    );
    let metadata = fs::metadata(&outside).unwrap();
    assert_eq!(mode(&outside), 0o640, "log: {}", log.path.display());
    assert_eq!(
        metadata.nlink(),
        1,
        "only the session directory's name went (log: {})",
        log.path.display()
    );
}

/// Make `dir/deep`, a chain of `depth` nested directories (`deep/d/d/…`)
/// whose deepest holds a file. Each step moves the chain so far into a new
/// directory, so every path the test uses stays short however deep the chain
/// grows.
fn make_deep_chain(dir: &Path, depth: usize) -> PathBuf {
    let top = dir.join("deep");
    let next = dir.join("deep-next");
    fs::create_dir(&top).unwrap();
    fs::write(top.join("leaf.txt"), b"leaf").unwrap();
    for _ in 1..depth {
        fs::create_dir(&next).unwrap();
        fs::rename(&top, next.join("d")).unwrap();
        fs::rename(&next, &top).unwrap();
    }
    top
}

/// The stack the standard library gives a thread started without a size,
/// and so the stack a test runs on (2 MiB;
/// <https://doc.rust-lang.org/std/thread/#stack-size>). Teardown runs on a
/// thread of exactly this size, whatever `RUST_MIN_STACK` says.
const TEST_THREAD_STACK: usize = 2 * 1024 * 1024;

/// Teardown of `delivered` on a thread with a [`TEST_THREAD_STACK`] stack.
fn teardown_on_a_test_sized_stack(
    mut delivered: ah_agents::agent_config::delivery::DeliveredAgentConfig,
) -> Vec<DeliveryError> {
    std::thread::Builder::new()
        .name("teardown".to_string())
        .stack_size(TEST_THREAD_STACK)
        .spawn(move || delivered.teardown())
        .unwrap()
        .join()
        .unwrap()
}

/// How deep [`session_teardown_removes_a_tree_thousands_of_levels_deep`]
/// makes its tree: about one and a half times the depth at which removing
/// one level per call frame ran out of a [`TEST_THREAD_STACK`] stack in a
/// debug build (between 1,280 and 1,290 levels, measured on macOS for
/// SEC-899). On macOS each step below a directory takes longer the deeper
/// the directory is, so the time teardown takes grows with the square of
/// the depth: 2,600 levels took about 26 s there, close to the default
/// test profile's slow-test period, while a deeper tree is not a stronger
/// test.
const DEEP_TREE_LEVELS: usize = 2_000;

/// SEC-899: teardown removes a session directory holding a tree thousands of
/// levels deep, on a test thread's stack, and reports nothing. Removing one
/// directory level per call frame would run out of that stack long before
/// the deepest level.
#[test]
fn session_teardown_removes_a_tree_thousands_of_levels_deep() {
    let mut log = TestLog::new("session_teardown_removes_a_tree_thousands_of_levels_deep");
    let tmp = tempfile::tempdir().unwrap();
    let (delivered, session_dir) = deliver_session_directory(tmp.path(), &mut log);
    make_deep_chain(&session_dir, DEEP_TREE_LEVELS);

    let started = std::time::Instant::now();
    let errors = teardown_on_a_test_sized_stack(delivered);
    log.record("teardown took", started.elapsed());
    log.record("teardown errors", &errors);
    assert!(
        errors.is_empty(),
        "{errors:?} (log: {})",
        log.path.display()
    );
    assert!(
        session_dir.symlink_metadata().is_err(),
        "the session directory is gone (log: {})",
        log.path.display()
    );
}

/// The soft limit on open descriptors while
/// [`session_teardown_removes_a_tree_deeper_than_the_descriptor_limit`]
/// tears down, restored when dropped. The limit is the process's, so the test
/// keeps it at a size any test of this file stays within (macOS's default).
struct DescriptorLimit {
    saved: libc::rlimit,
}

impl DescriptorLimit {
    fn lower_to(soft: libc::rlim_t) -> Self {
        let mut saved = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `saved` is a valid `rlimit` for the call to fill.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut saved) },
            0
        );
        let lowered = libc::rlimit {
            rlim_cur: soft.min(saved.rlim_cur),
            rlim_max: saved.rlim_max,
        };
        // SAFETY: `lowered` is a valid `rlimit`.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lowered) }, 0);
        Self { saved }
    }
}

impl Drop for DescriptorLimit {
    fn drop(&mut self) {
        // SAFETY: `self.saved` is the valid `rlimit` read before.
        let _restored = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &self.saved) };
    }
}

/// SEC-899: removing the session directory keeps a bounded number of
/// descriptors open, so teardown removes a tree deeper than the process may
/// hold descriptors open (one per level would run out), and reports nothing.
#[test]
fn session_teardown_removes_a_tree_deeper_than_the_descriptor_limit() {
    const LIMIT: libc::rlim_t = 256;
    let mut log = TestLog::new("session_teardown_removes_a_tree_deeper_than_the_descriptor_limit");
    let tmp = tempfile::tempdir().unwrap();
    let (delivered, session_dir) = deliver_session_directory(tmp.path(), &mut log);
    make_deep_chain(&session_dir, 4 * LIMIT as usize);

    let errors = {
        let _limit = DescriptorLimit::lower_to(LIMIT);
        teardown_on_a_test_sized_stack(delivered)
    };
    log.record("teardown errors", &errors);
    assert!(
        errors.is_empty(),
        "{errors:?} (log: {})",
        log.path.display()
    );
    assert!(
        session_dir.symlink_metadata().is_err(),
        "the session directory is gone (log: {})",
        log.path.display()
    );
}

/// The rule-3 plan of session `session` in the repository `ws`: one new
/// file, `<session>.md`.
fn plan_workspace_file(root: &Path, ws: &Path, session: &str) -> DeliveryPlan {
    let ctx = DeliveryContext {
        session_dir: root.join("sessions").join(session),
        home: AgentHome::Host(root.join("home")),
        workspace: ws.to_path_buf(),
        first_turn: true,
    };
    let mut planner = DeliveryPlanner::new(&ctx);
    let placed = planner
        .place(
            &SITES,
            Path::new(&format!("{session}.md")),
            b"delivered".to_vec(),
        )
        .unwrap();
    assert_eq!(placed.rule, DeliveryRule::Workspace);
    planner.finish()
}

/// How many rounds of two sessions starting and ending together
/// [`sessions_changing_the_exclude_file_together_keep_each_others_blocks`]
/// runs.
const EXCLUDE_ROUNDS: usize = 150;

/// SEC-899: changes to the exclude file are serialised. Two sessions of
/// one repository deliver at the same moment (released together by a
/// barrier, in many rounds): both blocks end up in `info/exclude`. They then
/// tear down at the same moment, and each removes only its own block, so
/// the file is back to its original bytes.
#[test]
fn sessions_changing_the_exclude_file_together_keep_each_others_blocks() {
    let mut log =
        TestLog::new("sessions_changing_the_exclude_file_together_keep_each_others_blocks");
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    git_init(&ws);
    let exclude = ws.join(".git/info/exclude");
    let original = fs::read(&exclude).unwrap();

    for round in 0..EXCLUDE_ROUNDS {
        let names = [format!("a{round}"), format!("b{round}")];
        let plans = names.clone().map(|name| plan_workspace_file(tmp.path(), &ws, &name));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let delivered: Vec<_> = plans
            .into_iter()
            .map(|plan| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    deliver(&plan)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|thread| thread.join().unwrap().unwrap())
            .collect();
        let during = fs::read_to_string(&exclude).unwrap();
        for name in &names {
            if !during.contains(&format!("/.agent/commands/{name}.md\n")) {
                log.record("exclude after delivery", &during);
                panic!(
                    "round {round}: the block of session {name} is missing (log: {})",
                    log.path.display()
                );
            }
        }

        let errors: Vec<_> = delivered
            .into_iter()
            .map(|mut delivered| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    delivered.teardown()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect();
        let after = fs::read(&exclude).unwrap();
        if !errors.is_empty() || after != original {
            log.record("teardown errors", &errors);
            log.record("exclude after teardown", String::from_utf8_lossy(&after));
            panic!(
                "round {round}: teardown did not restore info/exclude to its original bytes \
                 (log: {})",
                log.path.display()
            );
        }
    }
}

/// SEC-899: a lock on the repository's `info` directory held by another
/// session for longer than delivery waits is a delivery error; the
/// exclude file is unchanged and the delivered file is removed again.
#[test]
fn delivery_reports_an_exclude_lock_held_past_the_bound() {
    use ah_agents::agent_config::delivery::EXCLUDE_LOCK_WAIT;
    use std::os::fd::AsRawFd as _;

    let mut log = TestLog::new("delivery_reports_an_exclude_lock_held_past_the_bound");
    let tmp = tempfile::tempdir().unwrap();
    let (plan, ws) = plan_root_case(tmp.path(), RootCase::Workspace);
    log.record("plan", &plan);
    let info = ws.join(".git/info");
    let exclude = info.join("exclude");
    let before = fs::read(&exclude).unwrap();
    let holder = fs::File::open(&info).unwrap();
    // SAFETY: `holder` is an open descriptor.
    let locked = unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(locked, 0, "the test takes the lock first");

    let started = std::time::Instant::now();
    let error = deliver(&plan).unwrap_err();
    log.record("delivery error", &error);
    match &error {
        DeliveryError::Busy { path, waited } => {
            assert_eq!(*path, info, "log: {}", log.path.display());
            assert!(*waited >= EXCLUDE_LOCK_WAIT, "log: {}", log.path.display());
        }
        other => panic!(
            "expected a lock error, got {other} (log: {})",
            log.path.display()
        ),
    }
    assert!(
        started.elapsed() < EXCLUDE_LOCK_WAIT * 3,
        "the wait is bounded (log: {})",
        log.path.display()
    );
    assert_eq!(
        fs::read(&exclude).unwrap(),
        before,
        "log: {}",
        log.path.display()
    );
    assert!(
        !ws.join(".agent/commands/new.md").exists(),
        "a failed delivery removes what it wrote (log: {})",
        log.path.display()
    );

    drop(holder);
    let mut delivered = deliver(&plan).unwrap();
    assert!(
        delivered.teardown().is_empty(),
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read(&exclude).unwrap(),
        before,
        "log: {}",
        log.path.display()
    );
}

/// Give `path` the first of `modes` the system accepts for a regular file of
/// the test's own (a set-group-ID bit for a group the user is not in, or a
/// sticky bit on a file, may be refused or dropped), and return the mode it
/// then has. The set-user-ID bit is always kept for the file's owner.
fn set_special_mode(path: &Path, modes: &[u32]) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    for &wanted in modes {
        if fs::set_permissions(path, fs::Permissions::from_mode(wanted)).is_ok() {
            break;
        }
    }
    let got = mode(path);
    assert_ne!(
        got & 0o4000,
        0,
        "{} has its set-user-ID bit",
        path.display()
    );
    got
}

/// SEC-899: a settings file and `info/exclude` with the set-user-ID (and,
/// where the system keeps it, the set-group-ID or sticky) bit are rewritten
/// with their read, write and execute bits only, at delivery and at
/// teardown; their bytes come back as before.
#[test]
fn rewrites_drop_the_set_id_and_sticky_bits() {
    let mut log = TestLog::new("rewrites_drop_the_set_id_and_sticky_bits");
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("ws");
    git_init(&ws);
    let exclude = ws.join(".git/info/exclude");
    fs::write(&exclude, b"# the user's own\n").unwrap();
    let exclude_before = fs::read(&exclude).unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let settings = home.join(".cursor/cli-config.json");
    let settings_before =
        serde_json::to_string_pretty(&serde_json::json!({"authInfo": {}})).unwrap();
    fs::write(&settings, &settings_before).unwrap();
    let special = [0o7755, 0o6755, 0o4755];
    let modes_before = (
        set_special_mode(&exclude, &special),
        set_special_mode(&settings, &special),
    );
    log.record(
        "modes before",
        format!("{:o} {:o}", modes_before.0, modes_before.1),
    );

    let ctx = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&ctx);
    let workspace_only = NativeSites {
        workspace: Some(".agent/commands"),
        ..NativeSites::default()
    };
    let placed = planner
        .place(&workspace_only, Path::new("new.md"), b"delivered".to_vec())
        .unwrap();
    assert_eq!(placed.rule, DeliveryRule::Workspace);
    planner
        .merge_into_managed_file(
            &home,
            KeyedFile {
                home: home.clone(),
                path: settings.clone(),
                format: KeyedFormat::Json,
                values: serde_json::json!({"notifications": false}),
                write: true,
                merge: KeyedMerge::Keys,
            },
        )
        .expect("the merge is planned");
    let mut delivered = deliver(&planner.finish()).unwrap();
    let during = (mode(&exclude), mode(&settings));
    log.record("modes during", format!("{:o} {:o}", during.0, during.1));
    assert_eq!(during, (0o755, 0o755), "log: {}", log.path.display());
    assert_ne!(fs::read(&exclude).unwrap(), exclude_before);
    assert_ne!(fs::read(&settings).unwrap(), settings_before.as_bytes());

    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(errors.is_empty(), "log: {}", log.path.display());
    let after = (mode(&exclude), mode(&settings));
    log.record("modes after", format!("{:o} {:o}", after.0, after.1));
    assert_eq!(after, (0o755, 0o755), "log: {}", log.path.display());
    assert_eq!(
        fs::read(&exclude).unwrap(),
        exclude_before,
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read_to_string(&settings).unwrap(),
        settings_before,
        "log: {}",
        log.path.display()
    );
}

/// Put a new regular file holding `bytes` under `path`'s name: it is written
/// beside it and renamed over it, so it is a different file (a new inode)
/// while the old one still exists.
fn replace_with_new_file(path: &Path, bytes: &[u8]) {
    let mut beside = path.as_os_str().to_owned();
    beside.push(".new");
    let beside = PathBuf::from(beside);
    fs::write(&beside, bytes).unwrap();
    fs::rename(&beside, path).unwrap();
}

/// SEC-899: a file delivery created (rule 3 in the workspace, rule 2 in the
/// managed home) that another file has replaced under the same name by
/// teardown is not removed: the new file keeps its bytes, and teardown
/// reports the path as not the file delivery created.
#[test]
fn teardown_leaves_a_replaced_delivered_file_and_reports_it() {
    let mut log = TestLog::new("teardown_leaves_a_replaced_delivered_file_and_reports_it");
    for case in [RootCase::Workspace, RootCase::HomeFile] {
        let tmp = tempfile::tempdir().unwrap();
        let (plan, root) = plan_root_case(tmp.path(), case);
        let mut delivered = deliver(&plan).unwrap();
        let file = root.join(".agent/commands/new.md");
        assert_eq!(fs::read(&file).unwrap(), b"delivered");
        replace_with_new_file(&file, b"someone else's");

        let errors = delivered.teardown();
        log.record(&format!("{case:?} teardown errors"), &errors);
        assert!(
            errors.iter().any(|error| matches!(
                error,
                DeliveryError::NotDeliveredFile { path } if *path == file
            )),
            "{case:?}: teardown reports the file (log: {})",
            log.path.display()
        );
        assert!(
            errors.iter().any(|error| {
                let text = error.to_string();
                text.contains(&file.display().to_string())
                    && text.contains("is not the file delivery created")
            }),
            "{case:?} (log: {})",
            log.path.display()
        );
        assert_eq!(
            fs::read(&file).unwrap(),
            b"someone else's",
            "{case:?}: the new file is left (log: {})",
            log.path.display()
        );
    }
}

/// SEC-899: the delivered file itself, written to in place by the agent,
/// is still the file delivery created, and teardown removes it.
#[test]
fn teardown_removes_a_delivered_file_written_in_place() {
    let mut log = TestLog::new("teardown_removes_a_delivered_file_written_in_place");
    let tmp = tempfile::tempdir().unwrap();
    let (plan, ws) = plan_root_case(tmp.path(), RootCase::Workspace);
    let mut delivered = deliver(&plan).unwrap();
    let file = ws.join(".agent/commands/new.md");
    fs::write(&file, b"changed in place").unwrap();
    let errors = delivered.teardown();
    log.record("teardown errors", &errors);
    assert!(errors.is_empty(), "log: {}", log.path.display());
    assert!(
        file.symlink_metadata().is_err(),
        "the delivered file is removed (log: {})",
        log.path.display()
    );
}

/// SEC-899: a settings file and an `info/exclude` that delivery created are
/// removed at teardown only while they are the files delivery created. One
/// replaced by a new file under the same name (another session's change to
/// `info/exclude` does that, and so does an agent that saves its settings
/// by renaming a new file over them) is kept, with the session's part taken
/// out, and that is not an error.
#[test]
fn a_created_settings_or_exclude_file_replaced_by_another_is_kept_without_the_sessions_part() {
    let mut log = TestLog::new(
        "a_created_settings_or_exclude_file_replaced_by_another_is_kept_without_the_sessions_part",
    );
    for replaced in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let settings = home.join(".cursor/cli-config.json");
        let plan = plan_merge(tmp.path(), &home, ".cursor/cli-config.json", true);
        let mut delivered = deliver(&plan).unwrap();
        let merged = fs::read(&settings).unwrap();

        let (ws_plan, ws) = plan_root_case(&tmp.path().join("w"), RootCase::Workspace);
        let exclude = ws.join(".git/info/exclude");
        fs::remove_file(&exclude).unwrap();
        let mut ws_delivered = deliver(&ws_plan).unwrap();
        let block = fs::read(&exclude).unwrap();

        if replaced {
            replace_with_new_file(&settings, &merged);
            replace_with_new_file(&exclude, &block);
        }
        let errors: Vec<_> =
            delivered.teardown().into_iter().chain(ws_delivered.teardown()).collect();
        log.record(&format!("replaced {replaced}: teardown errors"), &errors);
        assert!(
            errors.is_empty(),
            "replaced {replaced} (log: {})",
            log.path.display()
        );
        if replaced {
            let kept: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
            assert_eq!(kept, serde_json::json!({}), "log: {}", log.path.display());
            assert_eq!(
                fs::read(&exclude).unwrap(),
                b"",
                "log: {}",
                log.path.display()
            );
        } else {
            assert!(
                settings.symlink_metadata().is_err() && exclude.symlink_metadata().is_err(),
                "the files delivery created are removed (log: {})",
                log.path.display()
            );
        }
    }
}

/// A settings file and an `info/exclude` that delivery created, delivered in
/// `root`, for the tests of what teardown does once something else has
/// taken their names.
struct CreatedFiles {
    settings_delivery: ah_agents::agent_config::delivery::DeliveredAgentConfig,
    exclude_delivery: ah_agents::agent_config::delivery::DeliveredAgentConfig,
    settings: PathBuf,
    exclude: PathBuf,
    /// The settings file as delivery wrote it.
    merged: serde_json::Value,
    /// `info/exclude` as delivery wrote it: the session's block only.
    block: Vec<u8>,
}

fn deliver_created_files(root: &Path) -> CreatedFiles {
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let settings = home.join(".cursor/cli-config.json");
    let plan = plan_merge(root, &home, ".cursor/cli-config.json", true);
    let settings_delivery = deliver(&plan).unwrap();
    let merged = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    let (ws_plan, ws) = plan_root_case(&root.join("w"), RootCase::Workspace);
    let exclude = ws.join(".git/info/exclude");
    fs::remove_file(&exclude).unwrap();
    let exclude_delivery = deliver(&ws_plan).unwrap();
    let block = fs::read(&exclude).unwrap();
    CreatedFiles {
        settings_delivery,
        exclude_delivery,
        settings,
        exclude,
        merged,
        block,
    }
}

impl CreatedFiles {
    /// The settings file's values with another key beside the session's.
    fn merged_with_another_key(&self) -> Vec<u8> {
        let mut value = self.merged.clone();
        value["other"] = serde_json::json!(1);
        serde_json::to_vec_pretty(&value).unwrap()
    }

    /// `info/exclude` with another line after the session's block.
    fn block_with_another_line(&self) -> Vec<u8> {
        let mut bytes = self.block.clone();
        bytes.extend_from_slice(b"# another session's line\n");
        bytes
    }

    /// Tear both deliveries down; their errors.
    fn teardown(&mut self) -> Vec<DeliveryError> {
        let mut errors = self.settings_delivery.teardown();
        errors.extend(self.exclude_delivery.teardown());
        errors
    }
}

/// SEC-899: a settings file and an `info/exclude` that delivery created,
/// replaced by a symbolic link to a file outside, holding the session's part
/// and more: teardown neither follows nor edits the link. The outside files
/// keep their bytes, the links stay, and each is reported.
#[test]
fn teardown_leaves_a_created_file_replaced_by_a_symbolic_link_and_reports_it() {
    let mut log =
        TestLog::new("teardown_leaves_a_created_file_replaced_by_a_symbolic_link_and_reports_it");
    let tmp = tempfile::tempdir().unwrap();
    let mut created = deliver_created_files(tmp.path());
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let outside_settings = outside.join("settings.json");
    let outside_exclude = outside.join("exclude");
    fs::write(&outside_settings, created.merged_with_another_key()).unwrap();
    fs::write(&outside_exclude, created.block_with_another_line()).unwrap();
    let before = (
        fs::read(&outside_settings).unwrap(),
        fs::read(&outside_exclude).unwrap(),
    );
    for (name, target) in [
        (&created.settings, &outside_settings),
        (&created.exclude, &outside_exclude),
    ] {
        fs::remove_file(name).unwrap();
        std::os::unix::fs::symlink(target, name).unwrap();
    }

    let errors = created.teardown();
    log.record("teardown errors", &errors);
    for name in [&created.settings, &created.exclude] {
        assert!(
            errors.iter().any(|error| matches!(
                error,
                DeliveryError::SymbolicLink { path } if path == name
            )),
            "{} is reported (log: {})",
            name.display(),
            log.path.display()
        );
        assert!(
            fs::symlink_metadata(name).unwrap().file_type().is_symlink(),
            "{} is still the link (log: {})",
            name.display(),
            log.path.display()
        );
    }
    assert_eq!(
        (
            fs::read(&outside_settings).unwrap(),
            fs::read(&outside_exclude).unwrap()
        ),
        before,
        "the outside files are untouched (log: {})",
        log.path.display()
    );
}

/// SEC-899: a settings file and an `info/exclude` that delivery created,
/// replaced by a directory: teardown leaves each directory and what is in
/// it, and reports it as not a regular file.
#[test]
fn teardown_leaves_a_created_file_replaced_by_a_directory_and_reports_it() {
    let mut log =
        TestLog::new("teardown_leaves_a_created_file_replaced_by_a_directory_and_reports_it");
    let tmp = tempfile::tempdir().unwrap();
    let mut created = deliver_created_files(tmp.path());
    for name in [&created.settings, &created.exclude] {
        fs::remove_file(name).unwrap();
        fs::create_dir(name).unwrap();
        fs::write(name.join("kept"), b"kept").unwrap();
    }

    let errors = created.teardown();
    log.record("teardown errors", &errors);
    for name in [&created.settings, &created.exclude] {
        assert!(
            errors.iter().any(|error| matches!(
                error,
                DeliveryError::NotRegularFile { path } if path == name
            ) && error.to_string().contains("is not a regular file")),
            "{} is reported (log: {})",
            name.display(),
            log.path.display()
        );
        assert_eq!(
            fs::read(name.join("kept")).unwrap(),
            b"kept",
            "{} is left (log: {})",
            name.display(),
            log.path.display()
        );
    }
}

/// SEC-899: a settings file and an `info/exclude` that delivery created,
/// replaced by a regular file of the user's that holds the session's part
/// and more: teardown takes the session's part out, keeps the rest, and
/// reports nothing.
#[test]
fn teardown_takes_the_sessions_part_out_of_a_users_replacement() {
    let mut log = TestLog::new("teardown_takes_the_sessions_part_out_of_a_users_replacement");
    let tmp = tempfile::tempdir().unwrap();
    let mut created = deliver_created_files(tmp.path());
    replace_with_new_file(&created.settings, &created.merged_with_another_key());
    replace_with_new_file(&created.exclude, &created.block_with_another_line());

    let errors = created.teardown();
    log.record("teardown errors", &errors);
    assert!(errors.is_empty(), "log: {}", log.path.display());
    let kept: serde_json::Value =
        serde_json::from_slice(&fs::read(&created.settings).unwrap()).unwrap();
    assert_eq!(
        kept,
        serde_json::json!({"other": 1}),
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        fs::read(&created.exclude).unwrap(),
        b"# another session's line\n",
        "log: {}",
        log.path.display()
    );
}
