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

pub use ah_git_remote_identity::canonicalize_remote;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The canonicalization moved to `ah-git-remote-identity` (RSF-M1); the
    /// fingerprints of every URL form stay what they were before the move.
    /// The expected digests were computed independently of this code, as
    /// `sha256("ah-badge-repo-v1:" || canonical)` and
    /// `sha256("ah-badge-project-v1:" || canonical)` with Python's hashlib,
    /// so a change to the canonical form or to the hashing turns this red.
    #[test]
    fn remote_fingerprints_are_unchanged_by_the_canonicalization_move() {
        let fixture: [(&[&str], &str, &str); 5] = [
            (
                &[
                    "git@github.com:org/repo.git",
                    "https://user:token@github.com/org/repo.git",
                    "ssh://git@github.com:22/org/repo.git",
                    "HTTPS://GitHub.com/Org/Repo.git",
                ],
                "77f4e1c4423db4e2f77fdac53b7c5d967b65567a564fbaa54a31945ad62c86a6",
                "c65902086c55e1a0e3dc53d3fc660a3cc79c0c52060c08725af61db40f6f65a2",
            ),
            (
                &["git@gitlab.com:group/sub/project.git"],
                "357fa296f0b6de00188e2d6d907a365264ddc9c3fdcd5fdb304aadc2655551f8",
                "5e9a21b956ab667e6ff26ea1bf64439467b096c0f86b1a60f8484a2f3921d310",
            ),
            (
                &["https://gitlab.example.org:8443/group/sub/project"],
                "fc7decea128f5ba420d69b901d3bd126deec78aa5da569642c6eb48fa50e42e1",
                "1401a42937f0ffaad501db38be085be54b29ae6e0d71546c4dbe8bb7c6ed6976",
            ),
            (
                &[
                    "https://forge.test/acme/widget.git",
                    "git://forge.test/acme/widget/",
                ],
                "932d3a33c9eac12a2c8f0e90bc2308b1b423ef803195089065c2ad34a2174f84",
                "a069f2f0aec203576895798a3950dad54aab2adc9812d167eb67c95ea5114d4c",
            ),
            (
                &["ssh://git@[::1]:22/org/repo.git"],
                "cd2b11cc4838f8833ac019616abc79a9af1bf0d8a5336bc457c024a119f9adb5",
                "9e90c739d052f9341cb449c81b0f31458505db37bcc80592ed954e4db616ea16",
            ),
        ];
        for (urls, repo, project) in fixture {
            for url in urls {
                let canonical = canonicalize_remote(url);
                assert!(canonical.is_some(), "{url} has no canonical form");
                let identity = RepoIdentity::Remote(canonical.unwrap_or_default());
                assert_eq!(identity.repo_fingerprint(), repo, "{url}");
                assert_eq!(identity.project_fingerprint(), project, "{url}");
            }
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
