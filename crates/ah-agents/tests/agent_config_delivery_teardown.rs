// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-config teardown never follows a symbolic link out of a delivery
//! root (`issues/2026-12-10-agent-config-teardown-follows-a-symbolic-link-the-agent-planted-and-deletes-outside-the-delivery-root-security.org`;
//! `specs/Shared-Agent-Configuration/README.md` § "Delivery: where translated
//! artifacts go").
//!
//! Delivery writes into places the agent can change while it runs: the
//! Agent Harbor-managed home (rule 2), the workspace (rule 3) and the session
//! directory (rule 1). Teardown runs after the agent, outside its sandbox,
//! with the launcher's rights. An agent that replaces a directory delivery
//! wrote through with a symbolic link to a place its sandbox keeps it out of
//! must not get teardown to delete there for it.
//!
//! Each test delivers a real plan into a temporary directory, plants the link
//! as an agent would (it removes or moves the directory and links its name
//! elsewhere), and tears down. A canary file outside every delivery root
//! must survive, and the planted link must be reported (a warning naming
//! it), not followed. Inside the root teardown keeps its contract (README
//! § Delivery): it removes the files delivery created and the directories it
//! created that are empty again, so a link standing at a delivered file's
//! name, or inside the session directory, goes (the link itself), while a
//! link standing where delivery created a directory, or on a directory
//! delivery did not create, stays. The control delivers under every rule,
//! plants nothing, and checks that teardown still removes everything
//! delivery created.
//!
//! The tests use only the public delivery API, so they run unchanged against
//! the code before the fix, where teardown deleted the canary.
#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use ah_agents::agent_config::delivery::{
    AgentHome, DeliveryContext, DeliveryPlanner, DeliveryRule, LaunchSite, NativeSites, deliver,
};
use ah_agents::agent_config::keyed_files::{KeyedFile, KeyedFormat};
use ah_process_output::ReliableOutput as _;

/// The contents of the user's file outside every delivery root.
const CANARY: &str = "the user's own file, outside every delivery root";

/// Rule 2 only: a directory of the agent's home.
const HOME_SITES: NativeSites = NativeSites {
    launch: None,
    home: Some(".agent/commands"),
    workspace: None,
};

/// Rule 2 only: another directory of the agent's home.
const OTHER_HOME_SITES: NativeSites = NativeSites {
    launch: None,
    home: Some(".other"),
    workspace: None,
};

/// Rule 3 only: a directory of the workspace.
const WORKSPACE_SITES: NativeSites = NativeSites {
    launch: None,
    home: None,
    workspace: Some(".agent/commands"),
};

/// Rule 1 only: a directory of the session directory, named at launch.
const LAUNCH_SITES: NativeSites = NativeSites {
    launch: Some(LaunchSite {
        dir: "add",
        inner: ".agent/commands",
        args: |dir| vec!["--add-dir".to_string(), dir.display().to_string()],
    }),
    home: None,
    workspace: None,
};

/// Every warning any test of this binary logs. A test picks its own lines by
/// its temporary directory, whose path is unique, so the tests can run in
/// parallel. The subscriber is global (installed once, before any test's
/// teardown runs) so no thread caches a callsite as uninteresting.
fn log_buffer() -> &'static Arc<Mutex<Vec<u8>>> {
    static BUFFER: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    BUFFER.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&buffer);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || SharedWriter(Arc::clone(&sink)))
            .without_time()
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_global_default(subscriber)
            .expect("this test binary installs the only global subscriber");
        buffer
    })
}

/// The [`log_buffer`] sink.
struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The warnings that name a path under `root` (the test's own temporary
/// directory), also written to the test's log file, whose path the
/// assertions print.
fn teardown_log(test: &str, root: &Path) -> (String, PathBuf) {
    let all = String::from_utf8_lossy(&log_buffer().lock().unwrap_or_else(PoisonError::into_inner))
        .into_owned();
    let root = root.display().to_string();
    let lines: String = all
        .lines()
        .filter(|line| line.contains(&root))
        .map(|line| format!("{line}\n"))
        .collect();
    let dir = ah_test_paths::target_dir()
        .join("test-logs")
        .join("agent_config_delivery_teardown");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let path = dir.join(format!("{test}.log"));
    let mut file = std::fs::File::create(&path).expect("create the test log");
    file.write_all(lines.as_bytes()).expect("write the test log");
    (lines, path)
}

/// Where a failure's full log is.
fn log_hint(log: &Path) -> String {
    let size = std::fs::metadata(log).map_or(0, |metadata| metadata.len());
    format!("teardown log: {} ({size} bytes)", log.display())
}

fn context(root: &Path, home: AgentHome) -> DeliveryContext {
    DeliveryContext {
        session_dir: root.join("state/agent-config/sessions/s1"),
        home,
        workspace: root.join("ws"),
        first_turn: false,
    }
}

fn git_init(dir: &Path) {
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "t@example.invalid"],
        &["config", "user.name", "T"],
    ] {
        // `reliable_output`, not `Command::output` (clippy.toml, #681).
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .reliable_output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }
}

/// Put the user's file at `relative` under `dir`, outside every delivery
/// root: the canary.
fn canary_in(dir: &Path, relative: &str) -> PathBuf {
    let path = dir.join(relative);
    std::fs::create_dir_all(path.parent().expect("a relative file path"))
        .expect("create the user's directory");
    std::fs::write(&path, CANARY).expect("write the canary");
    path
}

/// What the agent does during the session: remove whatever stands at `at`
/// and put a symbolic link to `target` in its place.
fn plant_link(at: &Path, target: &Path) {
    let metadata = std::fs::symlink_metadata(at).expect("the delivered path exists");
    if metadata.is_dir() {
        std::fs::remove_dir_all(at).expect("remove the delivered directory");
    } else {
        std::fs::remove_file(at).expect("remove the delivered file");
    }
    std::os::unix::fs::symlink(target, at).expect("plant the link");
}

/// Whether anything (a link included) stands at `path`.
fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read the directory")
        .map(|entry| entry.expect("a directory entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn assert_canary_survives(canary: &Path, log: &Path) {
    assert_eq!(
        std::fs::read_to_string(canary).ok().as_deref(),
        Some(CANARY),
        "teardown deleted {}, outside the delivery root, through the planted link; {}",
        canary.display(),
        log_hint(log)
    );
}

/// Whether a teardown warning about a symbolic link names exactly `link`.
fn reports_link(lines: &str, link: &Path) -> bool {
    let field = format!("path={}", link.display());
    lines.lines().any(|line| {
        line.contains("symbolic link") && line.split_whitespace().any(|token| token == field)
    })
}

fn assert_link_reported(lines: &str, link: &Path, log: &Path) {
    assert!(
        reports_link(lines, link),
        "teardown did not report the planted link {}; {}",
        link.display(),
        log_hint(log)
    );
}

/// Rule 2: the agent replaces `.agent`, a directory delivery created in the
/// managed home, with a link to the user's directory of the same shape.
/// Teardown deletes neither the user's file there nor the directory holding
/// it. The link stays where the agent put it: it is not the empty directory
/// delivery created.
#[test]
fn delivery_teardown_does_not_follow_a_link_planted_for_a_delivered_directory() {
    log_buffer();
    let root = tempfile::tempdir().expect("a temporary directory");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("create the managed home");
    let context = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&context);
    let placed = planner
        .place(&HOME_SITES, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 2 places the file");
    assert_eq!(placed.rule, DeliveryRule::ManagedHome);
    assert_eq!(placed.path, home.join(".agent/commands/a.md"));
    let mut delivered = deliver(&planner.finish()).expect("delivery writes the plan");

    let outside = root.path().join("outside");
    let canary = canary_in(&outside, "commands/a.md");
    plant_link(&home.join(".agent"), &outside);

    delivered.teardown();
    let (lines, log) = teardown_log(
        "delivery_teardown_does_not_follow_a_link_planted_for_a_delivered_directory",
        root.path(),
    );
    assert_canary_survives(&canary, &log);
    assert!(
        outside.join("commands").is_dir(),
        "teardown removed the user's directory {} through the planted link; {}",
        outside.join("commands").display(),
        log_hint(&log)
    );
    assert_link_reported(&lines, &home.join(".agent"), &log);
    assert!(
        is_link(&home.join(".agent")) && entries(&home) == [".agent"],
        "teardown leaves the agent's link and nothing else in the home: {:?}; {}",
        entries(&home),
        log_hint(&log)
    );
}

/// Rule 2: the directory a delivered file is in was in the managed home
/// before the launch (delivery did not create it). The agent moves it aside
/// and links its name to the user's directory, which holds a file of the
/// delivered file's name. Teardown deletes nothing there and leaves the
/// link, which is not delivery's to remove; it still removes what it
/// delivered elsewhere in the home.
#[test]
fn delivery_teardown_does_not_follow_a_link_planted_for_a_parent_of_a_delivered_file() {
    log_buffer();
    let root = tempfile::tempdir().expect("a temporary directory");
    let home = root.path().join("home");
    let commands = home.join(".agent/commands");
    std::fs::create_dir_all(&commands).expect("create the agent's own directory");
    std::fs::write(commands.join("keep.md"), "the agent's own").expect("write the agent's file");
    let context = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&context);
    let placed = planner
        .place(&HOME_SITES, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 2 places the file");
    assert_eq!(placed.path, commands.join("a.md"));
    let other = planner
        .place(&OTHER_HOME_SITES, Path::new("b.md"), b"delivered".to_vec())
        .expect("rule 2 places the other file");
    assert_eq!(other.path, home.join(".other/b.md"));
    let mut delivered = deliver(&planner.finish()).expect("delivery writes the plan");

    let outside = root.path().join("outside");
    let canary = canary_in(&outside, "a.md");
    std::fs::rename(&commands, home.join(".agent/moved")).expect("move the directory aside");
    std::os::unix::fs::symlink(&outside, &commands).expect("plant the link");

    delivered.teardown();
    let (lines, log) = teardown_log(
        "delivery_teardown_does_not_follow_a_link_planted_for_a_parent_of_a_delivered_file",
        root.path(),
    );
    assert_canary_survives(&canary, &log);
    assert_link_reported(&lines, &commands, &log);
    assert!(
        is_link(&commands),
        "the link replaced a directory delivery did not create: teardown leaves it; {}",
        log_hint(&log)
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".agent/moved/keep.md")).ok().as_deref(),
        Some("the agent's own"),
        "teardown touched a file it did not deliver; {}",
        log_hint(&log)
    );
    assert!(
        !exists(&home.join(".other")),
        "teardown removes the other delivered file and the directory it created for it; {}",
        log_hint(&log)
    );
}

/// Rule 3: the agent replaces `.agent/commands`, the directory delivery
/// created in the workspace for the delivered file, with a link to the
/// user's directory. Teardown deletes nothing there, leaves the link (it is
/// not the empty directory delivery created), and takes its block out of
/// `info/exclude`.
#[test]
fn delivery_teardown_does_not_follow_a_link_planted_in_the_workspace() {
    log_buffer();
    let root = tempfile::tempdir().expect("a temporary directory");
    let ws = root.path().join("ws");
    std::fs::create_dir_all(&ws).expect("create the workspace");
    git_init(&ws);
    let exclude = ws.join(".git/info/exclude");
    let exclude_before = std::fs::read(&exclude).expect("git writes info/exclude");
    let context = context(root.path(), AgentHome::Host(root.path().join("home")));
    let mut planner = DeliveryPlanner::new(&context);
    let placed = planner
        .place(&WORKSPACE_SITES, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 3 places the file");
    assert_eq!(placed.rule, DeliveryRule::Workspace);
    assert_eq!(placed.path, ws.join(".agent/commands/a.md"));
    let mut delivered = deliver(&planner.finish()).expect("delivery writes the plan");

    let outside = root.path().join("outside");
    let canary = canary_in(&outside, "a.md");
    plant_link(&ws.join(".agent/commands"), &outside);

    delivered.teardown();
    let (lines, log) = teardown_log(
        "delivery_teardown_does_not_follow_a_link_planted_in_the_workspace",
        root.path(),
    );
    assert_canary_survives(&canary, &log);
    assert_link_reported(&lines, &ws.join(".agent/commands"), &log);
    assert!(
        is_link(&ws.join(".agent/commands")) && entries(&ws.join(".agent")) == ["commands"],
        "teardown leaves the agent's link and nothing else in the workspace's `.agent`: {:?}; {}",
        entries(&ws.join(".agent")),
        log_hint(&log)
    );
    assert_eq!(
        std::fs::read(&exclude).expect("info/exclude"),
        exclude_before,
        "teardown restores info/exclude; {}",
        log_hint(&log)
    );
}

/// Rule 1: the session directory goes whole. A link the agent plants inside
/// it, or in place of the session directory itself, is removed itself and
/// reported; what it points to is left alone.
#[test]
fn delivery_teardown_removes_links_in_the_session_directory_without_following_them() {
    log_buffer();
    let root = tempfile::tempdir().expect("a temporary directory");
    let first = context(root.path(), AgentHome::Host(root.path().join("home")));
    let second = DeliveryContext {
        session_dir: root.path().join("state/agent-config/sessions/s2"),
        ..first.clone()
    };
    let mut launches = Vec::new();
    for context in [&first, &second] {
        let mut planner = DeliveryPlanner::new(context);
        let placed = planner
            .place(&LAUNCH_SITES, Path::new("a.md"), b"delivered".to_vec())
            .expect("rule 1 places the file");
        assert_eq!(placed.rule, DeliveryRule::LaunchArgument);
        assert_eq!(
            placed.path,
            context.session_dir.join("add/.agent/commands/a.md")
        );
        launches.push(deliver(&planner.finish()).expect("delivery writes the plan"));
    }

    // Inside the first session directory, `add/.agent` is replaced.
    let outside = root.path().join("outside");
    let canary = canary_in(&outside, "commands/a.md");
    plant_link(&first.session_dir.join("add/.agent"), &outside);
    // The second session directory is replaced whole.
    let outside_whole = root.path().join("outside-whole");
    let canary_whole = canary_in(&outside_whole, "add/.agent/commands/a.md");
    plant_link(&second.session_dir, &outside_whole);

    for delivered in &mut launches {
        delivered.teardown();
    }
    let (lines, log) = teardown_log(
        "delivery_teardown_removes_links_in_the_session_directory_without_following_them",
        root.path(),
    );
    assert_canary_survives(&canary, &log);
    assert_canary_survives(&canary_whole, &log);
    for session_dir in [&first.session_dir, &second.session_dir] {
        assert!(
            !exists(session_dir),
            "teardown removes the session directory {} (or the link in its place); {}",
            session_dir.display(),
            log_hint(&log)
        );
    }
    assert_link_reported(&lines, &first.session_dir.join("add/.agent"), &log);
    assert_link_reported(&lines, &second.session_dir, &log);
}

/// Rule 2: the delivered file itself is replaced by a link to the user's
/// file. Teardown removes the link, never its target, and reports it.
#[test]
fn delivery_teardown_unlinks_a_link_planted_at_a_delivered_file() {
    log_buffer();
    let root = tempfile::tempdir().expect("a temporary directory");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("create the managed home");
    let context = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&context);
    let placed = planner
        .place(&HOME_SITES, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 2 places the file");
    let mut delivered = deliver(&planner.finish()).expect("delivery writes the plan");

    let canary = canary_in(&root.path().join("outside"), "secret.md");
    plant_link(&placed.path, &canary);

    delivered.teardown();
    let (lines, log) = teardown_log(
        "delivery_teardown_unlinks_a_link_planted_at_a_delivered_file",
        root.path(),
    );
    assert_canary_survives(&canary, &log);
    assert!(
        entries(&home).is_empty(),
        "teardown removes the link and the directories delivery created: {:?}; {}",
        entries(&home),
        log_hint(&log)
    );
    assert_link_reported(&lines, &placed.path, &log);
}

/// The control: with nothing planted, teardown still removes everything
/// delivery created under each rule. That is the session directory; the
/// managed home's file, the settings file merged into it (created by
/// delivery) and every directory delivery made for them, the home itself and
/// its parent included (neither existed); and the workspace's file, its
/// directories and the exclude block. No link is reported.
#[test]
fn delivery_teardown_without_planted_links_removes_everything_it_delivered() {
    log_buffer();
    let root = tempfile::tempdir().expect("a temporary directory");
    let home = root.path().join("managed/home");
    let ws = root.path().join("ws");
    std::fs::create_dir_all(&ws).expect("create the workspace");
    git_init(&ws);
    let exclude = ws.join(".git/info/exclude");
    let exclude_before = std::fs::read(&exclude).expect("git writes info/exclude");
    let context = context(root.path(), AgentHome::Managed(home.clone()));
    let mut planner = DeliveryPlanner::new(&context);
    planner
        .merge_into_managed_file(
            &home,
            KeyedFile {
                home: home.clone(),
                path: home.join(".x/settings.json"),
                format: KeyedFormat::Json,
                values: serde_json::json!({"a": {"b": 1}}),
                write: true,
            },
        )
        .expect("the settings file is inside the managed home");
    for (sites, rule) in [
        (&LAUNCH_SITES, DeliveryRule::LaunchArgument),
        (&HOME_SITES, DeliveryRule::ManagedHome),
        (&WORKSPACE_SITES, DeliveryRule::Workspace),
    ] {
        let placed = planner
            .place(sites, Path::new("a.md"), b"delivered".to_vec())
            .expect("the rule places the file");
        assert_eq!(placed.rule, rule);
    }
    let mut delivered = deliver(&planner.finish()).expect("delivery writes the plan");
    for file in [
        context.session_dir.join("add/.agent/commands/a.md"),
        home.join(".agent/commands/a.md"),
        home.join(".x/settings.json"),
        ws.join(".agent/commands/a.md"),
    ] {
        assert!(file.is_file(), "delivery wrote {}", file.display());
    }

    delivered.teardown();
    let (lines, log) = teardown_log(
        "delivery_teardown_without_planted_links_removes_everything_it_delivered",
        root.path(),
    );
    assert!(
        !exists(&context.session_dir),
        "teardown removes the session directory; {}",
        log_hint(&log)
    );
    assert!(
        !exists(&root.path().join("managed")),
        "teardown removes the managed home's files and the directories delivery created, \
         the home and its parent included; {}",
        log_hint(&log)
    );
    assert_eq!(
        entries(&ws),
        vec![".git".to_string()],
        "teardown removes the workspace's file and directories; {}",
        log_hint(&log)
    );
    assert_eq!(
        std::fs::read(&exclude).expect("info/exclude"),
        exclude_before,
        "teardown restores info/exclude; {}",
        log_hint(&log)
    );
    assert!(
        !lines.contains("symbolic link"),
        "teardown reported a link although none was planted; {}",
        log_hint(&log)
    );
}
