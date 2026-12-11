// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Which remote a checkout names**, and the identity that makes two
//! checkouts naming one repository share one mirror
//! (`specs/Repository-State-Fetcher.md` § "Terms", "Which repositories").
//!
//! A checkout's remote is read from the checkout's own configuration,
//! read-only: `git config --get remote.<name>.url` for the URL as written,
//! and `git ls-remote --get-url <name>` for the URL Git would fetch, with
//! `url.<base>.insteadOf` applied as Git applies it
//! (<https://git-scm.com/docs/git-ls-remote#Documentation/git-ls-remote.txt---get-url>).
//! Neither takes a lock or writes anything; the runner also sets
//! `GIT_OPTIONAL_LOCKS=0`.
//!
//! The remote's **identity** ([`RemoteKey`]):
//!
//! 1. the canonical form ([`ah_git_remote_identity::canonicalize_remote`]) of
//!    the URL Git fetches, when it is a network URL — so `git@github.com:o/r`
//!    and `https://github.com/o/r` are one remote, and a shorthand such as
//!    `gh:o/r` that an `insteadOf` expands is identified by what it expands
//!    to;
//! 2. when that URL is local (a path or `file://`) but the URL as written has
//!    a canonical form — a network URL a rewrite points at a local copy — the
//!    written URL's canonical form, so the repository keeps the identity the
//!    user named;
//! 3. otherwise the canonical filesystem path of the local repository.
//!
//! A remote's identifier ([`RemoteKey::remote_id`]) is a digest of its
//! identity, safe as a file name: mirrors live at `<org>/<remote id>.git`.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::git::GitRunner;

/// Domain-separation prefix of a remote identifier.
const REMOTE_ID_DOMAIN: &str = "ah-rsf-remote-v1:";

/// What identifies a remote.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RemoteKey {
    /// A network repository, by its canonical `host/path` form.
    Canonical(String),
    /// A local repository, by its canonical filesystem path.
    LocalPath(PathBuf),
}

impl RemoteKey {
    /// The remote's identifier: 32 lowercase hex characters of
    /// `SHA-256("ah-rsf-remote-v1:" || kind || ":" || identity)`, so a
    /// canonical form and a path never collide and the identifier is a safe
    /// file name.
    pub fn remote_id(&self) -> String {
        let (kind, value) = match self {
            Self::Canonical(canonical) => ("canonical", canonical.clone()),
            Self::LocalPath(path) => ("path", path.to_string_lossy().into_owned()),
        };
        let mut digest = Sha256::new();
        digest.update(REMOTE_ID_DOMAIN.as_bytes());
        digest.update(kind.as_bytes());
        digest.update(b":");
        digest.update(value.as_bytes());
        hex::encode(&digest.finalize()[..16])
    }

    /// The canonical form, for a network remote.
    pub fn canonical(&self) -> Option<&str> {
        match self {
            Self::Canonical(canonical) => Some(canonical),
            Self::LocalPath(_) => None,
        }
    }

    /// The host of a network remote (the first segment of its canonical
    /// form), which the scheduler's `max-per-host` limit counts by; `None`
    /// for a local path.
    pub fn host(&self) -> Option<&str> {
        self.canonical().and_then(|canonical| canonical.split('/').next())
    }
}

/// Whether `url` names a local repository (a path or `file://` URL) rather
/// than one reached over the network.
pub fn is_local_url(url: &str) -> bool {
    local_path(url, Path::new("/")).is_some()
}

/// The names of `checkout`'s remotes that matter to the fetcher
/// (`specs/Repository-State-Fetcher.md` § "Which repositories", item 3):
///
/// * the identity remote: `origin` when the checkout has one, and the remote
///   the badge identity picks — the first, in `origin`-first name order, whose
///   URL as written has a canonical form — when that is another
///   (`ah_badge_attribution`'s `repository_identity`);
/// * every remote a local branch names as `branch.<b>.remote` or
///   `branch.<b>.pushRemote` (a fork pull requests are pushed to), when it is
///   a configured remote (not `.`, the local repository, nor a URL).
///
/// Other remotes (a teammate's fork added once) are not fetched. Read-only:
/// `git config --get-regexp`. Answers the names, the identity remote first,
/// then the others by name.
pub fn remotes_that_matter(git: &GitRunner, checkout: &Path) -> anyhow::Result<Vec<String>> {
    let listed = config_regexp(git, checkout, r"^remote\..*\.url$")?;
    let mut remotes: Vec<(String, String)> = listed
        .into_iter()
        .filter_map(|(key, url)| {
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_string(), url))
        })
        .filter(|(name, _)| valid_remote_name(name))
        .collect();
    remotes.sort_by(|(a, _), (b, _)| (a != "origin", a).cmp(&(b != "origin", b)));
    remotes.dedup_by(|(a, _), (b, _)| a == b);
    let configured = |name: &str| remotes.iter().any(|(known, _)| known == name);
    let mut chosen: Vec<String> = Vec::new();
    if configured("origin") {
        chosen.push("origin".to_string());
    }
    if let Some((name, _)) = remotes
        .iter()
        .find(|(_, url)| ah_git_remote_identity::canonicalize_remote(url).is_some())
    {
        if !chosen.contains(name) {
            chosen.push(name.clone());
        }
    }
    let mut named_by_branches: Vec<String> =
        config_regexp(git, checkout, r"^branch\..*\.(remote|pushremote)$")?
            .into_iter()
            .map(|(_, value)| value)
            .filter(|name| configured(name) && !chosen.contains(name))
            .collect();
    named_by_branches.sort();
    named_by_branches.dedup();
    chosen.extend(named_by_branches);
    Ok(chosen)
}

/// `git config -z --get-regexp <pattern>` in `checkout`, as `(key, value)`
/// pairs; none when nothing matches (Git then exits 1).
fn config_regexp(
    git: &GitRunner,
    checkout: &Path,
    pattern: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    match git.bytes(Some(checkout), &["config", "-z", "--get-regexp", pattern]) {
        Ok(listed) => Ok(crate::mirror::parse_config_list(&listed)),
        Err(error) => match error.downcast_ref::<crate::git::GitFailure>() {
            // Exit 1 with nothing on stderr: no key matched
            // (https://git-scm.com/docs/git-config#_description).
            Some(failure)
                if failure.kind == crate::git::GitFailureKind::Exited
                    && failure.reason.is_empty() =>
            {
                Ok(Vec::new())
            }
            _ => Err(error),
        },
    }
}

/// A checkout's named remote, as read from the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutRemoteUrl {
    /// The checkout's working directory.
    pub checkout: PathBuf,
    /// The remote's name in the checkout (`origin`).
    pub remote_name: String,
    /// `remote.<name>.url` as written.
    pub configured_url: String,
    /// The URL Git fetches, `insteadOf` applied; for a local repository, an
    /// absolute path.
    pub effective_url: String,
    /// The remote's identity.
    pub key: RemoteKey,
}

/// Whether `name` can be a Git remote name passed to Git as an argument
/// (<https://git-scm.com/docs/git-check-ref-format>, roughly: no option
/// spelling, no whitespace or control characters, no `..`).
fn valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Read `checkout`'s remote `remote_name` and its identity.
pub fn read_checkout_remote(
    git: &GitRunner,
    checkout: &Path,
    remote_name: &str,
) -> anyhow::Result<CheckoutRemoteUrl> {
    if !valid_remote_name(remote_name) {
        anyhow::bail!("{remote_name:?} is not a remote name");
    }
    let configured = git.text(
        Some(checkout),
        &["config", "--get", &format!("remote.{remote_name}.url")],
    )?;
    let effective = git.text(Some(checkout), &["ls-remote", "--get-url", remote_name])?;
    if configured.is_empty() || effective.is_empty() {
        anyhow::bail!("remote {remote_name} of {} has no URL", checkout.display());
    }
    if effective.starts_with('-') {
        anyhow::bail!(
            "remote {remote_name} of {} has an invalid URL",
            checkout.display()
        );
    }
    let (key, effective_url) = remote_key(&configured, &effective, checkout)?;
    Ok(CheckoutRemoteUrl {
        checkout: checkout.to_path_buf(),
        remote_name: remote_name.to_string(),
        configured_url: configured,
        effective_url,
        key,
    })
}

/// The identity of a remote written as `configured` that Git fetches from
/// `effective` (module documentation), and the URL to fetch (a local
/// repository's as an absolute path). A relative local path is resolved
/// against `base` (the checkout).
pub fn remote_key(
    configured: &str,
    effective: &str,
    base: &Path,
) -> anyhow::Result<(RemoteKey, String)> {
    if is_helper_url(effective) {
        anyhow::bail!("remote URL names a Git remote helper, which the fetcher does not run");
    }
    if let Some(canonical) = ah_git_remote_identity::canonicalize_remote(effective) {
        return Ok((RemoteKey::Canonical(canonical), effective.to_string()));
    }
    let Some(local) = local_path(effective, base) else {
        anyhow::bail!(
            "remote URL {:?} is neither a network repository nor a local path",
            ah_git_remote_identity::redact_user_info(effective)
        );
    };
    let fetch_url = local.to_string_lossy().into_owned();
    if let Some(canonical) = ah_git_remote_identity::canonicalize_remote(configured) {
        return Ok((RemoteKey::Canonical(canonical), fetch_url));
    }
    let canonical_path = std::fs::canonicalize(&local).map_err(|error| {
        anyhow::anyhow!(
            "local remote {} cannot be resolved: {error}",
            local.display()
        )
    })?;
    Ok((RemoteKey::LocalPath(canonical_path), fetch_url))
}

/// The local repository `url` names — a `file://` URL or a path, relative
/// ones resolved against `base` — or `None` for any other URL.
fn local_path(url: &str, base: &Path) -> Option<PathBuf> {
    if let Some((scheme, _)) = url.split_once("://") {
        if !scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        return url::Url::parse(url).ok()?.to_file_path().ok();
    }
    // `<transport>::<address>` names a remote helper, which may run a program.
    if is_helper_url(url) {
        return None;
    }
    // The scp-like `host:path` is SSH; a one-letter "host" is a Windows drive.
    if let Some(colon) = url.find(':') {
        if !url[..colon].contains('/') && colon != 1 {
            return None;
        }
    }
    let path = Path::new(url);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    })
}

/// Whether `url` names a remote helper, `<transport>::<address>`: a run of
/// URL-scheme characters, then `::`, as Git's `transport_get` reads it
/// (<https://git-scm.com/docs/gitremote-helpers#_invocation>). Such a URL can
/// run a program (`ext::`), so the fetcher never fetches one.
pub fn is_helper_url(url: &str) -> bool {
    let scheme_len = url
        .char_indices()
        .take_while(|(index, c)| {
            c.is_ascii_alphabetic() || (*index > 0 && (c.is_ascii_digit() || "+-.".contains(*c)))
        })
        .count();
    scheme_len > 0 && url[scheme_len..].starts_with("::")
}

/// Whether `url` reaches its repository over SSH: `ssh://`, `git+ssh://`,
/// `ssh+git://` or the scp-like `[user@]host:path`
/// (<https://git-scm.com/docs/git-clone#_git_urls>).
pub fn is_ssh_url(url: &str) -> bool {
    if let Some((scheme, _)) = url.split_once("://") {
        return matches!(
            scheme.to_ascii_lowercase().as_str(),
            "ssh" | "git+ssh" | "ssh+git"
        );
    }
    if is_helper_url(url) {
        return false;
    }
    match url.find(':') {
        Some(colon) => !url[..colon].contains('/') && colon != 1 && colon + 1 < url.len(),
        None => false,
    }
}

/// `url` without a password in its user info (`https://user:token@host/…`
/// becomes `https://user@host/…`): what a mirror's configuration may hold.
/// Answers `None` when `url` carries no password.
pub fn without_password(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let (user_info, host) = authority.rsplit_once('@')?;
    let (user, _password) = user_info.split_once(':')?;
    Some(format!(
        "{scheme}://{user}@{host}{}",
        &rest[authority_end..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_urls_are_identified_by_their_canonical_form() {
        let base = Path::new("/nonexistent");
        let ssh = remote_key(
            "git@github.com:Org/Repo.git",
            "git@github.com:Org/Repo.git",
            base,
        )
        .expect("ssh");
        let https = remote_key("gh:org/repo", "https://github.com/org/repo", base).expect("https");
        assert_eq!(ssh.0, https.0);
        assert_eq!(ssh.0, RemoteKey::Canonical("github.com/org/repo".into()));
        assert_eq!(ssh.0.remote_id(), https.0.remote_id());
        assert_eq!(ssh.0.remote_id().len(), 32);
        assert_eq!(https.1, "https://github.com/org/repo");
    }

    #[test]
    fn local_remotes_are_identified_by_their_canonical_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repository = dir.path().join("remote.git");
        std::fs::create_dir(&repository).expect("mkdir");
        std::fs::create_dir(dir.path().join("checkout")).expect("mkdir");
        let canonical = std::fs::canonicalize(&repository).expect("canonical");
        let by_path = remote_key(
            "../remote.git",
            "../remote.git",
            &dir.path().join("checkout"),
        )
        .expect("relative path");
        let file_url = format!("file://{}", repository.display());
        let by_url = remote_key(&file_url, &file_url, dir.path()).expect("file url");
        assert_eq!(by_path.0, RemoteKey::LocalPath(canonical.clone()));
        assert_eq!(by_url.0, RemoteKey::LocalPath(canonical));
        // A network URL rewritten to the local copy keeps the written identity.
        let rewritten =
            remote_key("https://forge.test/acme/widget.git", &file_url, dir.path()).expect("ok");
        assert_eq!(
            rewritten.0,
            RemoteKey::Canonical("forge.test/acme/widget".into())
        );
        assert_eq!(rewritten.1, repository.display().to_string());
        assert_ne!(
            RemoteKey::Canonical("x".into()).remote_id(),
            RemoteKey::LocalPath("x".into()).remote_id()
        );
    }

    #[test]
    fn helper_and_unknown_urls_are_refused() {
        let base = Path::new("/nonexistent");
        for url in ["ext::sh -c id", "fd::3", "persistent-https://host/x"] {
            assert!(remote_key(url, url, base).is_err(), "{url}");
        }
        assert!(is_helper_url("fd::3") && is_helper_url("git-remote-x.y::z"));
        assert!(!is_helper_url("ssh://[::1]/r") && !is_helper_url("::x"));
    }

    #[test]
    fn ssh_urls_are_recognized() {
        for url in [
            "ssh://git@h/o/r",
            "git+ssh://h/o/r",
            "git@h:o/r",
            "host:o/r",
            "ssh://[::1]/r",
        ] {
            assert!(is_ssh_url(url), "{url}");
        }
        for url in [
            "https://h/o/r",
            "/srv/r.git",
            "C:/r",
            "file:///r",
            "ext::ssh h",
        ] {
            assert!(!is_ssh_url(url), "{url}");
        }
    }

    #[test]
    fn passwords_are_dropped_and_users_kept() {
        assert_eq!(
            without_password("https://user:tok@h/o/r.git").as_deref(),
            Some("https://user@h/o/r.git")
        );
        assert_eq!(without_password("https://user@h/o/r.git"), None);
        assert_eq!(without_password("git@h:o/r"), None);
        assert!(!valid_remote_name("--upload-pack=x"));
        assert!(valid_remote_name("origin"));
    }

    /// A path (absolute, relative, or with a colon after a slash) and a
    /// `file://` URL name a local repository; a network URL, the scp-like
    /// SSH form and a remote helper do not.
    #[test]
    fn local_urls_are_paths_and_file_urls() {
        for local in [
            "/srv/r.git",
            "../r.git",
            "r",
            "./a:b",
            "file:///srv/r.git",
            "FILE:///srv/r.git",
        ] {
            assert!(is_local_url(local), "{local}");
        }
        for network in [
            "https://h/o/r",
            "ssh://h/o/r",
            "git@h:o/r",
            "host:o/r",
            "ext::sh -c id",
        ] {
            assert!(!is_local_url(network), "{network}");
        }
    }

    /// The scp-like SSH form names a path after its colon
    /// (`[user@]host:path`): a host and a colon alone are not an SSH URL.
    #[test]
    fn an_scp_like_ssh_url_names_a_path() {
        assert!(is_ssh_url("host:p") && is_ssh_url("git@host:p"));
        assert!(!is_ssh_url("host:") && !is_ssh_url("git@host:"));
    }
}
