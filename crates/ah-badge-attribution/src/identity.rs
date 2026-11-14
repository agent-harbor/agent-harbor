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
//!
//! A commit's message is likewise reduced to a domain-separated digest of
//! its canonical form ([`commit_message_digest`]) before it leaves the
//! executor; the message itself is never recorded.

use sha2::{Digest, Sha256};

/// Domain-separation prefix of a repository fingerprint.
pub const REPO_FINGERPRINT_DOMAIN: &str = "ah-badge-repo-v1:";
/// Domain-separation prefix of a project fingerprint.
pub const PROJECT_FINGERPRINT_DOMAIN: &str = "ah-badge-project-v1:";
/// Domain-separation prefix of a blinded patch id ([`patch_id_digest`]).
pub const PATCH_ID_DOMAIN: &str = "ah-badge-patch-v1:";
/// Domain-separation prefix of a commit message digest
/// ([`commit_message_digest`]).
pub const MESSAGE_DIGEST_DOMAIN: &str = "ah-badge-msg-v1:";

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

/// The canonical form of a commit message (subject and body), which
/// [`commit_message_digest`] hashes; `None` when nothing but whitespace
/// remains.
///
/// The normalization is `git stripspace` without `--strip-comments`
/// (<https://git-scm.com/docs/git-stripspace>), applied after line endings
/// are unified, so a message reads the same however a tool wrote it:
///
/// 1. CRLF and lone CR line endings become LF;
/// 2. trailing whitespace is removed from every line: spaces and tabs,
///    what Git's own `isspace` matches on a line (Git keeps a trailing
///    vertical tab, form feed or non-ASCII space such as U+00A0, so this
///    does too, unlike [`str::trim_end`]);
/// 3. runs of blank lines collapse into one, and leading and trailing blank
///    lines are removed;
/// 4. every line, the last included, ends with one LF.
///
/// Nothing else changes: case, inner whitespace, comment-like lines and
/// trailers (`Signed-off-by:`, `Change-Id:`, …) are kept. A trailer is part
/// of what the author wrote, and one such as `Change-Id:` exists precisely
/// to tell changes apart; dropping trailers would let two commits that
/// differ only there match, so a commit whose rebase added one (`git rebase
/// --signoff`) is counted twice instead, the error that never hides a
/// distinct commit.
pub fn canonical_commit_message(message: &str) -> Option<String> {
    let unified = message.replace("\r\n", "\n").replace('\r', "\n");
    let mut canonical = String::with_capacity(unified.len());
    let mut pending_blank = false;
    for line in unified.split('\n').map(|line| line.trim_end_matches([' ', '\t'])) {
        if line.is_empty() {
            // A blank line is written only when a non-blank one follows, and
            // never before the first.
            pending_blank = !canonical.is_empty();
            continue;
        }
        if pending_blank {
            canonical.push('\n');
            pending_blank = false;
        }
        canonical.push_str(line);
        canonical.push('\n');
    }
    (!canonical.is_empty()).then_some(canonical)
}

/// `hex(SHA256("ah-badge-msg-v1:" || canonical message))`: the private
/// message digest a commit's `SessionGitCommitMessageDigest` event carries
/// ([`canonical_commit_message`]); `None` for an empty message, which would
/// otherwise match every other empty message. The per-user ledger matches
/// commits it cannot match by patch id with it
/// (`specs/Public-Telemetry-Badges.md` § "Commit & PR Deduplication
/// Ledger"). A common message can be confirmed by hashing a guess, so the
/// digest is private like the fingerprints.
pub fn commit_message_digest(message: &str) -> Option<String> {
    canonical_commit_message(message)
        .map(|canonical| domain_digest(MESSAGE_DIGEST_DOMAIN, &canonical))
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
    fn commit_messages_normalize_like_git_stripspace() {
        let canonical = "Fix the parser\n\nIt dropped the last token.\n\nSigned-off-by: A <a@b>\n";
        for spelling in [
            canonical,
            "Fix the parser\n\nIt dropped the last token.\n\nSigned-off-by: A <a@b>",
            "Fix the parser\r\n\r\nIt dropped the last token.\r\n\r\nSigned-off-by: A <a@b>\r\n",
            "Fix the parser\r\rIt dropped the last token.\r\rSigned-off-by: A <a@b>",
            "\n\n  \nFix the parser  \t\n\n\n\nIt dropped the last token. \n \nSigned-off-by: A <a@b>\n\n\n",
        ] {
            assert_eq!(
                canonical_commit_message(spelling).as_deref(),
                Some(canonical),
                "{spelling:?}"
            );
            assert_eq!(
                commit_message_digest(spelling),
                commit_message_digest(canonical)
            );
        }
        // What the normalization keeps: case, inner and leading whitespace,
        // and trailers.
        for different in [
            "fix the parser\n\nIt dropped the last token.\n\nSigned-off-by: A <a@b>\n",
            "Fix  the parser\n\nIt dropped the last token.\n\nSigned-off-by: A <a@b>\n",
            "  Fix the parser\n\nIt dropped the last token.\n\nSigned-off-by: A <a@b>\n",
            "Fix the parser\n\nIt dropped the last token.\n",
            "Fix the parser\nIt dropped the last token.\n\nSigned-off-by: A <a@b>\n",
        ] {
            assert_ne!(
                commit_message_digest(different),
                commit_message_digest(canonical),
                "{different:?}"
            );
        }
        // Git's whitespace is ASCII space and tab (CR is a line ending
        // here): `printf 'a\xc2\xa0\nb\x0b\n' | git stripspace` keeps both.
        for kept in [
            "Fix the parser\u{a0}\n",
            "Fix the parser\u{b}\n",
            "Fix the parser\u{c}\n",
        ] {
            assert_eq!(
                canonical_commit_message(kept).as_deref(),
                Some(kept),
                "{kept:?}"
            );
        }
        for empty in ["", "\n", " \r\n\t\n", "\r"] {
            assert_eq!(canonical_commit_message(empty), None, "{empty:?}");
            assert_eq!(commit_message_digest(empty), None, "{empty:?}");
        }
    }

    #[test]
    fn the_message_digest_is_domain_separated_sha256_hex() {
        let digest = commit_message_digest("Fix the parser").expect("a digest");
        assert!(is_fingerprint(&digest));
        // Known-answer: sha256("ah-badge-msg-v1:Fix the parser\n").
        let mut expected = Sha256::new();
        expected.update(b"ah-badge-msg-v1:Fix the parser\n");
        assert_eq!(digest, to_hex(&expected.finalize()));
        assert_ne!(Some(patch_id_digest("Fix the parser\n")), Some(digest));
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
