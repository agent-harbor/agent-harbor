// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Git operations of the plain Git adapter, through the `git` CLI.
//!
//! Every command runs with argv only (no shell), with `--` before
//! user-supplied repository URLs, and without inherited `GIT_*` variables that
//! would redirect it to another repository. Interactive credential prompts
//! are disabled: a materializer runs unattended.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Stdio};

/// Variables that point Git at a repository other than the one named.
const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Run `git -C dir args…` and return its trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for variable in REDIRECTING_VARIABLES {
        command.env_remove(variable);
    }
    let output = command
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether `text` is a full SHA-1 or SHA-256 object ID.
pub fn is_full_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

/// Fetch `revision` of `url` into the bare cache repository `bare` (created
/// when absent) and return the commit it names. The commit is kept reachable
/// under `refs/ah/pins/`, so a later materialization finds it in the cache.
pub fn fetch_pin(bare: &Path, url: &str, revision: &str) -> Result<String, String> {
    if revision.starts_with('-') || url.starts_with('-') {
        return Err("a URL or revision may not start with '-'".to_string());
    }
    if !bare.join("HEAD").is_file() {
        let parent = bare.parent().ok_or("the cache repository has no parent")?;
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        git(
            parent,
            &["init", "--quiet", "--bare", &bare.display().to_string()],
        )?;
    }
    let temporary = format!("refs/ah/fetch/{}", unique_suffix());
    let refspec = format!("+{revision}:{temporary}");
    let fetched = git(
        bare,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            url,
            &refspec,
        ],
    );
    let commit = match fetched {
        Ok(_) => {
            let commit = git(
                bare,
                &["rev-parse", "--verify", &format!("{temporary}^{{commit}}")],
            );
            let _ = git(bare, &["update-ref", "-d", &temporary]);
            commit?
        }
        // A commit the remote does not advertise: fetch its branches and tags
        // and look for it there.
        Err(error) if is_full_object_id(revision) => {
            git(
                bare,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    url,
                    "+refs/heads/*:refs/ah/all/heads/*",
                    "+refs/tags/*:refs/ah/all/tags/*",
                ],
            )
            .map_err(|all| format!("{error}; then {all}"))?;
            git(
                bare,
                &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
            )
            .map_err(|_| format!("commit {revision} is not reachable from {url}"))?
        }
        Err(error) => return Err(error),
    };
    git(
        bare,
        &["update-ref", &format!("refs/ah/pins/{commit}"), &commit],
    )?;
    Ok(commit)
}

/// The content of `path` at `commit` in `repo`.
pub fn show_file(repo: &Path, commit: &str, path: &str) -> Result<String, String> {
    git(repo, &["show", &format!("{commit}:{path}")])
}

/// Clone `url` to `target` (self-contained: no alternates, no hard links) and
/// check out `commit`, detached.
pub fn clone_at(url: &str, commit: &str, target: &Path) -> Result<(), String> {
    if url.starts_with('-') {
        return Err("a URL may not start with '-'".to_string());
    }
    if !is_full_object_id(commit) {
        return Err(format!("{commit} is not a full commit ID"));
    }
    let parent = target.parent().ok_or("the clone target has no parent")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    git(
        parent,
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            "--no-hardlinks",
            "--",
            url,
            &target.display().to_string(),
        ],
    )?;
    if git(target, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_err() {
        git(target, &["fetch", "--quiet", "--no-tags", "origin", commit])?;
    }
    git(
        target,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--detach",
            commit,
        ],
    )?;
    Ok(())
}

/// `HEAD` and `HEAD^{tree}` of the repository at `dir`.
pub fn head_and_tree(dir: &Path) -> Result<(String, String), String> {
    let text = git(dir, &["rev-parse", "HEAD", "HEAD^{tree}"])?;
    let mut lines = text.lines();
    match (lines.next(), lines.next()) {
        (Some(head), Some(tree)) => Ok((head.to_string(), tree.to_string())),
        _ => Err(format!("unexpected git rev-parse output {text:?}")),
    }
}

/// The branch the remote's `HEAD` names (`git ls-remote --symref <url> HEAD`
/// prints `ref: refs/heads/<branch>\tHEAD`), or `None` when the remote's
/// `HEAD` is detached or absent.
/// <https://git-scm.com/docs/git-ls-remote#Documentation/git-ls-remote.txt---symref>
pub fn remote_head_branch(dir: &Path, url: &str) -> Result<Option<String>, String> {
    if url.starts_with('-') {
        return Err("a URL may not start with '-'".to_string());
    }
    let listing = git(dir, &["ls-remote", "--symref", "--", url, "HEAD"])?;
    Ok(listing.lines().find_map(|line| {
        let (target, name) = line.strip_prefix("ref: ")?.split_once('\t')?;
        (name == "HEAD").then(|| target.strip_prefix("refs/heads/").map(str::to_string))?
    }))
}

/// Whether the remote has the branch `refs/heads/<branch>`. `ls-remote`
/// matches patterns against the tail of each ref, so the listing is filtered
/// for the exact ref.
pub fn remote_has_branch(dir: &Path, url: &str, branch: &str) -> Result<bool, String> {
    if url.starts_with('-') {
        return Err("a URL may not start with '-'".to_string());
    }
    let reference = format!("refs/heads/{branch}");
    let listing = git(dir, &["ls-remote", "--heads", "--", url, &reference])?;
    Ok(listing
        .lines()
        .any(|line| line.split_once('\t').is_some_and(|(_, name)| name == reference)))
}

/// Every directory of `commit`'s tree in `repo`, relative to its root and
/// `/`-separated (`git ls-tree -r -d --name-only -z`,
/// <https://git-scm.com/docs/git-ls-tree>). Path-prefix selections are
/// checked against this list (`specs/Workspace-Repositories.md`
/// § "Path-prefix selections").
pub fn tree_directories(repo: &Path, commit: &str) -> Result<Vec<String>, String> {
    let listing = git(repo, &["ls-tree", "-r", "-d", "--name-only", "-z", commit])?;
    let mut directories: Vec<String> = listing
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    directories.sort();
    Ok(directories)
}
