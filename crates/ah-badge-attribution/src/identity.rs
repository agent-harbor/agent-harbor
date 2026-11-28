// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Privacy-preserving repository and project identities.
//!
//! `specs/Public-Telemetry-Badges.md` § "Privacy-Preserving Repository
//! Fingerprint": a repository is never named in a badge attribution frame. It
//! is identified by
//!
//! ```text
//! repo_fingerprint = hex(SHA256("ah-badge-repo-v1:" || canonical_remote_or_root_commit))
//! ```
//!
//! where the remote URL is first **canonicalized** so every spelling Git
//! accepts for one repository (`git@github.com:org/repo.git`,
//! `https://github.com/org/repo`, `ssh://git@github.com:22/org/repo.git`, …)
//! yields the same `host/path` string, and therefore the same fingerprint. A
//! repository with no network remote falls back to its root commit id, which
//! is stable across clones of the same history.
//!
//! The project fingerprint is the same construction under its own domain
//! prefix (`ah-badge-project-v1:`), so a project and a repository with the same
//! identity never share a digest.

use sha2::{Digest, Sha256};

/// Domain-separation prefix of a repository fingerprint.
pub const REPO_FINGERPRINT_DOMAIN: &str = "ah-badge-repo-v1:";
/// Domain-separation prefix of a project fingerprint.
pub const PROJECT_FINGERPRINT_DOMAIN: &str = "ah-badge-project-v1:";
/// Domain-separation prefix of a blinded patch id ([`patch_id_digest`]).
pub const PATCH_ID_DOMAIN: &str = "ah-badge-patch-v1:";

/// What identifies a repository before it is hashed. It never leaves the
/// process that computed it: only its fingerprint is recorded.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RepoIdentity {
    /// A canonical `host/path` remote (see [`canonicalize_remote`]).
    Remote(String),
    /// The repository's root commit id (lowercase hex), for a repository with
    /// no network remote.
    RootCommit(String),
}

impl RepoIdentity {
    /// The string hashed under the fingerprint domain prefix.
    pub fn as_hash_input(&self) -> &str {
        match self {
            Self::Remote(remote) => remote,
            Self::RootCommit(commit) => commit,
        }
    }

    /// `hex(SHA256("ah-badge-repo-v1:" || identity))`.
    pub fn repo_fingerprint(&self) -> String {
        domain_digest(REPO_FINGERPRINT_DOMAIN, self.as_hash_input())
    }

    /// `hex(SHA256("ah-badge-project-v1:" || identity))`, for a project whose
    /// identity is this repository's.
    pub fn project_fingerprint(&self) -> String {
        domain_digest(PROJECT_FINGERPRINT_DOMAIN, self.as_hash_input())
    }
}

/// `hex(SHA256("ah-badge-patch-v1:" || patch_id))`: the `patch_id_sha256` a
/// commit event carries, from the id `git patch-id --stable` printed for the
/// commit's change. The same change applied on a different parent (a rebase,
/// a cherry-pick) has the same patch id, so the per-user ledger can count it
/// once (`specs/Public-Telemetry-Badges.md` § "Commit & PR Deduplication
/// Ledger"). Hashed under its own domain so the value is always 64 hex
/// characters, whatever the repository's object format.
pub fn patch_id_digest(patch_id: &str) -> String {
    domain_digest(PATCH_ID_DOMAIN, patch_id)
}

/// Lowercase hex SHA-256 of `domain || value`.
fn domain_digest(domain: &str, value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(domain.as_bytes());
    digest.update(value.as_bytes());
    to_hex(&digest.finalize())
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Whether `value` is a well-formed fingerprint: exactly 64 lowercase hex
/// characters. Readers use it to refuse a frame that carries anything else in
/// a fingerprint field (a raw URL or name would fail it).
pub fn is_fingerprint(value: &str) -> bool {
    value.len() == 64 && is_lower_hex(value)
}

/// Whether `value` is a Git object id: 40 (SHA-1) or 64 (SHA-256) lowercase
/// hex characters.
pub fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && is_lower_hex(value)
}

fn is_lower_hex(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Canonicalize a Git remote URL to `host/path`, or `None` when the remote is
/// not a network repository (a local path or `file://` URL, whose spelling is
/// machine-specific and so cannot identify a repository across machines).
///
/// The forms Git accepts (<https://git-scm.com/docs/git-clone#_git_urls>):
///
/// - `scheme://[user[:password]@]host[:port]/path` for `ssh`, `git`, `http`,
///   `https`, `ftp(s)` and `git+ssh`/`ssh+git`;
/// - the scp-like `[user@]host:path` (no scheme, no slash before the colon).
///
/// Normalization: the scheme, user info and port are dropped; the host and
/// path are lowercased (GitHub, GitLab and Gitea resolve owner and repository
/// names case-insensitively); a leading `/` or `~/`, a trailing `/` and a
/// trailing `.git` are removed; repeated slashes collapse. A path with a `..`
/// or `.` segment, or with no segment at all, is refused.
pub fn canonicalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) {
        return None;
    }
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "ssh" | "git" | "http" | "https" | "ftp" | "ftps" | "git+ssh" | "ssh+git"
        ) {
            return None;
        }
        match rest.split_once('/') {
            Some((authority, path)) => (authority, path),
            None => return None,
        }
    } else {
        // scp-like syntax: a colon before any slash. A Windows drive path
        // (`C:\repo`, `C:/repo`) and anything with a slash first is local.
        let colon = url.find(':')?;
        if url[..colon].contains('/') || colon == 1 {
            return None;
        }
        (&url[..colon], &url[colon + 1..])
    };
    let host = strip_port(strip_user_info(authority))?.to_ascii_lowercase();
    if host.is_empty() || host.contains(['/', '\\']) {
        return None;
    }
    let path = canonical_path(path)?;
    Some(format!("{host}/{path}"))
}

/// Drop `user[:password]@` from an authority.
fn strip_user_info(authority: &str) -> &str {
    authority.rsplit_once('@').map_or(authority, |(_, host)| host)
}

/// Drop a `:port` from a host (keeping a bracketed IPv6 literal intact).
fn strip_port(host: &str) -> Option<&str> {
    if let Some(rest) = host.strip_prefix('[') {
        let (literal, _) = rest.split_once(']')?;
        return Some(literal);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => Some(name),
        Some(_) => None,
        None => Some(host),
    }
}

/// Normalize a repository path: lowercase, no leading `/` or `~`, no trailing
/// `/` or `.git`, single slashes, no dot segments.
fn canonical_path(path: &str) -> Option<String> {
    let path = path.trim_start_matches('/');
    let path = path.strip_prefix("~/").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() || segments.iter().any(|s| matches!(*s, "." | "..")) {
        return None;
    }
    let mut joined = segments.join("/").to_ascii_lowercase();
    if let Some(stripped) = joined.strip_suffix(".git") {
        joined = stripped.trim_end_matches('/').to_string();
    }
    if joined.is_empty() {
        return None;
    }
    Some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_and_https_spellings_canonicalize_identically() {
        let expected = Some("github.com/org/repo".to_string());
        for url in [
            "git@github.com:org/repo.git",
            "git@github.com:org/repo",
            "https://github.com/org/repo",
            "https://github.com/org/repo.git",
            "https://github.com/org/repo/",
            "https://user:token@github.com/org/repo.git",
            "ssh://git@github.com/org/repo.git",
            "ssh://git@github.com:22/org/repo.git",
            "git://github.com/org/repo.git",
            "HTTPS://GitHub.com/Org/Repo.git",
            "git+ssh://git@github.com/org//repo.git",
        ] {
            assert_eq!(canonicalize_remote(url), expected, "{url}");
        }
    }

    #[test]
    fn nested_gitlab_groups_keep_every_segment() {
        assert_eq!(
            canonicalize_remote("git@gitlab.com:group/sub/project.git").as_deref(),
            Some("gitlab.com/group/sub/project")
        );
        assert_eq!(
            canonicalize_remote("https://gitlab.example.org:8443/group/sub/project").as_deref(),
            Some("gitlab.example.org/group/sub/project")
        );
    }

    #[test]
    fn local_and_malformed_remotes_have_no_canonical_form() {
        for url in [
            "",
            "/srv/git/repo.git",
            "../repo",
            "file:///srv/git/repo.git",
            "C:\\repos\\project",
            "C:/repos/project",
            "https://github.com",
            "https://github.com/",
            "git@github.com:",
            "https://github.com/org/../repo",
            "https://host:notaport/org/repo",
            "has space@host:org/repo",
        ] {
            assert_eq!(canonicalize_remote(url), None, "{url:?}");
        }
    }

    #[test]
    fn fingerprints_are_domain_separated_sha256_hex() {
        let identity = RepoIdentity::Remote("github.com/org/repo".to_string());
        let repo = identity.repo_fingerprint();
        let project = identity.project_fingerprint();
        assert!(is_fingerprint(&repo));
        assert!(is_fingerprint(&project));
        assert_ne!(repo, project, "domains must separate project from repo");
        // Known-answer: sha256("ah-badge-repo-v1:github.com/org/repo").
        let mut digest = Sha256::new();
        digest.update(b"ah-badge-repo-v1:github.com/org/repo");
        assert_eq!(repo, to_hex(&digest.finalize()));
        assert!(!repo.contains("github"));
    }

    #[test]
    fn fingerprint_and_object_id_validation() {
        assert!(is_object_id(&"a".repeat(40)));
        assert!(is_object_id(&"0".repeat(64)));
        assert!(!is_object_id(&"A".repeat(40)));
        assert!(!is_object_id("github.com/org/repo"));
        assert!(!is_fingerprint(&"a".repeat(40)));
        assert!(!is_fingerprint("https://github.com/org/repo"));
    }
}
