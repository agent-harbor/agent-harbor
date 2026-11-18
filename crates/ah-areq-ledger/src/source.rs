// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading the workspace: each repository's branch roles and, at each role
//! branch and the newest release tag, its spec cards and milestones
//! (`specs/Manager-Agent.md` `FM-AREQ41`).
//!
//! Files are read as git stores them at a ref (`git ls-tree`, then one
//! `git cat-file --batch`), never from a working tree, so a checkout on
//! another branch or with uncommitted edits does not change the ledger.
//! A remote-tracking branch (`origin/<b>`) is preferred to the local one:
//! it is what was pushed, which is what every host agrees on.
//!
//! Parsed snapshots are cached by the ref's commit id, so a refresh that
//! finds no ref moved runs only `git rev-parse` per ref.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use serde::Deserialize;

use crate::card::{Card, parse_cards};
use crate::milestones::{Milestone, PlanDoc, parse_milestones, parse_plan_doc};

/// The release tags the `shipped` stage reads, newest by creation date first.
pub const RELEASE_TAG_PATTERNS: &[&str] = &["refs/tags/v[0-9]*"];

/// The remote whose branches are preferred to local ones.
pub const PREFERRED_REMOTE: &str = "origin";

/// A repository of the workspace and the branches its roles name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRoles {
    /// The repository's name in the workspace (`agent-harbor`).
    pub name: String,
    /// Its checkout.
    pub path: PathBuf,
    /// The mainline branch (`dev`, or `latest` for a spec repository).
    pub mainline: String,
    /// The unstable branch (`agents`), when it differs from the mainline.
    pub unstable: Option<String>,
    /// Whether one of its roles is the branch `latest` (`FM-AREQ41`'s
    /// condition for global proposals).
    pub has_latest: bool,
}

/// The JSON of `repro ws branch-roles --json`, as far as the ledger reads it.
#[derive(Deserialize)]
struct BranchRolesJson {
    #[serde(rename = "workspaceRoot")]
    workspace_root: Option<String>,
    root: Option<RepoRolesJson>,
    #[serde(default)]
    repos: Vec<RepoRolesJson>,
}

#[derive(Deserialize)]
struct RepoRolesJson {
    name: String,
    path: String,
    #[serde(default)]
    roles: Vec<RoleJson>,
}

#[derive(Deserialize)]
struct RoleJson {
    role: String,
    #[serde(rename = "roleBranch")]
    role_branch: Option<String>,
}

/// The repositories of `repro ws branch-roles --json` output. The workspace
/// root repository is included as `workspace-root`, since its specs are a
/// repository's like any other's.
pub fn roles_from_repro_json(json: &str, workspace_root: &Path) -> Result<Vec<RepoRoles>, String> {
    let parsed: BranchRolesJson =
        serde_json::from_str(json).map_err(|e| format!("repro ws branch-roles --json: {e}"))?;
    let root = parsed
        .workspace_root
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.to_path_buf());
    let mut repos = Vec::new();
    let root_entry = parsed.root.map(|mut r| {
        r.name = "workspace-root".to_string();
        r
    });
    for repo in root_entry.into_iter().chain(parsed.repos) {
        let branch = |role: &str| {
            repo.roles
                .iter()
                .find(|r| r.role == role)
                .and_then(|r| r.role_branch.clone())
                .filter(|b| !b.is_empty())
        };
        let Some(mainline) = branch("mainline") else {
            continue;
        };
        let unstable = branch("unstable").filter(|u| *u != mainline);
        let has_latest = repo.roles.iter().any(|r| r.role_branch.as_deref() == Some("latest"));
        repos.push(RepoRoles {
            path: root.join(&repo.path),
            name: repo.name,
            mainline,
            unstable,
            has_latest,
        });
    }
    Ok(repos)
}

/// Ask `repro` for the workspace's branch roles.
pub fn roles_from_repro(workspace_root: &Path) -> Result<Vec<RepoRoles>, String> {
    let output = Command::new("repro")
        .args(["ws", "branch-roles", "--json"])
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| format!("could not run `repro ws branch-roles --json`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`repro ws branch-roles --json` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    roles_from_repro_json(&String::from_utf8_lossy(&output.stdout), workspace_root)
}

/// Without `repro`: every git repository directly under the workspace root
/// (and the root itself), with `latest`, `dev`, `main` or `master` as its
/// mainline, whichever exists first, and `agents` as its unstable branch
/// when it exists.
pub fn probe_roles(workspace_root: &Path) -> Vec<RepoRoles> {
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    if workspace_root.join(".git").exists() {
        candidates.push(("workspace-root".to_string(), workspace_root.to_path_buf()));
    }
    if let Ok(entries) = std::fs::read_dir(workspace_root) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(".git").exists())
            .collect();
        dirs.sort();
        for dir in dirs {
            if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
                candidates.push((name.to_string(), dir.clone()));
            }
        }
    }
    candidates
        .into_iter()
        .filter_map(|(name, path)| {
            let mainline = ["latest", "dev", "main", "master"]
                .into_iter()
                .find(|b| resolve_ref(&path, b).is_some())?;
            let unstable = resolve_ref(&path, "agents").map(|_| "agents".to_string());
            Some(RepoRoles {
                has_latest: mainline == "latest",
                mainline: mainline.to_string(),
                unstable,
                name,
                path,
            })
        })
        .collect()
}

/// The commit a branch names: `origin/<branch>` when it exists, else the
/// local branch. `(ref name, commit id)`.
pub fn resolve_ref(repo: &Path, branch: &str) -> Option<(String, String)> {
    [
        format!("refs/remotes/{PREFERRED_REMOTE}/{branch}"),
        format!("refs/heads/{branch}"),
    ]
    .into_iter()
    .find_map(|name| rev_parse(repo, &name).map(|oid| (name, oid)))
}

fn rev_parse(repo: &Path, name: &str) -> Option<String> {
    let output = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )
    .ok()?;
    let oid = output.trim();
    (!oid.is_empty()).then(|| oid.to_string())
}

/// The newest release tag, `(ref name, commit id)`.
pub fn newest_release_tag(repo: &Path) -> Option<(String, String)> {
    let mut args = vec![
        "for-each-ref",
        "--sort=-creatordate",
        "--count=1",
        "--format=%(refname)",
    ];
    args.extend(RELEASE_TAG_PATTERNS);
    let name = git(repo, &args).ok()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    rev_parse(repo, &name).map(|oid| (name, oid))
}

/// Run git in `repo`, returning stdout.
pub fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| format!("could not run git {}: {e}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "`git {}` failed in {}: {}",
            args.join(" "),
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The parsed specs and milestones of one repository at one commit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeSnapshot {
    /// `(spec path, card)`, in path then file order.
    pub cards: Vec<(String, Card)>,
    /// `(milestones file path, milestone)`.
    pub milestones: Vec<(String, Milestone)>,
    /// `(milestones file path, its document facts)`.
    pub plans: Vec<(String, PlanDoc)>,
}

/// Whether a path is read for AREQ cards: Markdown under `specs/`, or a
/// top-level `Authoritative-Requirements.md`.
fn is_spec_path(path: &str) -> bool {
    (path.starts_with("specs/") && path.ends_with(".md")) || path == "Authoritative-Requirements.md"
}

fn is_milestones_path(path: &str) -> bool {
    path.ends_with(".milestones.org")
}

/// Read and parse the specs and milestones of `repo` at `commit`.
pub fn read_tree(repo: &Path, commit: &str) -> Result<TreeSnapshot, String> {
    // `<mode> SP <type> SP <oid> TAB <path>`, NUL-terminated. Only blobs
    // are read, by object id: a path never reaches `cat-file`'s line-based
    // request, so no file name (with a space or a newline) can misalign it.
    let listing = git(repo, &["ls-tree", "-r", "-z", commit])?;
    let entries: Vec<(&str, &str)> = listing
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut fields = meta.split(' ');
            let (_mode, kind, oid) = (fields.next()?, fields.next()?, fields.next()?);
            (kind == "blob" && (is_spec_path(path) || is_milestones_path(path)))
                .then_some((oid, path))
        })
        .collect();
    if entries.is_empty() {
        return Ok(TreeSnapshot::default());
    }
    let oids: Vec<&str> = entries.iter().map(|(oid, _)| *oid).collect();
    let paths: Vec<&str> = entries.iter().map(|(_, path)| *path).collect();
    let blobs = cat_file_batch(repo, &oids)?;
    let mut snapshot = TreeSnapshot::default();
    for (path, content) in paths.iter().zip(blobs) {
        let Some(content) = content else { continue };
        if is_milestones_path(path) {
            snapshot.plans.push((path.to_string(), parse_plan_doc(&content)));
            for milestone in parse_milestones(&content) {
                snapshot.milestones.push((path.to_string(), milestone));
            }
        } else {
            for card in parse_cards(&content) {
                snapshot.cards.push((path.to_string(), card));
            }
        }
    }
    Ok(snapshot)
}

/// The contents of each blob, by object id, through one
/// `git cat-file --batch`. An object that is missing reads as `None`.
fn cat_file_batch(repo: &Path, oids: &[&str]) -> Result<Vec<Option<String>>, String> {
    let mut child = ah_process_output::spawn(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .map_err(|e| format!("could not run git cat-file: {e}"))?;
    let mut request = String::new();
    for oid in oids {
        request.push_str(oid);
        request.push('\n');
    }
    let mut stdin = child.stdin.take().ok_or("git cat-file has no stdin")?;
    // Written on its own thread: git answers while it reads, and a pipe
    // buffer full on both sides would otherwise deadlock.
    let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
    let output = child
        .reliable_wait_with_output()
        .map_err(|e| format!("git cat-file failed: {e}"))?;
    writer
        .join()
        .map_err(|_| "git cat-file writer panicked".to_string())?
        .map_err(|e| format!("could not write to git cat-file: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git cat-file failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    parse_batch_output(&output.stdout, oids.len())
}

/// Split `git cat-file --batch` output: per object, a header
/// `<oid> <type> <size>\n`, the content and `\n`; or `<name> missing\n`.
fn parse_batch_output(bytes: &[u8], expected: usize) -> Result<Vec<Option<String>>, String> {
    let mut out = Vec::with_capacity(expected);
    let mut pos = 0;
    while out.len() < expected {
        let end = bytes
            .get(pos..)
            .ok_or("git cat-file output ended early")?
            .iter()
            .position(|b| *b == b'\n')
            .map(|i| pos + i)
            .ok_or("git cat-file output ended early")?;
        let header = String::from_utf8_lossy(&bytes[pos..end]).into_owned();
        pos = end + 1;
        let fields: Vec<&str> = header.split(' ').collect();
        match fields.as_slice() {
            // `<oid> missing`, or any header that is not `<oid> <type> <size>`.
            [_, "missing"] => out.push(None),
            [_, kind, size] => {
                let size: usize =
                    size.parse().map_err(|_| format!("bad cat-file header `{header}`"))?;
                let content = bytes.get(pos..pos + size).ok_or("git cat-file output truncated")?;
                pos += size + 1;
                out.push((*kind == "blob").then(|| String::from_utf8_lossy(content).into_owned()));
            }
            _ => out.push(None),
        }
    }
    Ok(out)
}

/// Parsed snapshots by `(repository path, commit)`.
#[derive(Debug, Default)]
pub struct SnapshotCache {
    trees: HashMap<(PathBuf, String), TreeSnapshot>,
}

impl SnapshotCache {
    /// The snapshot of `repo` at `commit`, parsed once.
    pub fn tree(&mut self, repo: &Path, commit: &str) -> Result<TreeSnapshot, String> {
        let key = (repo.to_path_buf(), commit.to_string());
        if let Some(tree) = self.trees.get(&key) {
            return Ok(tree.clone());
        }
        let tree = read_tree(repo, commit)?;
        self.trees.insert(key, tree.clone());
        Ok(tree)
    }

    /// Forget snapshots of commits not in `keep`, so the cache does not grow
    /// with every push.
    pub fn retain(&mut self, keep: &[(PathBuf, String)]) {
        self.trees.retain(|key, _| keep.contains(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repro_json_gives_mainline_unstable_and_latest() {
        let json = r#"{
          "workspaceRoot": "/ws",
          "root": {"name": "(root)", "path": ".", "roles": [
             {"role": "mainline", "roleBranch": "dev"}, {"role": "unstable", "roleBranch": "agents"}]},
          "repos": [
            {"name": "specs", "path": "specs-repo", "roles": [
               {"role": "mainline", "roleBranch": "latest"}, {"role": "unstable", "roleBranch": "latest"}]},
            {"name": "broken", "path": "b", "roles": []}
          ]}"#;
        let repos = roles_from_repro_json(json, Path::new("/elsewhere")).unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].name, "workspace-root");
        assert_eq!(repos[0].path, PathBuf::from("/ws/."));
        assert_eq!(repos[0].unstable.as_deref(), Some("agents"));
        assert!(!repos[0].has_latest);
        assert_eq!(repos[1].mainline, "latest");
        assert_eq!(repos[1].unstable, None);
        assert!(repos[1].has_latest);
    }

    #[test]
    fn batch_output_handles_missing_and_non_blob_objects() {
        let out = b"abc blob 5\nhello\nx missing\ndef tree 3\nabc\nghi blob 0\n\n";
        let parsed = parse_batch_output(out, 4).unwrap();
        assert_eq!(
            parsed,
            vec![Some("hello".into()), None, None, Some(String::new())]
        );
        assert!(parse_batch_output(b"abc blob 50\nshort", 1).is_err());
        // Output that ends right after a blob, without its LF, is an error
        // for the next object, never a panic.
        assert!(parse_batch_output(b"abc blob 2\nhi", 2).is_err());
    }

    #[test]
    fn only_specs_and_milestones_are_read() {
        assert!(is_spec_path("specs/CLI/manager.md"));
        assert!(is_spec_path("Authoritative-Requirements.md"));
        assert!(!is_spec_path("docs/x.md"));
        assert!(!is_spec_path("specs/x.org"));
        assert!(is_milestones_path("milestones/A.milestones.org"));
    }
}
