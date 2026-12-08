// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository URLs as `ah cloud land` compares and records them
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "`ah cloud land`
//! (CLD-AREQ9)" and § "Patch bundles (CLD-AREQ8)").
//!
//! A cloud session names its repository by the URL in `config.sources`
//! (`https://github.com/org/repo`), while the checkout that lands it names the
//! same repository by its git remote, in whatever spelling git accepts
//! (`git@github.com:org/repo.git`, `ssh://git@github.com/org/repo`,
//! `https://user@github.com/org/repo.git/`). [`repo_identity`] reduces each
//! spelling to one comparable form; [`repo_name`] gives the name a patch
//! bundle's file name carries; [`redact_url`] removes user information before
//! a URL is printed or recorded.
//!
//! The remote URL forms are those of git's documentation,
//! <https://git-scm.com/docs/git-clone#_git_urls>.

/// The form two URLs of one repository share: for a network URL the host
/// (without port and user) and the path, lower-cased, without a `.git` suffix
/// or trailing slashes (`github.com/org/repo`); for a local path, or a
/// `file://` URL, the path without a `.git` suffix or trailing slashes. Hosts
/// such as GitHub treat paths case-insensitively, so letter case is ignored
/// for network URLs only.
pub fn repo_identity(url: &str) -> String {
    match split_url(url.trim()) {
        Spelling::Network { host, path } => {
            format!("{}/{}", host, strip_repo_suffix(path)).to_lowercase()
        }
        Spelling::Local(path) => strip_repo_suffix(path).to_string(),
    }
}

/// The repository's name: the last component of its path, without `.git`
/// (`reprobuild` for `git@github.com:metacraft-labs/reprobuild.git`),
/// lower-cased for a network URL as in [`repo_identity`]. `None` for a URL
/// without a path component.
pub fn repo_name(url: &str) -> Option<String> {
    let (path, network) = match split_url(url.trim()) {
        Spelling::Network { path, .. } => (path, true),
        Spelling::Local(path) => (path, false),
    };
    let name = strip_repo_suffix(path).rsplit('/').next()?;
    if name.is_empty() {
        return None;
    }
    Some(if network {
        name.to_lowercase()
    } else {
        name.to_string()
    })
}

/// `url` without the user information of a network URL
/// (`https://user:token@host/p` becomes `https://host/p`). Other text is
/// returned unchanged.
pub fn redact_url(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let (authority, path) = rest.split_at(authority_end);
        if let Some((_, host)) = authority.rsplit_once('@') {
            return format!("{scheme}://{host}{path}");
        }
        return url.to_string();
    }
    url.to_string()
}

/// User information (`scheme://user[:password]@`) anywhere in `text`
/// removed, so a line git printed about a remote never carries a credential
/// embedded in its URL.
pub fn redact_urls_in(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let authority_end =
            tail.find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"');
        let authority = &tail[..authority_end.unwrap_or(tail.len())];
        match authority.rfind('@') {
            Some(user_end) => rest = &tail[user_end + 1..],
            None => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// Whether `url` is a repository URL `land` may fetch from: `https://`,
/// `http://` (a local test server), `ssh://`, `git://`, `file://`, the scp-like
/// `user@host:path`, or an absolute local path. Transport helpers
/// (`ext::…`, `fd::…`) and anything starting with `-` are refused, so a URL
/// read from the API can never become a command or an option.
pub fn is_fetchable_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') || url.chars().any(char::is_control) {
        return false;
    }
    if let Some((scheme, _)) = url.split_once("://") {
        return matches!(scheme, "https" | "http" | "ssh" | "git" | "file");
    }
    if url.starts_with('/') {
        return true;
    }
    matches!(split_url(url), Spelling::Network { .. }) && !url.contains("::")
}

enum Spelling<'a> {
    Network { host: &'a str, path: &'a str },
    Local(&'a str),
}

fn split_url(url: &str) -> Spelling<'_> {
    if let Some((scheme, rest)) = url.split_once("://") {
        if scheme == "file" {
            return Spelling::Local(rest);
        }
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let (authority, path) = rest.split_at(authority_end);
        let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        let host = host.split(':').next().unwrap_or(host);
        return Spelling::Network {
            host,
            path: path.trim_start_matches('/'),
        };
    }
    // The scp-like syntax `[user@]host:path`: a colon before any slash.
    if let Some(colon) = url.find(':') {
        let slash = url.find('/').unwrap_or(usize::MAX);
        if colon < slash {
            let authority = &url[..colon];
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            return Spelling::Network {
                host,
                path: url[colon + 1..].trim_start_matches('/'),
            };
        }
    }
    Spelling::Local(url)
}

fn strip_repo_suffix(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    path.strip_suffix(".git").unwrap_or(path).trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_repository_in_every_spelling_has_one_identity() {
        let spellings = [
            "https://github.com/Metacraft-Labs/Reprobuild",
            "https://github.com/metacraft-labs/reprobuild.git",
            "https://user:secret@github.com/metacraft-labs/reprobuild.git/",
            "ssh://git@github.com:22/metacraft-labs/reprobuild.git",
            "git@github.com:metacraft-labs/reprobuild.git",
            "github.com:metacraft-labs/reprobuild",
        ];
        for url in spellings {
            assert_eq!(
                repo_identity(url),
                "github.com/metacraft-labs/reprobuild",
                "{url}"
            );
            assert_eq!(repo_name(url).as_deref(), Some("reprobuild"), "{url}");
        }
        assert_ne!(
            repo_identity("https://github.com/org/a"),
            repo_identity("https://gitlab.com/org/a")
        );
        assert_eq!(
            repo_identity("file:///tmp/T/A.git"),
            repo_identity("/tmp/T/A.git/")
        );
        assert_ne!(
            repo_identity("/tmp/T/A.git"),
            repo_identity("/tmp/T/a.git"),
            "a local path keeps its case"
        );
        assert_eq!(repo_name("/srv/git/io-mon.git").as_deref(), Some("io-mon"));
        assert_eq!(repo_name("https://host/"), None);
    }

    #[test]
    fn user_information_is_removed() {
        assert_eq!(
            redact_url("https://x:ghp_secret@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(redact_url("/tmp/r.git"), "/tmp/r.git");
        assert_eq!(
            redact_urls_in("error: failed to push some refs to 'https://u:p@h/o/r'"),
            "error: failed to push some refs to 'https://h/o/r'"
        );
        assert_eq!(
            redact_urls_in("To https://h/a and https://t@h/b done"),
            "To https://h/a and https://h/b done"
        );
    }

    #[test]
    fn only_repository_urls_are_fetchable() {
        for ok in [
            "https://github.com/o/r",
            "ssh://git@h/o/r",
            "git@github.com:o/r.git",
            "file:///tmp/r.git",
            "/tmp/r.git",
        ] {
            assert!(is_fetchable_url(ok), "{ok}");
        }
        for bad in [
            "ext::sh -c touch% /tmp/pwned",
            "fd::3",
            "--upload-pack=touch /tmp/x",
            "relative/path",
            "",
            "https://h/o\n/r",
        ] {
            assert!(!is_fetchable_url(bad), "{bad}");
        }
    }
}
