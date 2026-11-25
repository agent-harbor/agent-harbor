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
