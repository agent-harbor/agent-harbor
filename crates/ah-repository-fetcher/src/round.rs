// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **A round**: one probe, and when needed one fetch, of one remote
//! (`specs/Repository-State-Fetcher.md` § "A round").
//!
//! 1. **Probe**: `git ls-remote --symref -- <url> HEAD 'refs/heads/*'` (one
//!    round trip) answers every branch tip and the default branch
//!    (`ref: refs/heads/<b>\tHEAD`;
//!    <https://git-scm.com/docs/git-ls-remote#Documentation/git-ls-remote.txt---symref>).
//!    The URLs of the remote are tried in order — the one that last
//!    succeeded, then the others — and the first that answers is used.
//! 2. **Fetch**, only when the probe's tips differ from the mirror's
//!    `<N>/heads/*` (which includes the first round, when the mirror has
//!    none): what the mirror holds is what a fetch would have to change.
//! 3. **Read back** the tips from the mirror (what was fetched, not what the
//!    probe advertised), and the default branch from the probe; a remote
//!    that advertises no `HEAD` symref has no default branch.
//!
//! The model is committed by the caller ([`crate::RepositoryFetcher`]) in one
//! transaction. Every local read of the mirror runs with
//! `GIT_NO_LAZY_FETCH=1`, so reading a blob-less mirror never reaches the
//! network behind the round's back
//! (<https://git-scm.com/docs/git#Documentation/git.txt-GITNOLAZYFETCH>).

use std::collections::BTreeMap;
use std::path::Path;

use ah_local_db::RemoteState;

use crate::git::{GitFailure, GitFailureKind, GitRunner};

/// What a probe advertised.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    /// The default branch (`HEAD`'s symref target, without `refs/heads/`).
    pub default_branch: Option<String>,
    /// Every branch's tip.
    pub tips: BTreeMap<String, String>,
}

/// Parse `git ls-remote --symref` output.
pub fn parse_probe(output: &str) -> Probe {
    let mut probe = Probe::default();
    for line in output.lines() {
        let Some((left, reference)) = line.split_once('\t') else {
            continue;
        };
        if let Some(target) = left.strip_prefix("ref: ") {
            if reference == "HEAD" {
                probe.default_branch = target
                    .strip_prefix("refs/heads/")
                    .map(str::to_string)
                    .filter(|b| !b.is_empty());
            }
            continue;
        }
        if let Some(branch) = reference.strip_prefix("refs/heads/") {
            if !branch.is_empty() && is_object_id(left) {
                probe.tips.insert(branch.to_string(), left.to_string());
            }
        }
    }
    probe
}

/// Whether `value` is a lowercase hex object id (SHA-1 or SHA-256).
fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The tips under `prefix` (`<N>/heads/`) in `mirror`, by branch.
pub fn mirror_tips(
    git: &GitRunner,
    mirror: &Path,
    prefix: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    let listed = git.text(
        Some(mirror),
        &["for-each-ref", "--format=%(objectname) %(refname)", prefix],
    )?;
    Ok(listed
        .lines()
        .filter_map(|line| {
            let (tip, reference) = line.split_once(' ')?;
            Some((reference.strip_prefix(prefix)?.to_string(), tip.to_string()))
        })
        .collect())
}

/// Classify a failed probe or fetch by Git's reason
/// (§ "Credentials": authentication failures are `auth_required`).
pub fn classify(error: &anyhow::Error) -> RemoteState {
    if let Some(failure) = error.downcast_ref::<GitFailure>() {
        if failure.kind == GitFailureKind::TimedOut {
            return RemoteState::TimedOut;
        }
    }
    classify_reason(&format!("{error:#}"))
}

/// Classify Git's stderr.
pub fn classify_reason(reason: &str) -> RemoteState {
    let reason = reason.to_ascii_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| reason.contains(needle));
    if any(&[
        "could not read username",
        "could not read password",
        "authentication failed",
        "permission denied (publickey",
        "permission denied, please try again",
        "permission denied (password",
        "returned error: 401",
        "returned error: 403",
        "terminal prompts disabled",
        "host key verification failed",
        "invalid username or password",
        "no ssh agent",
    ]) {
        RemoteState::AuthRequired
    } else if any(&[
        "repository not found",
        "does not appear to be a git repository",
        "returned error: 404",
        "no such repository",
        "could not be found",
    ]) {
        RemoteState::NotFound
    } else if any(&[
        "could not resolve host",
        "could not resolve hostname",
        "connection refused",
        "network is unreachable",
        "no route to host",
        "connection timed out",
        "failed to connect",
        "connection reset",
        "unable to connect",
        "temporary failure in name resolution",
    ]) {
        RemoteState::Unreachable
    } else {
        RemoteState::Error
    }
}

/// The reason an SSH remote's authentication failure is reported with when
/// the daemon has no usable SSH agent (§ "Credentials", "The daemon's SSH
/// agent"), or `None` when its agent answers. `auth_sock` is the
/// `SSH_AUTH_SOCK` the daemon was started with.
pub fn missing_agent_reason(auth_sock: Option<&std::ffi::OsStr>) -> Option<String> {
    let restart = "SSH remotes that need the agent stay auth_required until the daemon is \
                   restarted from an environment with an SSH agent";
    let Some(socket) = auth_sock.filter(|socket| !socket.is_empty()) else {
        return Some(format!(
            "the daemon has no SSH agent: it was started without SSH_AUTH_SOCK, so {restart}"
        ));
    };
    #[cfg(unix)]
    {
        if let Err(error) = std::os::unix::net::UnixStream::connect(socket) {
            return Some(format!(
                "the SSH agent the daemon was started with is gone (SSH_AUTH_SOCK={} no longer \
                 accepts connections: {error}), so {restart}",
                Path::new(socket).display()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = socket;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_parse_default_branch_and_tips() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let probe = parse_probe(&format!(
            "ref: refs/heads/main\tHEAD\n{a}\tHEAD\n{b}\trefs/heads/feat/x\n{a}\trefs/heads/main\n"
        ));
        assert_eq!(probe.default_branch.as_deref(), Some("main"));
        assert_eq!(probe.tips.len(), 2);
        assert_eq!(probe.tips["feat/x"], b);
        let empty = parse_probe("");
        assert_eq!(empty, Probe::default());
        // No symref (a dumb server, an empty repository): no default branch.
        assert_eq!(
            parse_probe(&format!("{a}\trefs/heads/main\n")).default_branch,
            None
        );
    }

    #[test]
    fn failures_classify_by_gits_reason() {
        for (reason, state) in [
            (
                "fatal: could not read Username for 'http://127.0.0.1:1': terminal prompts disabled",
                RemoteState::AuthRequired,
            ),
            (
                "git@h: Permission denied (publickey).",
                RemoteState::AuthRequired,
            ),
            (
                "The requested URL returned error: 403",
                RemoteState::AuthRequired,
            ),
            ("Host key verification failed.", RemoteState::AuthRequired),
            ("remote: Repository not found.", RemoteState::NotFound),
            (
                "'/x' does not appear to be a git repository",
                RemoteState::NotFound,
            ),
            (
                "Could not resolve host: forge.invalid",
                RemoteState::Unreachable,
            ),
            (
                "Failed to connect to 127.0.0.1 port 9: Connection refused",
                RemoteState::Unreachable,
            ),
            ("something else", RemoteState::Error),
        ] {
            assert_eq!(classify_reason(reason), state, "{reason}");
        }
    }

    #[test]
    fn a_missing_or_dead_agent_is_named() {
        let unset = missing_agent_reason(None).expect("reason");
        assert!(unset.contains("started without SSH_AUTH_SOCK"), "{unset}");
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("agent.sock");
            let gone =
                missing_agent_reason(Some(socket.as_os_str())).expect("a dead socket is named");
            assert!(
                gone.contains("is gone") && gone.contains("agent.sock"),
                "{gone}"
            );
            let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
            assert_eq!(missing_agent_reason(Some(socket.as_os_str())), None);
        }
    }
}
