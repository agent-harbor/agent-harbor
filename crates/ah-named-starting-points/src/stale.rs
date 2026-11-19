// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detecting a stale prepared starting point
//! (`specs/Named-Starting-Points.md` § "Definition" → "Staleness").
//!
//! A prepared starting point records a [`PreparationStamp`]: the definition's
//! content digest, the materializer and its version, the commit and path of
//! every closure repository, and the commit of every tracked ref. A current
//! resolution whose stamp differs is **stale**, and [`Freshness::Stale`] names
//! what changed. The workspace source's own commit is deliberately not in the
//! stamp: a commit that touches only files outside the selected repositories
//! does not make a starting point stale. Stale is what triggers preparation
//! (NSP3).
//!
//! The stamps are kept by a [`StampStore`], one JSON file per workspace and
//! name, written atomically (a temporary file renamed over the record).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::workspace_starting_point::DescriptorRepository;
use serde::{Deserialize, Serialize};

use crate::definition::valid_id;
use crate::resolve::NamedStartingPointResolution;

/// What a preparation was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparationStamp {
    /// The definition's content digest.
    pub definition_digest: String,
    /// `<materializer id>@<version>`.
    pub materializer: String,
    /// Commit and path of every closure repository.
    pub commit_map: BTreeMap<String, DescriptorRepository>,
    /// `<repository>:<branch>` → commit of every tracked ref; a branch the
    /// remote lacks maps to `None`.
    pub tracked_heads: BTreeMap<String, Option<String>>,
}

/// One kind of change between two stamps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum StaleReason {
    /// The definition's content changed.
    Definition,
    /// Another materializer or version.
    Materializer {
        /// Recorded.
        was: String,
        /// Now.
        now: String,
    },
    /// Repositories whose commit or path changed, or that entered or left
    /// the closure.
    Repositories {
        /// Their ids.
        repositories: Vec<String>,
    },
    /// Tracked refs that moved, appeared or disappeared.
    TrackedRefs {
        /// `<repository>:<branch>`.
        refs: Vec<String>,
    },
}

/// Whether a prepared starting point is current.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Freshness {
    /// Nothing was prepared yet.
    Unprepared,
    /// The recorded preparation matches.
    Current,
    /// It does not; preparation is due.
    Stale {
        /// What changed.
        reasons: Vec<StaleReason>,
    },
}

impl PreparationStamp {
    /// The stamp of `resolution` with the tracked refs' heads `heads`
    /// (`<repository>:<branch>` → commit).
    pub fn of(
        resolution: &NamedStartingPointResolution,
        heads: BTreeMap<String, Option<String>>,
    ) -> Self {
        let materializer = &resolution.descriptor.inputs.materializer;
        Self {
            definition_digest: resolution.definition_digest.clone(),
            materializer: format!("{}@{}", materializer.id, materializer.version),
            commit_map: resolution.descriptor.inputs.commit_map.clone(),
            tracked_heads: heads,
        }
    }

    /// How `self` (the current stamp) differs from `recorded`.
    pub fn compare(&self, recorded: &PreparationStamp) -> Freshness {
        let mut reasons = Vec::new();
        if self.definition_digest != recorded.definition_digest {
            reasons.push(StaleReason::Definition);
        }
        if self.materializer != recorded.materializer {
            reasons.push(StaleReason::Materializer {
                was: recorded.materializer.clone(),
                now: self.materializer.clone(),
            });
        }
        let repositories = changed_keys(&self.commit_map, &recorded.commit_map);
        if !repositories.is_empty() {
            reasons.push(StaleReason::Repositories { repositories });
        }
        let refs = changed_keys(&self.tracked_heads, &recorded.tracked_heads);
        if !refs.is_empty() {
            reasons.push(StaleReason::TrackedRefs { refs });
        }
        if reasons.is_empty() {
            Freshness::Current
        } else {
            Freshness::Stale { reasons }
        }
    }
}

fn changed_keys<V: PartialEq>(a: &BTreeMap<String, V>, b: &BTreeMap<String, V>) -> Vec<String> {
    let mut keys: Vec<String> = a
        .iter()
        .filter(|(key, value)| b.get(*key) != Some(*value))
        .map(|(key, _)| key.clone())
        .chain(b.keys().filter(|key| !a.contains_key(*key)).cloned())
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Reads the head commit of tracked branches.
pub trait TrackedRefHeads {
    /// The commit `branch` of repository `repository` (whose URL is `url`)
    /// points at, `None` when the remote has no such branch. An error names
    /// the repository id and never carries the URL's user information.
    fn head(&self, repository: &str, url: &str, branch: &str) -> Result<Option<String>, String>;
}

/// How long [`GitLsRemote`] waits for one `git ls-remote` by default.
pub const DEFAULT_LS_REMOTE_DEADLINE: Duration = Duration::from_secs(30);

/// [`TrackedRefHeads`] through `git ls-remote` (no clone, no write), for a
/// caller with a checkout's network access (the CLI, the local executor's
/// maintenance loop). A server reads the workspace feed's records instead
/// ([`RecordedRefHeads`]) and never runs Git against a tenant URL here
/// (`specs/Named-Starting-Points.md` § "Staleness").
///
/// Bounded and credential-safe (`issues/2026-11-17-the-tracked-ref-head-reader-
/// has-no-time-bound-and-puts-the-repository-url-in-its-errors.org`): Git
/// runs with no terminal prompt and no askpass helper, and is killed when it
/// has not finished within [`GitLsRemote::deadline`]; every error names the
/// repository id and branch, never the URL, and Git's own diagnostics are
/// passed on only with any `scheme://user:password@` user information
/// removed.
#[derive(Clone, Debug)]
pub struct GitLsRemote {
    /// The longest one read may take.
    pub deadline: Duration,
}

impl Default for GitLsRemote {
    fn default() -> Self {
        Self {
            deadline: DEFAULT_LS_REMOTE_DEADLINE,
        }
    }
}

impl TrackedRefHeads for GitLsRemote {
    fn head(&self, repository: &str, url: &str, branch: &str) -> Result<Option<String>, String> {
        if url.starts_with('-') {
            return Err(format!(
                "tracked ref {repository}:{branch}: the repository URL is refused (it starts \
                 with '-')"
            ));
        }
        // https://git-scm.com/docs/git-ls-remote: `<refs>` are patterns
        // matched against the full ref name, so the full name is passed.
        let reference = format!("refs/heads/{branch}");
        let mut command = Command::new("git");
        command
            .args(["ls-remote", "--", url, &reference])
            .env("GIT_TERMINAL_PROMPT", "0")
            // No credential dialog either (https://git-scm.com/docs/gitcredentials).
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_bounded(&mut command, self.deadline).map_err(|failure| match failure {
            Bounded::TimedOut => format!(
                "tracked ref {repository}:{branch}: git ls-remote did not answer within {}s and \
                 was stopped",
                self.deadline.as_secs_f64()
            ),
            Bounded::Io(error) => {
                format!("tracked ref {repository}:{branch}: cannot run git ls-remote: {error}")
            }
        })?;
        if !output.status.success() {
            return Err(format!(
                "tracked ref {repository}:{branch}: git ls-remote failed ({}): {}",
                output.status,
                redact_user_information(String::from_utf8_lossy(&output.stderr).trim())
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, name)| *name == reference)
            .map(|(commit, _)| commit.to_string()))
    }
}

/// [`TrackedRefHeads`] from heads someone else recorded: on a server, the
/// workspace feed's commit sweep (`workspace_feed_refs`: repository, branch,
/// commit), so the server runs no Git against a tenant URL to decide
/// staleness. A head that was not recorded is reported as an error naming the
/// ref, never guessed.
#[derive(Clone, Debug, Default)]
pub struct RecordedRefHeads {
    /// `(repository, branch)` → commit; `None` records a deleted branch.
    pub heads: BTreeMap<(String, String), Option<String>>,
}

impl TrackedRefHeads for RecordedRefHeads {
    fn head(&self, repository: &str, _url: &str, branch: &str) -> Result<Option<String>, String> {
        self.heads
            .get(&(repository.to_string(), branch.to_string()))
            .cloned()
            .ok_or_else(|| format!("tracked ref {repository}:{branch} has no recorded head"))
    }
}

/// Why a bounded run produced no output.
enum Bounded {
    TimedOut,
    Io(std::io::Error),
}

/// Run `command` (stdout and stderr piped) to completion, or kill it after
/// `deadline`. Both pipes are drained on their own threads, so a child that
/// writes more than a pipe holds cannot stall the wait.
///
/// On Unix the command runs in a process group of its own and the deadline
/// kills the whole group: Git hands a remote to a helper process
/// (`git-remote-http`, `ssh`) that inherits the pipes, so killing `git`
/// alone would leave the helper holding them, stalled, and the drain threads
/// waiting on it.
fn run_bounded(command: &mut Command, deadline: Duration) -> Result<Output, Bounded> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = ah_process_output::spawn(command).map_err(Bounded::Io)?;
    let kill = |child: &mut std::process::Child| {
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(child.id()) {
            // The group id is the child's pid (`process_group(0)`); the
            // group holds only what this command started.
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let stderr = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= deadline => {
                // Every process of the group is ours; once they are dead the
                // pipes close and the drain threads end.
                kill(&mut child);
                let _ = stdout.join();
                let _ = stderr.join();
                return Err(Bounded::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                kill(&mut child);
                return Err(Bounded::Io(error));
            }
        }
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// `text` with the user information of every `scheme://user[:password]@`
/// URL replaced by `***`, so a token embedded in a remote URL never reaches
/// an error, log line or diagnostic.
pub fn redact_user_information(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        // The authority ends at the first '/', whitespace or quote; user
        // information is everything before its last '@'.
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("***");
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// The heads of `resolution`'s tracked refs, read with `heads`.
pub fn tracked_heads(
    resolution: &NamedStartingPointResolution,
    heads: &dyn TrackedRefHeads,
) -> Result<BTreeMap<String, Option<String>>, String> {
    let mut out = BTreeMap::new();
    for (repository, branches) in &resolution.tracked_refs {
        let url = resolution
            .repository_urls
            .get(repository)
            .ok_or_else(|| format!("tracked repository {repository} has no URL in the plan"))?;
        for branch in branches {
            out.insert(
                format!("{repository}:{branch}"),
                heads.head(repository, url, branch)?,
            );
        }
    }
    Ok(out)
}

/// Durable preparation stamps: `<dir>/<workspace>/<name>.json`.
#[derive(Clone, Debug)]
pub struct StampStore {
    dir: PathBuf,
}

impl StampStore {
    /// A store under `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, workspace: &str, name: &str) -> Result<PathBuf, String> {
        // Both are checked identities, so neither can name a path outside
        // the store.
        if !crate::definition::valid_workspace_id(workspace) || !valid_id(name) {
            return Err(format!("invalid stamp key {workspace}/{name}"));
        }
        Ok(self.dir.join(workspace).join(format!("{name}.json")))
    }

    /// Record the stamp of a finished preparation.
    pub fn record(
        &self,
        workspace: &str,
        name: &str,
        stamp: &PreparationStamp,
    ) -> Result<(), String> {
        let path = self.path(workspace, name)?;
        let parent = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        let text = serde_json::to_vec_pretty(stamp).map_err(|e| e.to_string())?;
        let temporary = parent.join(format!(".{name}.json.{}", std::process::id()));
        std::fs::write(&temporary, text)
            .map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
        std::fs::rename(&temporary, &path)
            .map_err(|e| format!("cannot publish {}: {e}", path.display()))
    }

    /// The recorded stamp, if any.
    pub fn load(&self, workspace: &str, name: &str) -> Result<Option<PreparationStamp>, String> {
        let path = self.path(workspace, name)?;
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        }
    }

    /// The freshness of `current` against the recorded stamp.
    pub fn freshness(
        &self,
        workspace: &str,
        name: &str,
        current: &PreparationStamp,
    ) -> Result<Freshness, String> {
        Ok(match self.load(workspace, name)? {
            None => Freshness::Unprepared,
            Some(recorded) => current.compare(&recorded),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(commit: &str, head: &str) -> PreparationStamp {
        PreparationStamp {
            definition_digest: "sha256:d".into(),
            materializer: "plain-git@1".into(),
            commit_map: BTreeMap::from([(
                "app".to_string(),
                DescriptorRepository {
                    commit: commit.into(),
                    path: "app".into(),
                },
            )]),
            tracked_heads: BTreeMap::from([("app:main".to_string(), Some(head.to_string()))]),
        }
    }

    #[test]
    fn compare_names_what_changed() {
        assert_eq!(
            stamp("c1", "h1").compare(&stamp("c1", "h1")),
            Freshness::Current
        );
        assert_eq!(
            stamp("c2", "h1").compare(&stamp("c1", "h1")),
            Freshness::Stale {
                reasons: vec![StaleReason::Repositories {
                    repositories: vec!["app".into()]
                }]
            }
        );
        assert_eq!(
            stamp("c1", "h2").compare(&stamp("c1", "h1")),
            Freshness::Stale {
                reasons: vec![StaleReason::TrackedRefs {
                    refs: vec!["app:main".into()]
                }]
            }
        );
    }

    #[test]
    fn redaction_removes_user_information_only() {
        assert_eq!(
            redact_user_information(
                "fatal: unable to access 'https://bot:s3cret@git.example/x.git/': refused"
            ),
            "fatal: unable to access 'https://***@git.example/x.git/': refused"
        );
        assert_eq!(
            redact_user_information("ssh://git@host:22/r and https://host/r"),
            "ssh://***@host:22/r and https://host/r"
        );
        assert_eq!(redact_user_information("no url here"), "no url here");
    }

    /// Real Git against a real socket that accepts the connection and never
    /// answers: the read is stopped at the deadline, and neither the
    /// timeout nor the refusal of a closed port carries the URL's token.
    /// No mocks.
    #[test]
    fn ls_remote_is_bounded_and_never_reports_the_token() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let reader = GitLsRemote {
            deadline: Duration::from_millis(1500),
        };
        let started = Instant::now();
        let error = reader
            .head(
                "app",
                &format!("http://bot:s3cret@127.0.0.1:{port}/app.git"),
                "main",
            )
            .expect_err("a stalled remote cannot answer");
        let elapsed = started.elapsed();
        assert!(error.contains("app:main"), "{error}");
        assert!(error.contains("did not answer"), "{error}");
        assert!(
            !error.contains("s3cret") && !error.contains("bot:"),
            "{error}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "stopped at the deadline, not when Git gave up: {elapsed:?}"
        );
        drop(listener);

        // A closed port: Git fails at once, and its message is redacted.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let error = GitLsRemote::default()
            .head(
                "lib",
                &format!("http://bot:s3cret@127.0.0.1:{port}/lib.git"),
                "main",
            )
            .expect_err("nothing listens");
        assert!(error.contains("lib:main"), "{error}");
        assert!(!error.contains("s3cret"), "{error}");
    }

    #[test]
    fn recorded_heads_answer_only_what_was_recorded() {
        let heads = RecordedRefHeads {
            heads: BTreeMap::from([
                (
                    ("app".to_string(), "main".to_string()),
                    Some("c1".to_string()),
                ),
                (("app".to_string(), "gone".to_string()), None),
            ]),
        };
        assert_eq!(
            heads.head("app", "unused", "main"),
            Ok(Some("c1".to_string()))
        );
        assert_eq!(heads.head("app", "unused", "gone"), Ok(None));
        assert!(heads.head("lib", "unused", "main").is_err());
    }

    #[test]
    fn store_round_trips_and_refuses_bad_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = StampStore::new(dir.path());
        let ws = "ws_01JC0000000000000000000000";
        assert_eq!(
            store.freshness(ws, "web", &stamp("c1", "h1")).expect("fresh"),
            Freshness::Unprepared
        );
        store.record(ws, "web", &stamp("c1", "h1")).expect("record");
        assert_eq!(
            store.freshness(ws, "web", &stamp("c1", "h1")).expect("fresh"),
            Freshness::Current
        );
        assert!(store.record("../x", "web", &stamp("c1", "h1")).is_err());
        assert!(store.record(ws, "../web", &stamp("c1", "h1")).is_err());
    }
}
