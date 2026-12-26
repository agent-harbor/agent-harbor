// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guard against the defect that has now been found twice: **two parsers
//! of one flag**.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "One parser per tool, shared".
//!
//! The exec-time veto has two sides and they read the same argv. The **shim**
//! ([`classify`]) asks "is this exec worth an `ExecCheckRequest`?"; the
//! **server** ([`RemovalPolicy::evaluate`]) asks "what does it remove?". Those
//! are two questions about one command line, and answering them with two
//! walks has produced the same bug twice:
//!
//! - `git clean -xdf -enode_modules` — the shim's walk did not know `-e`
//!   takes a value, so it read the `n` of a *pattern* as a dry-run flag and
//!   a real clean left the destructive class;
//! - `git clean -xdfe <pattern>` — the server's walk did not read a
//!   **clustered** `-e`, so it judged the exclusion pattern as a pathspec.
//!   `git clean -xdfe <home>` was refused as "the user's home directory"
//!   while the command never left the repository it was run in.
//!
//! Both sides now call one parser per tool, in the crate they already share
//! (`ah_command_trace_proto::exec_veto`). This test is what makes that
//! structural fact stay true.
//!
//! # Why this is not a tautology
//!
//! Both sides calling one function would, on its own, make any comparison
//! between them trivially green. So nothing here is compared against
//! anything the parser computed. Every row carries **hand-written facts** —
//! the subcommand, the directories, the exclusion patterns, the pathspecs,
//! the start points, whether the command removes — and **a hand-written
//! verdict**, and the test asserts three things against them:
//!
//! 1. the shared parse produces exactly those facts;
//! 2. the shim's public entry point, `classify`, agrees about whether this
//!    exec is in the destructive class;
//! 3. the server's public entry point, `RemovalPolicy::evaluate`, produces
//!    exactly that verdict.
//!
//! A future divergence is caught by (1) and (3) together. Someone who
//! reintroduces a second walk in the server — the exact regression this
//! round fixes — leaves the facts in (1) green and turns (3) red, because
//! the operands that second walk picks out differ from the hand-written
//! ones. Someone who "fixes" the shared parser to match a second walk turns
//! (1) red, because the facts are written here and not read from the code.
//!
//! The rows marked DISCRIMINATING are the ones that were **red before this
//! change**: run this file against the sources of `012f5f2dc` and
//! `git clean -xdfe <home>` denies instead of allowing.

use std::fs;
use std::path::{Path, PathBuf};

use ah_command_trace_proto::exec_veto::{Classified, RemovalOp};
use ah_command_trace_proto::{
    ExecCheckRequest, classify, command_id_for_pid, parse_find, parse_git,
};
use ah_command_trace_server::exec_policy::RemovalPolicy;

/// The verdict a row expects from the server.
#[derive(Debug)]
enum Verdict {
    Allow,
    /// Denied, and the reason must name this — the operand the command
    /// really acts on. A row cannot pass on a denial that names the wrong
    /// path, which is precisely the failure the clustered `-e` produced.
    Deny(String),
}

/// What the two sides share about one `git` command line, written out by
/// hand.
struct GitRow {
    name: &'static str,
    /// The argv as the exec spells it, `argv[0]` included.
    argv: Vec<String>,
    cwd: PathBuf,
    /// Index of the `git`'s own `argv[0]`: `0`, or `1` behind a wrapper.
    argv_offset: usize,
    // ── The facts. None of these is computed from the parser. ───────────
    destructive_clean: bool,
    directories: Vec<String>,
    excludes: Vec<String>,
    pathspecs: Vec<String>,
    // ── The verdict. Also by hand. ──────────────────────────────────────
    verdict: Verdict,
}

/// The same for a `find`.
struct FindRow {
    name: &'static str,
    argv: Vec<String>,
    cwd: PathBuf,
    argv_offset: usize,
    asks: bool,
    starts: Vec<String>,
    follows_links: bool,
    verdict: Verdict,
}

/// The tree every row is judged against.
///
/// Nothing in it is ever removed: a verdict is a pure function of the
/// request and the paths the policy reads, so this test **executes no
/// command at all**. Every row is an assertion about an `ExecCheckRequest`.
struct Tree {
    _base: tempfile::TempDir,
    outside: PathBuf,
    workspace: PathBuf,
    home: PathBuf,
    scratch: PathBuf,
}

fn tree() -> (Tree, RemovalPolicy) {
    let base = tempfile::Builder::new()
        .prefix("ah-one-parser-")
        .tempdir()
        .expect("temporary tree");
    let outside = fs::canonicalize(base.path()).expect("canonical base");
    let workspace = outside.join("workspace");
    let home = outside.join("home");
    let scratch = outside.join("scratch");
    for directory in [
        &workspace,
        &home,
        &scratch,
        &workspace.join("build"),
        &home.join("Documents"),
    ] {
        fs::create_dir_all(directory).expect("create directory");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&home, workspace.join("link-to-home")).expect("home link");
    let policy = RemovalPolicy::for_workspace(&workspace)
        .with_writable_root(&scratch)
        .with_home(Some(home.clone()));
    (
        Tree {
            _base: base,
            outside,
            workspace,
            home,
            scratch,
        },
        policy,
    )
}

fn request(argv: &[String], cwd: &Path) -> ExecCheckRequest {
    ExecCheckRequest {
        command_id: command_id_for_pid(4242),
        pid: 4242,
        ppid: 4241,
        cwd: cwd.as_os_str().as_encoded_bytes().to_vec(),
        executable: argv[0].as_bytes().to_vec(),
        args: argv.iter().map(|word| word.as_bytes().to_vec()).collect(),
        session_id: b"one-parser".to_vec(),
    }
}

fn words(argv: &[&str]) -> Vec<String> {
    argv.iter().map(|word| (*word).to_string()).collect()
}

fn bytes(list: &[String]) -> Vec<Vec<u8>> {
    list.iter().map(|word| word.as_bytes().to_vec()).collect()
}

/// Check one row's verdict against the server's public entry point.
fn check_verdict(
    policy: &RemovalPolicy,
    name: &str,
    argv: &[String],
    cwd: &Path,
    expected: &Verdict,
) {
    let decision = policy.evaluate(&request(argv, cwd));
    match expected {
        Verdict::Allow => assert!(
            decision.is_allow(),
            "{name}: expected Allow, got Deny({:?})",
            decision.reason()
        ),
        Verdict::Deny(named) => {
            let reason = decision
                .reason()
                .unwrap_or_else(|| panic!("{name}: expected a denial naming {named}, got Allow"));
            assert!(
                reason.contains(named.as_str()),
                "{name}: the denial must name {named}, but it reads {reason:?}"
            );
        }
    }
}

/// `git clean`: one parse, two questions, and an exclusion pattern that is
/// neither a flag nor a path.
#[test]
fn both_sides_read_one_git_clean_argument_language() {
    let (tree, policy) = tree();
    let home = tree.home.display().to_string();
    let scratch = tree.scratch.display().to_string();
    let workspace = &tree.workspace;

    let git = |name: &'static str,
               argv: &[&str],
               cwd: &Path,
               destructive_clean: bool,
               directories: &[&str],
               excludes: &[&str],
               pathspecs: &[&str],
               verdict: Verdict| GitRow {
        name,
        argv: words(argv),
        cwd: cwd.to_path_buf(),
        argv_offset: 0,
        destructive_clean,
        directories: words(directories),
        excludes: words(excludes),
        pathspecs: words(pathspecs),
        verdict,
    };

    let mut rows = vec![
        git(
            "an ordinary clean of the session's own tree",
            &["git", "clean", "-xdf"],
            workspace,
            true,
            &[],
            &[],
            &[],
            Verdict::Allow,
        ),
        git(
            "a clean run in the home directory",
            &["git", "clean", "-xdf"],
            &tree.home,
            true,
            &[],
            &[],
            &[],
            Verdict::Deny(home.clone()),
        ),
        git(
            "git clean -f removes nothing untracked-and-ignored, so nobody is asked",
            &["git", "clean", "-f"],
            &tree.home,
            false,
            &[],
            &[],
            &[],
            Verdict::Allow,
        ),
        git(
            "a dry run removes nothing",
            &["git", "clean", "-nxd"],
            &tree.home,
            false,
            &[],
            &[],
            &[],
            Verdict::Allow,
        ),
        git(
            "-C names the tree the clean walks",
            &["git", "-C", &home, "clean", "-xdf"],
            workspace,
            true,
            &[&home],
            &[],
            &[],
            Verdict::Deny(home.clone()),
        ),
        git(
            "--work-tree=, the spelling that carries its value",
            &["git", "--work-tree=/", "clean", "-xdf"],
            workspace,
            true,
            &["/"],
            &[],
            &[],
            Verdict::Deny("/".to_string()),
        ),
        git(
            "a pathspec outside the workspace",
            &["git", "clean", "-xdf", "--", "/etc/ssl/certs"],
            workspace,
            true,
            &[],
            &[],
            &["/etc/ssl/certs"],
            Verdict::Deny("/etc/ssl/certs".to_string()),
        ),
        // ── DISCRIMINATING. Red before this change. ─────────────────────
        git(
            "DISCRIMINATING: -xdfe <home> excludes a pattern and removes nothing there",
            &["git", "clean", "-xdfe", &home],
            workspace,
            true,
            &[],
            &[&home],
            &[],
            Verdict::Allow,
        ),
        git(
            "DISCRIMINATING: -xdfe / likewise — the filesystem root is a pattern here",
            &["git", "clean", "-xdfe", "/"],
            workspace,
            true,
            &[],
            &["/"],
            &[],
            Verdict::Allow,
        ),
        git(
            "DISCRIMINATING: -xdfe <home> <pathspec> judges the pathspec, not the pattern",
            &["git", "clean", "-xdfe", &home, "/etc/ssl/certs"],
            workspace,
            true,
            &[],
            &[&home],
            &["/etc/ssl/certs"],
            Verdict::Deny("/etc/ssl/certs".to_string()),
        ),
        git(
            "DISCRIMINATING: -xdfe -e <home> — the cluster's value is the second -e, so \
             <home> IS a pathspec",
            &["git", "clean", "-xdfe", "-e", &home],
            workspace,
            true,
            &[],
            &["-e"],
            &[&home],
            Verdict::Deny(home.clone()),
        ),
        // The separate-word spellings, which the server already read: they
        // are here so the two spellings are asserted side by side and
        // cannot be taught different things again.
        git(
            "-e <pattern>, the separate-word spelling",
            &["git", "clean", "-xdf", "-e", &home],
            workspace,
            true,
            &[],
            &[&home],
            &[],
            Verdict::Allow,
        ),
        git(
            "-e<pattern>, the attached spelling",
            &["git", "clean", "-xdf", &format!("-e{home}")],
            workspace,
            true,
            &[],
            &[&home],
            &[],
            Verdict::Allow,
        ),
        git(
            "--exclude <pattern>",
            &["git", "clean", "-xdf", "--exclude", &home],
            workspace,
            true,
            &[],
            &[&home],
            &[],
            Verdict::Allow,
        ),
        git(
            "--exclude=<pattern>",
            &["git", "clean", "-xdf", &format!("--exclude={home}")],
            workspace,
            true,
            &[],
            &[&home],
            &[],
            Verdict::Allow,
        ),
        git(
            "a pattern that looks like a dry-run flag is a pattern, clustered",
            &["git", "clean", "-xdfe", "-n"],
            &tree.home,
            true,
            &[],
            &["-n"],
            &[],
            Verdict::Deny(home.clone()),
        ),
        git(
            "…and in the attached spelling",
            &["git", "clean", "-xdf", "-enode_modules"],
            &tree.home,
            true,
            &[],
            &["node_modules"],
            &[],
            Verdict::Deny(home.clone()),
        ),
        git(
            "two patterns",
            &[
                "git",
                "clean",
                "-xdf",
                "-e",
                "p1",
                "-e",
                "p2",
                "/etc/ssl/certs",
            ],
            workspace,
            true,
            &[],
            &["p1", "p2"],
            &["/etc/ssl/certs"],
            Verdict::Deny("/etc/ssl/certs".to_string()),
        ),
        git(
            "a dangling -e has no value to take and leaves the clean destructive",
            &["git", "clean", "-xdfe"],
            &tree.home,
            true,
            &[],
            &[],
            &[],
            Verdict::Deny(home.clone()),
        ),
        git(
            "after --, a -n is a pathspec and not a flag",
            &["git", "clean", "-xdf", "--", "-n"],
            workspace,
            true,
            &[],
            &[],
            &["-n"],
            Verdict::Allow,
        ),
        git(
            "-e before the removing flags swallows them, so this clean removes nothing",
            &["git", "clean", "-exd"],
            &tree.home,
            false,
            &[],
            &["xd"],
            &[],
            Verdict::Allow,
        ),
        git(
            "a clean whose pathspec is a writable root in its entirety",
            &["git", "clean", "-xdf", "--", &scratch],
            workspace,
            true,
            &[],
            &[],
            &[&scratch],
            Verdict::Deny(scratch.clone()),
        ),
    ];
    // Behind a wrapper the operands judged are the wrapped command's, and
    // the shared parse is handed the same slice.
    rows.push(GitRow {
        name: "DISCRIMINATING: env git clean -xdfe <home>, read from the git's own argv",
        argv: words(&["env", "git", "clean", "-xdfe", &home]),
        cwd: workspace.to_path_buf(),
        argv_offset: 1,
        destructive_clean: true,
        directories: Vec::new(),
        excludes: vec![home.clone()],
        pathspecs: Vec::new(),
        verdict: Verdict::Allow,
    });

    assert!(rows.len() >= 20, "the table must not quietly shrink");
    for row in &rows {
        let argv: Vec<Vec<u8>> = bytes(&row.argv);

        // (1) The shared parse produces exactly the hand-written facts.
        let parsed = parse_git(&argv[row.argv_offset..]);
        assert_eq!(
            parsed.is_destructive_clean(),
            row.destructive_clean,
            "{}: is_destructive_clean",
            row.name
        );
        assert_eq!(
            parsed.directories,
            bytes(&row.directories),
            "{}: directories",
            row.name
        );
        assert_eq!(
            parsed.excludes,
            bytes(&row.excludes),
            "{}: excludes",
            row.name
        );
        assert_eq!(
            parsed.pathspecs,
            bytes(&row.pathspecs),
            "{}: pathspecs",
            row.name
        );

        // (2) The shim's public entry point agrees about the class.
        let classified = classify(row.argv[0].as_bytes(), &argv);
        assert_eq!(
            classified,
            row.destructive_clean.then_some(Classified::Removal {
                op: RemovalOp::GitClean,
                argv_offset: row.argv_offset,
            }),
            "{}: classify",
            row.name
        );

        // (3) The server's public entry point produces the hand-written
        //     verdict. A second walk here would pick different operands and
        //     turn this red while (1) stayed green.
        check_verdict(&policy, row.name, &row.argv, &row.cwd, &row.verdict);
    }
    // The tree is only read, never written to by the policy.
    assert!(tree.outside.join("workspace").is_dir());
}

/// `find`: one parse decides where the expression begins, which tokens take
/// a value, and which actions remove — and both sides read that one answer.
#[test]
fn both_sides_read_one_find_argument_language() {
    let (tree, policy) = tree();
    let home = tree.home.display().to_string();
    let build = tree.workspace.join("build").display().to_string();
    let workspace = &tree.workspace;

    let find = |name: &'static str,
                argv: &[&str],
                cwd: &Path,
                asks: bool,
                starts: &[&str],
                follows_links: bool,
                verdict: Verdict| FindRow {
        name,
        argv: words(argv),
        cwd: cwd.to_path_buf(),
        argv_offset: 0,
        asks,
        starts: words(starts),
        follows_links,
        verdict,
    };

    let mut rows = vec![
        find(
            "a walk of the session's own build directory",
            &["find", &build, "-delete"],
            workspace,
            true,
            &[&build],
            false,
            Verdict::Allow,
        ),
        find(
            "a walk of the home directory",
            &["find", &home, "-delete"],
            workspace,
            true,
            &[&home],
            false,
            Verdict::Deny(home.clone()),
        ),
        find(
            "no removing action, so nobody is asked",
            &["find", &home, "-name", "*.o"],
            workspace,
            false,
            &[&home],
            false,
            Verdict::Allow,
        ),
        find(
            "-rm is bfs's spelling of -delete",
            &["find", &home, "-rm"],
            workspace,
            true,
            &[&home],
            false,
            Verdict::Deny(home.clone()),
        ),
        find(
            // The snapshot's injected flags: a parser that stopped at `-S`
            // would take the start point to be `.` and judge the working
            // directory instead of the tree walked.
            "the shell snapshot's injected leading flags do not hide the start point",
            &[
                "find",
                "-S",
                "dfs",
                "-regextype",
                "findutils-default",
                &home,
                "-delete",
            ],
            workspace,
            true,
            &[&home],
            false,
            Verdict::Deny(home.clone()),
        ),
        find(
            "-f names a start point as an option",
            &["find", "-f", &home, "-delete"],
            workspace,
            true,
            &[&home],
            false,
            Verdict::Deny(home.clone()),
        ),
        find(
            "an -exec through a wrapper is still an -exec rm",
            &["find", &home, "-exec", "env", "rm", "-rf", "{}", ";"],
            workspace,
            true,
            &[&home],
            false,
            Verdict::Deny(home.clone()),
        ),
        find(
            "an -exec whose utility removes nothing is not in the class",
            &["find", &home, "-exec", "echo", "{}", ";"],
            workspace,
            false,
            &[&home],
            false,
            Verdict::Allow,
        ),
        find(
            // bfs mixes paths and expressions freely, so a word the parse
            // cannot place is another path to walk.
            "a word the expression cannot account for refuses the whole command",
            &["find", &build, "-delete", &home],
            workspace,
            true,
            &[&build],
            false,
            Verdict::Deny("cannot all be judged".to_string()),
        ),
        find(
            // On the language's own reading `-name` takes `-delete` as its
            // PATTERN and the command removes nothing. The shim asks anyway
            // — `shadowed_removing_word` — so a mistake in the value table
            // cannot hide an action, and one round trip is the whole cost.
            "a removing word consumed as a predicate's value still costs a round trip",
            &["find", &build, "-name", "-delete"],
            workspace,
            true,
            &[&build],
            false,
            Verdict::Allow,
        ),
        find(
            "…and the same shape over a tree the session may not write is refused",
            &["find", &home, "-name", "-delete"],
            workspace,
            true,
            &[&home],
            false,
            Verdict::Deny(home.clone()),
        ),
        find(
            // …but a `-delete` inside an `-exec` block belongs to the
            // utility, which here removes nothing.
            "a -delete inside an -exec block is the utility's argument",
            &["find", &home, "-exec", "echo", "-delete", ";"],
            workspace,
            false,
            &[&home],
            false,
            Verdict::Allow,
        ),
    ];
    rows.push(FindRow {
        name: "env find <home> -delete, read from the find's own argv",
        argv: words(&["env", "find", &home, "-delete"]),
        cwd: workspace.to_path_buf(),
        argv_offset: 1,
        asks: true,
        starts: vec![home.clone()],
        follows_links: false,
        verdict: Verdict::Deny(home.clone()),
    });
    // The link `tree()` makes for this row exists on Unix only (Windows
    // creates symlinks only with a privilege).
    #[cfg(unix)]
    rows.push(find(
        "-L dereferences the start points named on the command line",
        &["find", "-L", "link-to-home", "-delete"],
        workspace,
        true,
        &["link-to-home"],
        true,
        Verdict::Deny(home.clone()),
    ));

    assert!(
        rows.len() >= if cfg!(unix) { 14 } else { 13 },
        "the table must not quietly shrink"
    );
    for row in &rows {
        let argv: Vec<Vec<u8>> = bytes(&row.argv);

        // (1) The shared parse produces exactly the hand-written facts.
        let parsed = parse_find(&argv[row.argv_offset..]);
        assert_eq!(parsed.starts, bytes(&row.starts), "{}: starts", row.name);
        assert_eq!(
            parsed.follows_links, row.follows_links,
            "{}: follows_links",
            row.name
        );
        assert_eq!(
            parsed.might_remove(),
            row.asks,
            "{}: might_remove",
            row.name
        );

        // (2) The shim's public entry point agrees about the class.
        assert_eq!(
            classify(row.argv[0].as_bytes(), &argv),
            row.asks.then_some(Classified::Removal {
                op: RemovalOp::Find,
                argv_offset: row.argv_offset,
            }),
            "{}: classify",
            row.name
        );

        // (3) The server's public entry point produces the hand-written
        //     verdict, over the start points this one parse enumerated.
        check_verdict(&policy, row.name, &row.argv, &row.cwd, &row.verdict);
    }
}

/// `rm`, `rmdir`, `unlink`, `shred`, `mv` and `rename` have **one** parser
/// already — the server's — and this test says so rather than inventing a
/// second place for it.
///
/// The shim classifies these six by **basename alone**: `classify_tool`
/// returns a `Removal` for `rm` without looking at a single argument, so
/// there is nothing on the shim side for the server's `parse_options` /
/// `move_operands` to drift from. That is not an oversight. The shim's
/// question for these tools has no argv-dependent answer — every `rm` is
/// worth asking about — so the cheapest correct predicate is the name, and
/// `find`, `git` and `rsync` are the tools whose class membership depends on
/// what the arguments say.
///
/// Kept as an executable assertion rather than a comment: if someone ever
/// teaches the shim to read an `rm`'s arguments, these rows go red and the
/// reader is sent here to decide whether the parse belongs in the shared
/// crate too.
#[test]
fn rm_rmdir_unlink_shred_and_mv_are_classified_by_name_alone() {
    for (program, op) in [
        ("rm", RemovalOp::Rm),
        ("rmdir", RemovalOp::Rmdir),
        ("unlink", RemovalOp::Unlink),
        ("shred", RemovalOp::Shred),
        ("mv", RemovalOp::Mv),
        ("rename", RemovalOp::Rename),
    ] {
        // Every argv shape these tools take, including ones that remove
        // nothing at all, is classified identically — by the name.
        for argv in [
            vec![program],
            vec![program, "--help"],
            vec![program, "-rf", "/"],
            vec![program, "--no-preserve-root", "-rf", "/"],
            vec![program, "-e", "pattern"],
            vec![program, "--", "-n"],
            vec![program, "a", "b"],
        ] {
            let args: Vec<Vec<u8>> = argv.iter().map(|w| w.as_bytes().to_vec()).collect();
            assert_eq!(
                classify(program.as_bytes(), &args),
                Some(Classified::Removal { op, argv_offset: 0 }),
                "{argv:?} must be classified by its name and nothing else"
            );
        }
    }
}
