// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reads a [`SeedSource`] from the workspace root repository
//! (`specs/Manager-Agent.md` § The seed: fixed order, append-only, and its
//! "how the journal is read").
//!
//! The journal's order is its history's, not its file names': an entry
//! pulled late from another workspace lands after the entries already in the
//! history, so a seed built here only grows as the repository does. The
//! history of `HEAD` is walked along its first parents, oldest first
//! (`git log --first-parent --diff-merges=first-parent`), and each commit
//! that changes the Manager context against its first parent yields its
//! added entries by path, then its edit to the Workspace Index, then its
//! edits to the Behavior Files in seed order. A merge is one change, its
//! first parent's tree to its own: an index edited on both sides of it
//! reaches the seed as the merged file, which walking both sides' commits
//! would not give.
//!
//! Everything committed is read as git stores it, not as the host's
//! settings would show it: blobs through `git cat-file blob` (no textconv,
//! no smudge filter, no end-of-line conversion) and diffs through the
//! plumbing commands (`diff-tree`, `diff-index`), which no `diff.*` or
//! `color.*` setting changes. The configured paths are literal
//! (`--literal-pathspecs`), never patterns.
//!
//! Uncommitted work is not append-only (a diff against the last commit
//! changes in place when its file is edited again), so it is read into
//! [`SeedSource::uncommitted`], which the event part renders after the
//! seed: new entries by path, then each edited index or Behavior File as
//! one diff against the last commit. It is what `git status` lists, ignored
//! files excepted.
//!
//! An entry is copied as it was in the commit that added it, so a later
//! edit (which the append-only rule forbids) cannot rewrite a prefix already
//! cached. An entry is a file at `<manager-journal-dir>/<YYYY>/<MM>/*.org`;
//! `standing-state.org` beside them is rewritten in place and stays out of
//! the seed, and no file under the journal directory is a Behavior File.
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
    /// The seed's scope could not classify the journal's entries.
    #[error(transparent)]
    Scope(#[from] crate::seed::SeedScopeError),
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
    let head = reader.head()?;
    let mut journal = Vec::new();
    // The content of each edited index or Behavior File before its first
    // edit in the journal: the base the seed's stable parts start from.
    let mut before_first_edit: BTreeMap<String, Option<String>> = BTreeMap::new();

    if head.is_some() {
        for commit in reader.history()? {
            let mut entries = Vec::new();
            let mut edits = Vec::new();
            for (status, path) in &commit.changes {
                if reader.is_entry(path) {
                    // Added once; a later edit or removal does not reach the
                    // seed.
                    if *status == 'A' {
                        let text = reader.blob(&commit.id, path)?;
                        entries.push(SeedFile {
                            path: path.clone(),
                            text,
                        });
                    }
                } else if let Some(kind) = reader.delta_kind(path) {
                    edits.push((kind, *status, path.clone()));
                }
            }
            entries.sort_by(|a, b| a.path.cmp(&b.path));
            journal.extend(entries.into_iter().map(JournalItem::Entry));
            reader.sort_edits(&mut edits);
            for (kind, status, path) in edits {
                if !before_first_edit.contains_key(&path) {
                    // The status says whether the file existed on either
                    // side, so a failing `cat-file` is always an error.
                    let before = match &commit.parent {
                        Some(parent) if status != 'A' => Some(reader.blob(parent, &path)?),
                        _ => None,
                    };
                    before_first_edit.insert(path.clone(), before);
                }
                let after = match status {
                    'D' => None,
                    _ => Some(reader.blob(&commit.id, &path)?),
                };
                journal.push(JournalItem::Delta(Delta {
                    kind,
                    diff: reader.commit_diff(&commit, &path)?,
                    after,
                    path,
                }));
            }
        }
    }

    let uncommitted = reader.uncommitted(head.as_deref())?;

    // The base: each file as it was before its first edit. Every file of
    // the context reaches the history as an edit (its creation, at the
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
        uncommitted,
    })
}

/// The file name of the standing state in the journal directory.
pub const STANDING_STATE: &str = "standing-state.org";

/// The standing state (`<manager-journal-dir>/standing-state.org`) as the
/// working tree holds it, `None` when there is none. It is rewritten in
/// place on every spawn and goes after the seed (part 7), so it is read
/// from the file, committed or not, and never from the history. Bytes that
/// are not UTF-8 are replaced, as in an entry, rather than stopping every
/// spawn.
pub fn read_standing_state(
    root: &Path,
    config: &ManagerContextConfig,
) -> Result<Option<String>, SeedSourceError> {
    let path = root.join(config.manager_journal_dir.trim_end_matches('/')).join(STANDING_STATE);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SeedSourceError::Io {
            path: path.display().to_string(),
            source,
        }),
    }
}

/// A commit of the first-parent history that changed the Manager context.
struct Commit {
    id: String,
    /// Its first parent; `None` for a root commit.
    parent: Option<String>,
    /// The Manager context's files it changed against its first parent,
    /// with their status letters (`A`, `M`, `D`, `T`).
    changes: Vec<(char, String)>,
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

    /// `path` relative to the journal directory, when it is under it.
    fn in_journal_dir<'p>(&self, path: &'p str) -> Option<&'p str> {
        let dir = self.config.manager_journal_dir.trim_end_matches('/');
        path.strip_prefix(dir).and_then(|rest| rest.strip_prefix('/'))
    }

    /// Whether `path` is a journal entry: `<dir>/<YYYY>/<MM>/<name>.org`.
    fn is_entry(&self, path: &str) -> bool {
        let Some(rest) = self.in_journal_dir(path) else {
            return false;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let digits = |part: &str, len: usize| {
            part.len() == len && part.bytes().all(|byte| byte.is_ascii_digit())
        };
        matches!(parts.as_slice(), [year, month, name]
            if digits(year, 4) && digits(month, 2) && name.ends_with(".org"))
    }

    /// Which stable part an edit to `path` changes, if any. Nothing under
    /// the journal directory is one, even when a behavior path covers it:
    /// the standing state there is rewritten on every spawn.
    fn delta_kind(&self, path: &str) -> Option<DeltaKind> {
        if self.in_journal_dir(path).is_some() {
            None
        } else if path == self.config.workspace_index_path {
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
    fn sort_edits<T>(&self, edits: &mut [(DeltaKind, T, String)]) {
        let paths = &self.config.manager_behavior_paths;
        edits.sort_by_cached_key(|(kind, _, path)| {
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

    /// The first-parent history's commits that change the Manager context
    /// against their first parent, oldest first, in one `git log`.
    fn history(&self) -> Result<Vec<Commit>, SeedSourceError> {
        // Each commit is `\x01<id> <parents>\0` then `<status>\0<path>\0`
        // pairs; `-z` keeps paths verbatim.
        let mut args = vec![
            "log",
            "--reverse",
            "--first-parent",
            "--diff-merges=first-parent",
            "--no-renames",
            "--name-status",
            "-z",
            "--format=%x01%H %P",
            "HEAD",
            "--",
        ];
        args.extend(self.pathspecs());
        let out = self.git(&args)?;
        let mut commits = Vec::new();
        for record in out.split('\x01').filter(|record| !record.is_empty()) {
            let mut fields = record
                .split('\0')
                .map(|field| field.trim_start_matches('\n'))
                .filter(|field| !field.is_empty());
            let Some(header) = fields.next() else {
                continue;
            };
            let mut ids = header.split_whitespace();
            let Some(id) = ids.next() else {
                continue;
            };
            let fields: Vec<&str> = fields.collect();
            let changes = fields
                .chunks(2)
                .filter_map(|pair| match pair {
                    [status, path] => Some((status.chars().next()?, (*path).to_string())),
                    _ => None,
                })
                .collect();
            commits.push(Commit {
                id: id.to_string(),
                parent: ids.next().map(str::to_string),
                changes,
            });
        }
        Ok(commits)
    }

    /// The diff of `path` that `commit` made against its first parent.
    fn commit_diff(&self, commit: &Commit, path: &str) -> Result<String, SeedSourceError> {
        let mut args = vec!["diff-tree", "-p", "--no-renames", "--full-index"];
        match &commit.parent {
            Some(parent) => args.push(parent),
            None => args.push("--root"),
        }
        args.extend([commit.id.as_str(), "--", path]);
        self.git(&args)
    }

    /// `path` as `commit` stores it, which the caller knows exists.
    fn blob(&self, commit: &str, path: &str) -> Result<String, SeedSourceError> {
        self.git(&["cat-file", "blob", &format!("{commit}:{path}")])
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
        // `--no-index` is porcelain, so the settings that change its output
        // are switched off. It exits 1 both when the files differ, as they
        // do, and on some errors (a file it cannot open); a new file's diff
        // always has its header, so an empty one is the error.
        let args = [
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "diff",
            "--no-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--full-index",
            "--",
            "/dev/null",
            path,
        ];
        let (code, stdout, stderr) = self.run(&args)?;
        match code {
            Some(0 | 1) if !stdout.is_empty() => Ok(stdout),
            _ => Err(self.failed(&args, stderr)),
        }
    }

    /// The working tree's uncommitted work: new entries by path, then the
    /// edits to the index and the Behavior Files in seed order, each one
    /// diff against `head`.
    fn uncommitted(&self, head: Option<&str>) -> Result<Vec<JournalItem>, SeedSourceError> {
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
            // Untracked, or added to the index: no commit has it.
            let new = head.is_none() || status.starts_with("??") || status.starts_with('A');
            if self.is_entry(&path) {
                // A committed entry's edit is ignored.
                if new {
                    entries.push(path);
                }
            } else if let Some(kind) = self.delta_kind(&path) {
                edits.push((kind, new, path));
            }
        }
        entries.sort();
        self.sort_edits(&mut edits);

        let mut items = Vec::new();
        for path in entries {
            // Listed, then removed before it could be read: not there.
            if let Some(text) = self.read(&path)? {
                items.push(JournalItem::Entry(SeedFile { path, text }));
            }
        }
        for (kind, new, path) in edits {
            let after = self.read(&path)?;
            let diff = match (head, new) {
                (Some(head), false) => self.git(&[
                    "diff-index",
                    "-p",
                    "--no-renames",
                    "--full-index",
                    head,
                    "--",
                    &path,
                ])?,
                // A new file staged, then deleted from the working tree,
                // was never there as far as the seed is concerned.
                _ if after.is_none() => continue,
                _ => self.diff_new_file(&path)?,
            };
            if diff.is_empty() {
                // Staged and unstaged edits that cancel out.
                continue;
            }
            items.push(JournalItem::Delta(Delta {
                kind,
                path,
                diff,
                after,
            }));
        }
        Ok(items)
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
            // `--no-optional-locks`: `git status` would otherwise refresh
            // the index under its lock, and a Manager session committing
            // to the same repository meanwhile would fail on it
            // (https://git-scm.com/docs/git#Documentation/git.txt---no-optional-locks).
            .args([
                "--literal-pathspecs",
                "--no-optional-locks",
                "-c",
                "core.quotepath=off",
            ])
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
