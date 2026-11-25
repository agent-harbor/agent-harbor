// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3b D1: branches form a tree of genesis with independent lifetimes
//! (`specs/CLI/snapshot.md` § `ah branch create` "Parent", `list`,
//! `delete`).
//!
//! - a branch created inside another (its branch context exported by
//!   `ah branch exec` and confirmed) records that branch as its parent;
//! - `ah branch list` indents a child under its parent, and `--json` lists
//!   parents before children with `parent_branch_id`; run inside a branch it
//!   lists that branch's subtree;
//! - `ah branch delete` deletes that branch only: its children keep their
//!   content and their recorded parent, and are listed as roots marked
//!   `parent <id> (deleted)` (`"parent_deleted": true`).
//!
//! No mocks: the real `ah` binary, the git provider (worktrees, available on
//! every host) and a ledger in a per-test profile. The ZFS, Btrfs and
//! AgentHarborFS shapes of the same tree need those filesystems and are
//! separate cells.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

#[path = "common/user_profile.rs"]
mod user_profile;

fn ah(profile: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.envs(user_profile::user_profile_env(profile));
    for key in [
        "AH_REMOTE_SERVER",
        "AH_REST_BASE_URL",
        "AH_BRANCH_PRE_CREATE",
        "AH_BRANCH_POST_CREATE",
        "AH_BRANCH_ID",
        "AH_BRANCH_PATH",
        "AH_BRANCH_EXEC_PATH",
        "AH_BRANCH_EXEC_INODE",
        "AH_SESSION_ID",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).reliable_output().expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "user.name", "Test User"]);
    git(dir.path(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.path().join("README.md"), "# tree\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    dir
}

fn ok(what: &str, output: &Output) -> String {
    assert!(
        output.status.success(),
        "{what} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("not JSON ({e}):\n{text}"))
}

const CREATE: &[&str] = &[
    "branch",
    "create",
    "--json",
    "--working-copy",
    "worktree",
    "--fs-snapshots",
    "git",
];

/// `ah branch create` at `cwd` on the host: a root branch.
fn create_root(profile: &Path, cwd: &Path) -> serde_json::Value {
    let out = ah(profile)
        .args(CREATE)
        .arg("--cwd")
        .arg(cwd)
        .current_dir(cwd)
        .reliable_output()
        .unwrap();
    json(&ok("branch create", &out))
}

/// `ah branch create` run inside `parent` through `ah branch exec`.
fn create_inside(profile: &Path, parent: &str) -> serde_json::Value {
    let out = ah(profile)
        .args(["branch", "exec", parent, "--", env!("CARGO_BIN_EXE_ah")])
        .args(CREATE)
        .reliable_output()
        .unwrap();
    json(&ok(&format!("branch create inside {parent}"), &out))
}

/// Write `file` in branch `b` and commit it there: the git provider branches a
/// worktree's committed `HEAD`, so a child holds what its parent committed.
fn commit_in(b: &serde_json::Value, file: &str, text: &str) {
    let dir = exec_path(b);
    std::fs::write(dir.join(file), text).unwrap();
    git(&dir, &["add", file]);
    git(
        &dir,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", file],
    );
}

fn id(value: &serde_json::Value) -> String {
    value["branch_id"].as_str().expect("branch_id").to_string()
}

fn exec_path(value: &serde_json::Value) -> PathBuf {
    PathBuf::from(value["exec_path"].as_str().expect("exec_path"))
}

fn list_json(profile: &Path) -> Vec<serde_json::Value> {
    let out = ah(profile).args(["branch", "list", "--json"]).reliable_output().unwrap();
    json(&ok("branch list --json", &out))["branches"]
        .as_array()
        .expect("branches")
        .clone()
}

fn row<'a>(rows: &'a [serde_json::Value], branch: &str) -> &'a serde_json::Value {
    rows.iter()
        .find(|r| r["branch_id"] == branch)
        .unwrap_or_else(|| panic!("{branch} is not listed: {rows:#?}"))
}

fn position(rows: &[serde_json::Value], branch: &str) -> usize {
    rows.iter().position(|r| r["branch_id"] == branch).unwrap()
}

/// Inside `ah branch exec B`, `ah branch create` makes a branch whose
/// `parent_branch_id` is B and which holds B's content at that moment; B's
/// later writes do not reach it. Red before: no parent was recorded.
#[test]
fn tree_nested_create_records_the_parent() {
    let source = repo();
    let profile = TempDir::new().unwrap();
    let b = create_root(profile.path(), source.path());
    commit_in(&b, "in-b.txt", "b\n");
    let c = create_inside(profile.path(), &id(&b));
    commit_in(&b, "later.txt", "later\n");

    let rows = list_json(profile.path());
    assert_eq!(row(&rows, &id(&c))["parent_branch_id"], id(&b));
    assert_eq!(
        row(&rows, &id(&b))["parent_branch_id"],
        serde_json::Value::Null
    );
    assert!(
        exec_path(&c).join("in-b.txt").exists(),
        "C holds B's content at creation"
    );
    assert!(
        !exec_path(&c).join("later.txt").exists(),
        "B's later writes do not reach C"
    );
}

/// `ah branch list` indents a child under its parent; `--json` lists the
/// parent before the child; inside B, `list` shows only B's subtree.
#[test]
fn tree_list_shows_children_under_their_parent() {
    let source = repo();
    let profile = TempDir::new().unwrap();
    let b = create_root(profile.path(), source.path());
    let other = create_root(profile.path(), source.path());
    let c = create_inside(profile.path(), &id(&b));

    let rows = list_json(profile.path());
    assert!(
        position(&rows, &id(&b)) < position(&rows, &id(&c)),
        "parents before children"
    );

    let out = ah(profile.path()).args(["branch", "list"]).reliable_output().unwrap();
    let text = ok("branch list", &out);
    let indent_of = |branch: &str| {
        let line = text
            .lines()
            .find(|l| l.contains(branch) && !l.trim_start().starts_with("workspace:"))
            .unwrap_or_else(|| panic!("{branch} not in:\n{text}"));
        line.len() - line.trim_start().len()
    };
    assert!(
        indent_of(&id(&c)) > indent_of(&id(&b)),
        "C is indented under B:\n{text}"
    );

    let inside = ah(profile.path())
        .args([
            "branch",
            "exec",
            &id(&b),
            "--",
            env!("CARGO_BIN_EXE_ah"),
            "branch",
            "list",
            "--json",
        ])
        .reliable_output()
        .unwrap();
    let inside: Vec<String> = json(&ok("branch list inside B", &inside))["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["branch_id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        inside.contains(&id(&b)) && inside.contains(&id(&c)),
        "{inside:?}"
    );
    assert!(
        !inside.contains(&id(&other)),
        "a sibling root is outside B's subtree: {inside:?}"
    );
}

/// `ah branch delete B` deletes B only: C (a child) and D (C's child) keep
/// their files and stay writable, and are listed with `parent_branch_id` = B
/// and `parent_deleted` true for C, `parent <B> (deleted)` in the human
/// listing. Red before: no parent was recorded, so nothing marked C.
#[test]
fn tree_deleting_a_parent_keeps_its_children_git() {
    let source = repo();
    let profile = TempDir::new().unwrap();
    let b = create_root(profile.path(), source.path());
    commit_in(&b, "in-b.txt", "b\n");
    let c = create_inside(profile.path(), &id(&b));
    let d = create_inside(profile.path(), &id(&c));

    let out = ah(profile.path())
        .args(["branch", "delete", &id(&b)])
        .reliable_output()
        .unwrap();
    ok("branch delete B", &out);
    assert!(!exec_path(&b).exists(), "B's worktree is gone");
    for child in [&c, &d] {
        assert_eq!(
            std::fs::read_to_string(exec_path(child).join("in-b.txt")).unwrap(),
            "b\n"
        );
        std::fs::write(exec_path(child).join("still-writable"), "yes").unwrap();
    }

    let rows = list_json(profile.path());
    let c_row = row(&rows, &id(&c));
    assert_eq!(c_row["parent_branch_id"], id(&b));
    assert_eq!(c_row["parent_deleted"], true);
    assert_eq!(row(&rows, &id(&d))["parent_deleted"], false);

    let out = ah(profile.path()).args(["branch", "list"]).reliable_output().unwrap();
    let text = ok("branch list", &out);
    assert!(
        text.contains(&format!("parent {} (deleted)", id(&b))),
        "C is a root marked with its deleted parent:\n{text}"
    );
    for branch in [&d, &c] {
        let out = ah(profile.path())
            .args(["branch", "delete", &id(branch)])
            .reliable_output()
            .unwrap();
        ok("branch delete", &out);
    }
}

/// Inside a branch, `ah branch delete` accepts only that branch's strict
/// descendants (D5): B itself and a sibling root are refused, naming B.
#[test]
fn tree_delete_inside_a_branch_reaches_only_its_descendants() {
    let source = repo();
    let profile = TempDir::new().unwrap();
    let b = create_root(profile.path(), source.path());
    let sibling = create_root(profile.path(), source.path());
    let c = create_inside(profile.path(), &id(&b));
    for target in [id(&b), id(&sibling)] {
        let out = ah(profile.path())
            .args([
                "branch",
                "exec",
                &id(&b),
                "--",
                env!("CARGO_BIN_EXE_ah"),
                "branch",
                "delete",
                &target,
            ])
            .reliable_output()
            .unwrap();
        assert!(
            !out.status.success(),
            "deleting {target} from inside B must be refused"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(&id(&b)), "the refusal names B: {stderr}");
    }
    let out = ah(profile.path())
        .args([
            "branch",
            "exec",
            &id(&b),
            "--",
            env!("CARGO_BIN_EXE_ah"),
            "branch",
            "delete",
            &id(&c),
        ])
        .reliable_output()
        .unwrap();
    ok("delete C from inside B", &out);
}

fn show_json(profile: &Path, branch: &str) -> serde_json::Value {
    let out = ah(profile)
        .args(["branch", "show", branch, "--json"])
        .reliable_output()
        .unwrap();
    json(&ok(&format!("branch show {branch} --json"), &out))
}

/// `ah branch show` adds `parent_branch_id` and `children`
/// (`specs/CLI/snapshot.md` § `ah branch`, `list`): the children are the
/// live branches whose recorded parent is the one shown; a branch whose
/// parent was deleted keeps it, marked `parent_deleted`. The human form
/// prints the same facts. Red before: `show` printed neither.
#[test]
fn tree_show_reports_the_parent_and_the_children() {
    let source = repo();
    let profile = TempDir::new().unwrap();
    let b = create_root(profile.path(), source.path());
    let c1 = create_inside(profile.path(), &id(&b));
    let c2 = create_inside(profile.path(), &id(&b));
    let d = create_inside(profile.path(), &id(&c1));

    let shown = show_json(profile.path(), &id(&b));
    assert_eq!(shown["parent_branch_id"], serde_json::Value::Null);
    assert_eq!(shown["parent_deleted"], false);
    let mut children: Vec<String> = shown["children"]
        .as_array()
        .expect("children is an array")
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    children.sort();
    let mut expected = vec![id(&c1), id(&c2)];
    expected.sort();
    assert_eq!(children, expected, "B's children, not its grandchild D");

    let shown = show_json(profile.path(), &id(&c1));
    assert_eq!(shown["parent_branch_id"], id(&b));
    assert_eq!(shown["children"], serde_json::json!([id(&d)]));

    let out = ah(profile.path()).args(["branch", "show", &id(&c1)]).reliable_output().unwrap();
    let text = ok("branch show C1", &out);
    assert!(text.contains(&format!("parent: {}", id(&b))), "{text}");
    assert!(text.contains(&format!("children: {}", id(&d))), "{text}");

    let out = ah(profile.path())
        .args(["branch", "delete", &id(&b)])
        .reliable_output()
        .unwrap();
    ok("branch delete B", &out);
    let shown = show_json(profile.path(), &id(&c2));
    assert_eq!(shown["parent_branch_id"], id(&b), "the parent is genesis");
    assert_eq!(shown["parent_deleted"], true);
    assert_eq!(shown["children"], serde_json::json!([]));
    let out = ah(profile.path()).args(["branch", "show", &id(&c2)]).reliable_output().unwrap();
    let text = ok("branch show C2", &out);
    assert!(
        text.contains(&format!("parent: {} (deleted)", id(&b))),
        "{text}"
    );

    for branch in [&d, &c1, &c2] {
        let out = ah(profile.path())
            .args(["branch", "delete", &id(branch)])
            .reliable_output()
            .unwrap();
        ok("branch delete", &out);
    }
}

// ---------------------------------------------------------------------------
// Host-filesystem cells. They need the host prerequisites of
// `specs/Test-Filesystem.md` (`just create-test-filesystems`,
// `just start-ah-fs-snapshots-daemon`) and fail, never skip, without them;
// `just test-branch-tree-host-fs` runs them, and the generic gates leave
// them out by name (`BRANCH_TREE_HOST_FS_TESTS`).
// ---------------------------------------------------------------------------

#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

/// `ah branch create --json` with `provider` and a copy-on-write working copy,
/// at `cwd` on the host.
fn create_root_with(profile: &Path, cwd: &Path, provider: &str) -> serde_json::Value {
    let out = ah(profile)
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "cow-overlay",
        ])
        .args(["--fs-snapshots", provider, "--cwd"])
        .arg(cwd)
        .current_dir(cwd)
        .reliable_output()
        .unwrap();
    json(&ok(&format!("branch create ({provider})"), &out))
}

/// `ah branch create --json` with `provider`, run inside `parent`.
fn create_inside_with(profile: &Path, parent: &str, provider: &str) -> serde_json::Value {
    let out = ah(profile)
        .args(["branch", "exec", parent, "--", env!("CARGO_BIN_EXE_ah")])
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "cow-overlay",
        ])
        .args(["--fs-snapshots", provider])
        .reliable_output()
        .unwrap();
    json(&ok(
        &format!("branch create inside {parent} ({provider})"),
        &out,
    ))
}

/// Run `script` inside branch `b` and return its stdout.
fn exec_in(profile: &Path, b: &str, script: &str) -> String {
    let out = ah(profile)
        .args(["branch", "exec", b, "--", "sh", "-ec", script])
        .reliable_output()
        .unwrap();
    ok(&format!("exec in {b}: {script}"), &out)
}

fn delete(profile: &Path, b: &str) {
    let out = ah(profile).args(["branch", "delete", b]).reliable_output().unwrap();
    ok(&format!("branch delete {b}"), &out);
}

/// `(name, origin)` of every dataset and snapshot under the ZFS test dataset
/// (its branch clones are its siblings, `<dataset>-ah_branch_…`).
fn zfs_names_and_origins() -> Vec<(String, String)> {
    let dataset = host_zfs_isolation::zfs_test_dataset();
    let pool_root = dataset.split('/').next().unwrap().to_string();
    let out = Command::new("zfs")
        .args([
            "list",
            "-H",
            "-t",
            "filesystem,snapshot",
            "-o",
            "name,origin",
            "-r",
        ])
        .arg(&pool_root)
        .reliable_output()
        .expect("zfs list");
    assert!(
        out.status.success(),
        "zfs list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.starts_with(dataset.as_str()))
        .filter_map(|line| line.split_once('\t'))
        .map(|(name, origin)| (name.to_string(), origin.to_string()))
        .collect()
}

/// A git repository `ws` and an `ah` profile under `root`, a directory on
/// the filesystem a host cell exercises.
fn host_repo(root: &Path) -> (PathBuf, PathBuf) {
    let source = root.join("ws");
    std::fs::create_dir_all(&source).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test User"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(&source, args);
    }
    std::fs::write(source.join("README.md"), "# tree\n").unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-q", "-m", "init"]);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    (source, profile)
}

/// The clone dataset of branch `b` and its origin.
fn zfs_clone_of(b: &str) -> (String, String) {
    zfs_names_and_origins()
        .into_iter()
        .find(|(name, _)| !name.contains('@') && name.ends_with(b))
        .unwrap_or_else(|| panic!("no clone dataset for {b}: {:#?}", zfs_names_and_origins()))
}

/// Linux ZFS (real pool, this checkout's snapshot daemon). `B`; children `C1`
/// (from B@s1) and `C2` (from B@s2, newer); grandchild `D` of `C1`.
/// `ah branch delete B` exits 0; C1, C2 and D keep their content and stay
/// writable; C2 is promoted and C1 is a clone of C2's snapshot; `list
/// --json` shows C1 and C2 with `parent_branch_id` B and `parent_deleted`;
/// then `delete C2` promotes C1; finally deleting C1 and D leaves no dataset
/// or snapshot of the tree (`specs/CLI/snapshot.md` § `delete`). Red before:
/// "has dependent clones".
#[test]
fn tree_deleting_a_parent_keeps_its_children_zfs() {
    let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
    let fixture = tempfile::Builder::new()
        .prefix("wa3b-tree-zfs-")
        .tempdir_in(host_zfs_isolation::zfs_fixture_root())
        .unwrap();
    let (source, profile) = host_repo(fixture.path());
    // Every `ah` this test runs, and the nested `ah` inside `ah branch exec`,
    // talks to this checkout's snapshot daemon only.
    let socket = host_zfs_isolation::isolated_snapshots_socket();
    // SAFETY: nextest runs each test in its own process, and the variable is
    // set before any `ah` child starts and never removed.
    unsafe { std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket) };

    let b = id(&create_root_with(&profile, &source, "zfs"));
    exec_in(&profile, &b, "echo b > in-b.txt");
    let c1 = id(&create_inside_with(&profile, &b, "zfs"));
    exec_in(&profile, &b, "echo later > later.txt");
    let c2 = id(&create_inside_with(&profile, &b, "zfs"));
    exec_in(&profile, &c1, "echo c1 > in-c1.txt");
    let d = id(&create_inside_with(&profile, &c1, "zfs"));

    delete(&profile, &b);
    for (child, files) in [
        (&c1, "cat in-b.txt"),
        (&c2, "cat in-b.txt later.txt"),
        (&d, "cat in-b.txt in-c1.txt"),
    ] {
        let printed = exec_in(
            &profile,
            child,
            &format!("{files}; echo w > still-writable"),
        );
        assert!(
            printed.starts_with("b\n"),
            "{child} keeps B's content: {printed:?}"
        );
    }
    let (c2_clone, c2_origin) = zfs_clone_of(&c2);
    let (_, c1_origin) = zfs_clone_of(&c1);
    // Promoted, C2 is a clone of B's own origin, no longer of a snapshot of
    // B's clone (which is gone).
    assert!(
        !c2_origin.contains(&format!("{b}@")),
        "C2 was promoted out of B: its origin is {c2_origin}"
    );
    assert!(
        c1_origin.starts_with(&format!("{c2_clone}@")),
        "C1 is now a clone of C2's snapshot: {c1_origin}"
    );
    let rows = list_json(&profile);
    for child in [&c1, &c2] {
        assert_eq!(row(&rows, child)["parent_branch_id"], b.as_str());
        assert_eq!(row(&rows, child)["parent_deleted"], true);
    }

    delete(&profile, &c2);
    let (_, c1_origin) = zfs_clone_of(&c1);
    assert!(
        !c1_origin.contains(&c2),
        "deleting C2 promoted C1: {c1_origin}"
    );
    exec_in(&profile, &c1, "cat in-b.txt in-c1.txt");
    exec_in(&profile, &d, "cat in-c1.txt");

    delete(&profile, &c1);
    exec_in(&profile, &d, "cat in-b.txt in-c1.txt");
    delete(&profile, &d);
    let left: Vec<_> = zfs_names_and_origins()
        .into_iter()
        .filter(|(name, _)| [&b, &c1, &c2, &d].iter().any(|x| name.contains(x.as_str())))
        .collect();
    assert!(left.is_empty(), "the tree leaves nothing behind: {left:#?}");
    host_snapshots.assert_none_new("tree_deleting_a_parent_keeps_its_children_zfs");
}

/// The Btrfs subvolumes under `root` whose path names `branch`.
fn btrfs_subvolumes_naming(root: &Path, branch: &str) -> Vec<String> {
    let out = Command::new("btrfs")
        .args(["subvolume", "list", "-o"])
        .arg(root)
        .reliable_output()
        .expect("btrfs subvolume list");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains(branch))
        .map(str::to_string)
        .collect()
}

/// Linux Btrfs (the loop-device test filesystem). The same shape as the ZFS
/// cell: `ah branch delete B` exits 0; C1, C2 and D keep their content and
/// stay writable; each child is a sibling subvolume, not nested in B; `list
/// --json` shows C1 and C2 with `parent_branch_id` B and `parent_deleted`;
/// deleting the rest leaves no subvolume of the tree. (A failing `subvolume
/// delete` reported, not swallowed, is
/// `cleanup_failure_tests::a_subvolume_the_daemon_cannot_delete_fails_the_cleanup`.)
#[test]
fn tree_deleting_a_parent_keeps_its_children_btrfs() {
    let mount = ah_cli::test_config::get_btrfs_test_mount_point().unwrap_or_else(|error| {
        panic!("the Btrfs test filesystem is not available ({error:#}); run `just create-test-filesystems`")
    });
    let fixture = tempfile::Builder::new().prefix("wa3b-tree-btrfs-").tempdir_in(&mount).unwrap();
    // The Btrfs provider snapshots the subvolume the source is: make `ws` one.
    let made = Command::new("btrfs")
        .args(["subvolume", "create"])
        .arg(fixture.path().join("ws"))
        .reliable_output()
        .expect("btrfs subvolume create");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let (source, profile) = host_repo(fixture.path());
    let socket = host_zfs_isolation::isolated_snapshots_socket();
    // SAFETY: nextest runs each test in its own process, and the variable is
    // set before any `ah` child starts and never removed.
    unsafe { std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket) };

    let b_row = create_root_with(&profile, &source, "btrfs");
    let b = id(&b_row);
    exec_in(&profile, &b, "echo b > in-b.txt");
    let c1_row = create_inside_with(&profile, &b, "btrfs");
    let c1 = id(&c1_row);
    exec_in(&profile, &b, "echo later > later.txt");
    let c2 = id(&create_inside_with(&profile, &b, "btrfs"));
    exec_in(&profile, &c1, "echo c1 > in-c1.txt");
    let d = id(&create_inside_with(&profile, &c1, "btrfs"));
    assert!(
        !exec_path(&c1_row).starts_with(exec_path(&b_row)),
        "C1 is a sibling subvolume, not nested in B: {} under {}",
        exec_path(&c1_row).display(),
        exec_path(&b_row).display()
    );

    delete(&profile, &b);
    for (child, files) in [
        (&c1, "cat in-b.txt"),
        (&c2, "cat in-b.txt later.txt"),
        (&d, "cat in-b.txt in-c1.txt"),
    ] {
        let printed = exec_in(
            &profile,
            child,
            &format!("{files}; echo w > still-writable"),
        );
        assert!(
            printed.starts_with("b\n"),
            "{child} keeps B's content: {printed:?}"
        );
    }
    let rows = list_json(&profile);
    for child in [&c1, &c2] {
        assert_eq!(row(&rows, child)["parent_branch_id"], b.as_str());
        assert_eq!(row(&rows, child)["parent_deleted"], true);
    }
    for branch in [&c2, &d, &c1] {
        delete(&profile, branch);
    }
    for branch in [&b, &c1, &c2, &d] {
        let left = btrfs_subvolumes_naming(&ah_cli::test_config::btrfs::mount_point(), branch);
        assert!(left.is_empty(), "{branch} leaves no subvolume: {left:#?}");
    }
}

/// The snapshots `ah agent fs snapshots --json` lists for the AgentHarborFS
/// mount `mount`.
fn agentharborfs_snapshots(profile: &Path, mount: &str) -> Vec<serde_json::Value> {
    let out = ah(profile)
        .args(["agent", "fs", "snapshots", "--json", "--mount", mount])
        .reliable_output()
        .unwrap();
    json(&ok("agent fs snapshots", &out)).as_array().cloned().unwrap_or_default()
}

/// Linux AgentHarborFS FUSE (this checkout's snapshot daemon serves the
/// mount). The same shape inside one daemon: deleting B leaves C1, C2 and D
/// with their content, writable, and their recorded parent; the snapshot of
/// B that C1 was made from is listed as orphaned and goes with C1. (The
/// `EBUSY` of deleting an orphan with a dependent, and the blob reclaim, are
/// covered at the core by `a_branch_keeps_its_genesis_parent_and_its_orphan_snapshot`:
/// the control plane has no `snapshot.delete` request.)
#[test]
fn tree_deleting_a_parent_keeps_its_children_agentharborfs_fuse() {
    let root = ah_cli::test_config::get_preferred_test_filesystem_root()
        .unwrap_or_else(std::env::temp_dir);
    let fixture = tempfile::Builder::new().prefix("wa3b-tree-fuse-").tempdir_in(root).unwrap();
    let (source, profile) = host_repo(fixture.path());
    let socket = host_zfs_isolation::isolated_snapshots_socket();
    // SAFETY: nextest runs each test in its own process, and the variable is
    // set before any `ah` child starts and never removed.
    unsafe { std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket) };

    let b_row = create_root_with(&profile, &source, "agentharborfs");
    let b = id(&b_row);
    exec_in(&profile, &b, "echo b > in-b.txt");
    let c1 = id(&create_inside_with(&profile, &b, "agentharborfs"));
    exec_in(&profile, &b, "echo later > later.txt");
    let c2 = id(&create_inside_with(&profile, &b, "agentharborfs"));
    exec_in(&profile, &c1, "echo c1 > in-c1.txt");
    let d = id(&create_inside_with(&profile, &c1, "agentharborfs"));

    delete(&profile, &b);
    for (child, files) in [
        (&c1, "cat in-b.txt"),
        (&c2, "cat in-b.txt later.txt"),
        (&d, "cat in-b.txt in-c1.txt"),
    ] {
        let printed = exec_in(
            &profile,
            child,
            &format!("{files}; echo w > still-writable"),
        );
        assert!(
            printed.starts_with("b\n"),
            "{child} keeps B's content: {printed:?}"
        );
    }
    let rows = list_json(&profile);
    for child in [&c1, &c2] {
        assert_eq!(row(&rows, child)["parent_branch_id"], b.as_str());
        assert_eq!(row(&rows, child)["parent_deleted"], true);
    }
    // The mount holding the branches: the prefix of B's working copy up to
    // its `branches/` directory.
    let exec = exec_path(&b_row).to_string_lossy().into_owned();
    let mount = exec.split("/branches/").next().unwrap().to_string();
    // The daemon's branch ids are its own, so B's snapshots are told apart
    // by their orphan flag: none before B is deleted would be one.
    let orphans: Vec<_> = agentharborfs_snapshots(&profile, &mount)
        .into_iter()
        .filter(|s| s["orphaned"] == true)
        .collect();
    assert!(
        orphans.len() >= 2,
        "the snapshots of B that C1 and C2 were made from are listed as orphans: {orphans:#?}"
    );
    for branch in [&d, &c1, &c2] {
        delete(&profile, branch);
    }
    let left: Vec<_> = agentharborfs_snapshots(&profile, &mount)
        .into_iter()
        .filter(|s| orphans.iter().any(|o| o["id"] == s["id"]))
        .collect();
    assert!(
        left.is_empty(),
        "each orphan goes with its last dependent: {left:#?}"
    );
}
