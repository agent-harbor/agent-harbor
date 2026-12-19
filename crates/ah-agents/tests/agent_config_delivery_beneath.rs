// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-899: agent-config delivery refuses symlinked path components at write
//! time and in teardown (`specs/Shared-Agent-Configuration/README.md`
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
