// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reads a [`SeedSource`] from the workspace root repository
//! (`specs/Manager-Agent.md` § The seed: fixed order, append-only).
//!
//! The journal's order is its history's, not its file names': an entry
//! pulled late from another workspace lands after the entries already in the
//! history, so a seed built here only grows as the repository does. The
//! commits that touch the Manager context are walked oldest first
//! (`git rev-list --reverse --topo-order`, the same order on every host
//! that shares the history). Each yields its added entries by path, then its
//! edit to the Workspace Index, then its edits to the Behavior Files in seed
//! order. Uncommitted work follows: new entries by path, then the working
//! tree's edits to the index and the Behavior Files.
//!
//! The context is what git sees: the tracked files and the uncommitted work
//! `git status` lists, ignored files excepted.
//!
//! An entry is copied as it was in the commit that added it, so a later edit
//! (which the append-only rule forbids) cannot rewrite a prefix already
//! cached. An entry is a file at `<manager-journal-dir>/<YYYY>/<MM>/*.org`;
//! `standing-state.org` beside them is rewritten in place and stays out of
//! the seed.
//!
//! This runs `git` and reads files synchronously; an async caller runs it
//! on a blocking thread.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use ah_config_types::manager::ManagerContextConfig;
use ah_process_output::ReliableOutput;

use crate::seed::{Delta, DeltaKind, JournalItem, SeedFile, SeedSource, behavior_rank};

/// Why the Manager context could not be read.
#[derive(Debug, thiserror::Error)]
pub enum SeedSourceError {
    /// A `git` command failed.
    #[error("`git {args}` failed in {root}: {stderr}")]
    Git {
        /// The workspace root it ran in.
        root: String,
        /// Its arguments.
        args: String,
        /// What it printed on stderr.
        stderr: String,
    },
    /// A file of the Manager context could not be read.
    #[error("could not read {path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// The error.
        source: std::io::Error,
    },
}

/// Reads the Manager context of the workspace root repository at `root`,
/// configured by `config`, into a [`SeedSource`] with `role_prompt` as the
/// shared role prompt.
pub fn read_seed_source(
    root: &Path,
    config: &ManagerContextConfig,
    role_prompt: String,
) -> Result<SeedSource, SeedSourceError> {
    let reader = Reader { root, config };
    let mut journal = Vec::new();
    // The content of each edited index or Behavior File before its first
    // edit in the journal: the base the seed's stable parts start from.
    let mut before_first_edit: BTreeMap<String, Option<String>> = BTreeMap::new();

    for commit in reader.history()? {
        let mut entries = Vec::new();
        let mut edits = Vec::new();
        for (status, path) in reader.changes(&commit)? {
            if reader.is_entry(&path) {
                // Added once; a later edit or removal does not reach the seed.
                if status == 'A' {
                    let text = reader.show(&commit, &path)?.unwrap_or_default();
                    entries.push(SeedFile { path, text });
                }
            } else if let Some(kind) = reader.delta_kind(&path) {
                edits.push((kind, path));
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        journal.extend(entries.into_iter().map(JournalItem::Entry));
        reader.sort_edits(&mut edits);
        for (kind, path) in edits {
            if !before_first_edit.contains_key(&path) {
                let before = match reader.parent(&commit)? {
                    Some(parent) => reader.show(&parent, &path)?,
                    None => None,
                };
                before_first_edit.insert(path.clone(), before);
            }
            journal.push(JournalItem::Delta(Delta {
                kind,
                diff: reader.git(&[
                    "diff-tree",
                    "-p",
                    "--root",
                    "--no-commit-id",
                    "--no-renames",
                    &commit,
                    "--",
                    &path,
                ])?,
                after: reader.show(&commit, &path)?,
                path,
            }));
        }
    }

    let (new_entries, edits) = reader.uncommitted()?;
    for path in new_entries {
        let text = reader.read(&path)?.unwrap_or_default();
        journal.push(JournalItem::Entry(SeedFile { path, text }));
    }
    for (kind, path) in edits {
        if !before_first_edit.contains_key(&path) {
            let before = match reader.head()? {
                Some(head) => reader.show(&head, &path)?,
                None => None,
            };
            before_first_edit.insert(path.clone(), before);
        }
        let after = reader.read(&path)?;
        // Against the last commit; a file no commit has yet is new.
        let diff = match reader.head()? {
            Some(head) if reader.show(&head, &path)?.is_some() => {
                reader.git(&["diff", "--no-renames", &head, "--", &path])?
            }
            _ => reader.diff_new_file(&path)?,
        };
        journal.push(JournalItem::Delta(Delta {
            kind,
            path,
            diff,
            after,
        }));
    }

    // The base: each file as it was before its first edit. Every file of
    // the context reaches the journal as an edit (its creation, at the
    // latest), so nothing else is in it.
    let base_index = before_first_edit.remove(&config.workspace_index_path).flatten();
    let base_behavior = before_first_edit
        .into_iter()
        .filter_map(|(path, before)| before.map(|text| SeedFile { path, text }))
        .collect();

    Ok(SeedSource {
        role_prompt,
        behavior_paths: config.manager_behavior_paths.clone(),
        workspace_index_path: config.workspace_index_path.clone(),
        base_index,
        base_behavior,
        journal,
    })
}

struct Reader<'a> {
    root: &'a Path,
    config: &'a ManagerContextConfig,
}

impl Reader<'_> {
    /// Every path of the Manager context, for `git`'s pathspecs.
    fn pathspecs(&self) -> Vec<&str> {
        let mut paths = vec![
            self.config.manager_journal_dir.as_str(),
            self.config.workspace_index_path.as_str(),
        ];
        paths.extend(self.config.manager_behavior_paths.iter().map(String::as_str));
        paths
    }

    /// Whether `path` is a journal entry: `<dir>/<YYYY>/<MM>/<name>.org`.
    fn is_entry(&self, path: &str) -> bool {
        let dir = self.config.manager_journal_dir.trim_end_matches('/');
        let Some(rest) = path.strip_prefix(dir).and_then(|rest| rest.strip_prefix('/')) else {
            return false;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let digits = |part: &str, len: usize| {
            part.len() == len && part.bytes().all(|byte| byte.is_ascii_digit())
        };
        matches!(parts.as_slice(), [year, month, name]
            if digits(year, 4) && digits(month, 2) && name.ends_with(".org"))
    }

    /// Which stable part an edit to `path` changes, if any.
    fn delta_kind(&self, path: &str) -> Option<DeltaKind> {
        if path == self.config.workspace_index_path {
            Some(DeltaKind::WorkspaceIndex)
        } else if behavior_rank(&self.config.manager_behavior_paths, path)
            < self.config.manager_behavior_paths.len()
        {
            Some(DeltaKind::Behavior)
        } else {
            None
        }
    }

    /// One commit's edits in seed order: the index's, then the Behavior
    /// Files' by `manager-behavior-paths` and path.
    fn sort_edits(&self, edits: &mut [(DeltaKind, String)]) {
        let paths = &self.config.manager_behavior_paths;
        edits.sort_by_cached_key(|(kind, path)| {
            (
                *kind != DeltaKind::WorkspaceIndex,
                behavior_rank(paths, path),
                path.clone(),
            )
        });
    }

    fn head(&self) -> Result<Option<String>, SeedSourceError> {
        let head = self.git_allow(&["rev-parse", "--verify", "-q", "HEAD"], &[1])?;
        Ok(head.map(|head| head.trim().to_string()))
    }

    /// The commits that touch the Manager context, oldest first.
    fn history(&self) -> Result<Vec<String>, SeedSourceError> {
        if self.head()?.is_none() {
            return Ok(Vec::new());
        }
        let mut args = vec!["rev-list", "--reverse", "--topo-order", "HEAD", "--"];
        args.extend(self.pathspecs());
        Ok(self.git(&args)?.lines().map(str::to_string).collect())
    }

    /// The Manager context's files `commit` changed, with their status
    /// letters (`A`, `M`, `D`, `T`).
    fn changes(&self, commit: &str) -> Result<Vec<(char, String)>, SeedSourceError> {
        let mut args = vec![
            "diff-tree",
            "-r",
            "-z",
            "--root",
            "--no-commit-id",
            "--no-renames",
            "--name-status",
            commit,
            "--",
        ];
        args.extend(self.pathspecs());
        let out = self.git(&args)?;
        let fields: Vec<&str> = out.split('\0').filter(|field| !field.is_empty()).collect();
        Ok(fields
            .chunks(2)
            .filter_map(|pair| match pair {
                [status, path] => Some((status.chars().next()?, (*path).to_string())),
                _ => None,
            })
            .collect())
    }

    fn parent(&self, commit: &str) -> Result<Option<String>, SeedSourceError> {
        let parent = format!("{commit}^");
        let found = self.git_allow(&["rev-parse", "--verify", "-q", &parent], &[1])?;
        Ok(found.map(|parent| parent.trim().to_string()))
    }

    /// `path` as of `commit`, `None` when it did not exist there.
    fn show(&self, commit: &str, path: &str) -> Result<Option<String>, SeedSourceError> {
        let object = format!("{commit}:{path}");
        if self.git_allow(&["cat-file", "-e", &object], &[1, 128])?.is_none() {
            return Ok(None);
        }
        self.git(&["show", &object]).map(Some)
    }

    /// `path` in the working tree, `None` when it does not exist.
    fn read(&self, path: &str) -> Result<Option<String>, SeedSourceError> {
        match std::fs::read(self.root.join(path)) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(SeedSourceError::Io {
                path: path.to_string(),
                source,
            }),
        }
    }

    /// The diff that creates `path`, which no commit has yet.
    fn diff_new_file(&self, path: &str) -> Result<String, SeedSourceError> {
        // `git diff --no-index` exits 1 when the files differ, as they do.
        let args = ["diff", "--no-index", "--", "/dev/null", path];
        let (code, stdout, stderr) = self.run(&args)?;
        match code {
            Some(0 | 1) => Ok(stdout),
            _ => Err(self.failed(&args, stderr)),
        }
    }

    /// The working tree's new entries by path, and its edits to the index
    /// and the Behavior Files in seed order.
    #[allow(clippy::type_complexity)]
    fn uncommitted(&self) -> Result<(Vec<String>, Vec<(DeltaKind, String)>), SeedSourceError> {
        let mut args = vec![
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
        ];
        args.extend(self.pathspecs());
        let out = self.git(&args)?;
        let mut entries = Vec::new();
        let mut edits = Vec::new();
        for record in out.split('\0').filter(|record| record.len() > 3) {
            let (status, path) = record.split_at(3);
            let path = path.to_string();
            if self.is_entry(&path) {
                // New, not yet committed; a committed entry's edit is ignored.
                if status.starts_with("??") || status.starts_with('A') {
                    entries.push(path);
                }
            } else if let Some(kind) = self.delta_kind(&path) {
                edits.push((kind, path));
            }
        }
        entries.sort();
        self.sort_edits(&mut edits);
        Ok((entries, edits))
    }

    fn git(&self, args: &[&str]) -> Result<String, SeedSourceError> {
        Ok(self.git_allow(args, &[])?.unwrap_or_default())
    }

    /// Runs `git`, returning `None` when it exits with one of `quiet`
    /// (which those commands use to answer "no") and its stdout otherwise.
    fn git_allow(&self, args: &[&str], quiet: &[i32]) -> Result<Option<String>, SeedSourceError> {
        let (code, stdout, stderr) = self.run(args)?;
        match code {
            Some(0) => Ok(Some(stdout)),
            Some(code) if quiet.contains(&code) => Ok(None),
            _ => Err(self.failed(args, stderr)),
        }
    }

    /// Runs `git` in the root; its exit code, stdout and stderr. A failure
    /// to start it is an error; a failing exit is the caller's to judge.
    fn run(&self, args: &[&str]) -> Result<(Option<i32>, String, String), SeedSourceError> {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.root)
            .args(["-c", "core.quotepath=off"])
            .args(args)
            .reliable_output()
            .map_err(|error| self.failed(args, error.to_string()))?;
        Ok((
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }

    fn failed(&self, args: &[&str], stderr: String) -> SeedSourceError {
        SeedSourceError::Git {
            root: self.root.display().to_string(),
            args: args.join(" "),
            stderr,
        }
    }
}
