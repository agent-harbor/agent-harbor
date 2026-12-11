// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Git operations of the plain Git adapter, through the `git` CLI.
//!
//! Every command runs with argv only (no shell), with `--` before
//! user-supplied repository URLs, and without inherited `GIT_*` variables that
//! would redirect it to another repository or make it write traces. Interactive credential prompts
//! are disabled: a materializer runs unattended.
//!
//! A repository URL may embed a credential (`https://user:token@host/…`). No
//! error this module returns carries it: every message that can hold a URL
//! passes through [`redact_userinfo`] (#664).

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Stdio};

/// Variables that point Git at a repository other than the one named.
const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Run `git -C dir args…` and return its trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for variable in REDIRECTING_VARIABLES {
        command.env_remove(variable);
    }
    // Git's traces repeat URLs and, with `GIT_TRACE_CURL` or
    // `GIT_CURL_VERBOSE`, HTTP headers such as `Authorization` (base64,
    // which `redact_userinfo` cannot recognise), to the stderr that becomes
    // the error or to a file: none is inherited (#664).
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(writes_traces) {
            command.env_remove(&name);
        }
    }
    let output = command
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        // The arguments name the repository URL, and Git's stderr may repeat
        // it, with or without its scheme (or the URL an `insteadOf` rewrote
        // it to): neither reaches the error with its user information (#664).
        return Err(redact_userinfo(
            &format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            args,
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether the environment variable `name` makes Git write traces
/// (`GIT_TRACE`, `GIT_TRACE_CURL`, `GIT_TRACE2_EVENT`, … and
/// `GIT_CURL_VERBOSE`, <https://git-scm.com/docs/git#_debugging>).
fn writes_traces(name: &str) -> bool {
    name.starts_with("GIT_TRACE") || name == "GIT_CURL_VERBOSE"
}

/// `text` with the user information (`user[:password]@`, RFC 3986
/// § 3.2.1, <https://www.rfc-editor.org/rfc/rfc3986#section-3.2.1>) of every
/// URL it quotes, and of every URL of `urls`, removed wherever it appears,
/// and the rest kept: `https://user:token@host/repo` becomes
/// `https://host/repo`.
///
/// A repository URL, as a membership file or a request writes it, may embed a
/// credential, and Git's own messages may repeat it. This is the one
/// redaction of the adapter (#664): every error and log line that can carry a
/// URL passes through it. `urls` are the URLs the failing operation was
/// given: their user information is removed even where the message repeats
/// it without the `scheme://` before it, as Git does for `git://`
/// (`unable to look up user:password@host`) and ssh does for `ssh://`
/// (`user:password@host: Permission denied`).
///
/// A quoted URL is the text after `scheme://` up to the next whitespace;
/// extra slashes after `://` are skipped, as curl skips them. Its authority
/// ends at the first `/`, `?` or `#`, and its user information is everything
/// before the authority's **last** `@`. An authority without `@` that is not
/// a plain `host[:port]` (`user:pass` of `https://user:pass/word@host/…`)
/// means an unencoded `/`, `?` or `#` in a password: the user information
/// then runs to the URL's last `@`. When the user information holds a
/// password of four characters or more, that password is also removed on
/// its own, as written and percent-decoded, whole and cut at its first `/`:
/// Git hands an `ssh://` URL's authority to ssh decoded and cut there. The
/// user information goes percent-decoded too.
///
/// What it cannot tell from a host, and keeps: the user information of a URL
/// whose password holds an unencoded `/` after nothing but digits
/// (`https://user:12/34@host/…` reads as `host:port/path`) or whose user name
/// holds one (`https://to/ken@host/…`), and Git's scp-like `user@host:path`,
/// which holds no password. The price of the rules above is that text glued
/// to a URL without a path, such as `https://host,a@b`, loses what precedes
/// its `@` too.
pub fn redact_userinfo(text: &str, urls: &[&str]) -> String {
    let given = urls.iter().filter_map(|url| url.split_once("://")).map(|(_, rest)| rest);
    let quoted = text.match_indices("://").map(|(at, separator)| {
        let tail = &text[at + separator.len()..];
        &tail[..tail.find(char::is_whitespace).unwrap_or(tail.len())]
    });
    let mut fragments: Vec<String> = given.chain(quoted).flat_map(credential_fragments).collect();
    // The longest first, so `user:password@` goes whole before `password`.
    fragments.sort_by_key(|fragment| std::cmp::Reverse(fragment.len()));
    fragments.iter().fold(text.to_string(), |redacted, fragment| {
        redacted.replace(fragment.as_str(), "")
    })
}

/// The shortest password [`redact_userinfo`] removes on its own, outside its
/// `user:password@`: removing a shorter one wherever it appears would cut
/// words of the message apart (`p` of `https`).
const SHORTEST_REMOVED_PASSWORD: usize = 4;

/// What of the user information of the URL whose text after `scheme://` is
/// `after_scheme` must not reach a message (see [`redact_userinfo`]).
fn credential_fragments(after_scheme: &str) -> Vec<String> {
    let Some(range) = userinfo_range(after_scheme) else {
        return Vec::new();
    };
    let userinfo = &after_scheme[range];
    // Git hands an `ssh://` authority to ssh percent-decoded: a token
    // written encoded as the user name reaches ssh's refusal decoded.
    let mut fragments = vec![userinfo.to_string(), percent_decoded(userinfo)];
    // `userinfo` ends with its `@`.
    if let Some((_, password)) = userinfo[..userinfo.len() - 1].split_once(':') {
        for whole in [password.to_string(), percent_decoded(password)] {
            fragments.extend(whole.split_once('/').map(|(cut, _)| cut.to_string()));
            fragments.push(whole);
        }
        fragments.retain(|fragment| {
            fragment.ends_with('@') || fragment.len() >= SHORTEST_REMOVED_PASSWORD
        });
    }
    fragments
}

/// The byte range of the user information, with its `@`, in `after_scheme`,
/// the text of a URL after its `scheme://` (see [`redact_userinfo`]).
fn userinfo_range(after_scheme: &str) -> Option<std::ops::Range<usize>> {
    let start = after_scheme.len() - after_scheme.trim_start_matches('/').len();
    let rest = &after_scheme[start..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let end = match authority.rfind('@') {
        Some(at) => at,
        None if is_host_and_port(authority) => return None,
        None => rest.rfind('@')?,
    };
    Some(start..start + end + 1)
}

/// Whether `authority`, which holds no `@`, is a plain `host`, `host:port`,
/// `[address]` or `[address]:port` (RFC 3986 § 3.2.2-3.2.3); `user:pass`
/// is not.
fn is_host_and_port(authority: &str) -> bool {
    let port = match authority.strip_prefix('[') {
        Some(literal) => match literal.split_once(']') {
            Some((_, "")) => return true,
            Some((_, after)) => after.strip_prefix(':'),
            None => None,
        },
        None => match authority.split_once(':') {
            Some((_, port)) => Some(port),
            None => return true,
        },
    };
    port.is_some_and(|port| port.bytes().all(|b| b.is_ascii_digit()))
}

/// `text` with its `%XX` escapes decoded (RFC 3986 § 2.1), or `text` as it
/// is when the result is not UTF-8.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_string())
}

/// Whether `text` is a full SHA-1 or SHA-256 object ID.
pub fn is_full_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

/// Fetch `revision` of `url` into the bare cache repository `bare` (created
/// when absent) and return the commit it names. The commit is kept reachable
/// under `refs/ah/pins/`, so a later materialization finds it in the cache.
pub fn fetch_pin(bare: &Path, url: &str, revision: &str) -> Result<String, String> {
    if revision.starts_with('-') || url.starts_with('-') {
        return Err("a URL or revision may not start with '-'".to_string());
    }
    if !bare.join("HEAD").is_file() {
        let parent = bare.parent().ok_or("the cache repository has no parent")?;
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        git(
            parent,
            &["init", "--quiet", "--bare", &bare.display().to_string()],
        )?;
    }
    let temporary = format!("refs/ah/fetch/{}", unique_suffix());
    let refspec = format!("+{revision}:{temporary}");
    let fetched = git(
        bare,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            url,
            &refspec,
        ],
    );
    let commit = match fetched {
        Ok(_) => {
            let commit = git(
                bare,
                &["rev-parse", "--verify", &format!("{temporary}^{{commit}}")],
            );
            let _ = git(bare, &["update-ref", "-d", &temporary]);
            commit?
        }
        // A commit the remote does not advertise: fetch its branches and tags
        // and look for it there.
        Err(error) if is_full_object_id(revision) => {
            git(
                bare,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    url,
                    "+refs/heads/*:refs/ah/all/heads/*",
                    "+refs/tags/*:refs/ah/all/tags/*",
                ],
            )
            .map_err(|all| format!("{error}; then {all}"))?;
            git(
                bare,
                &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
            )
            .map_err(|_| {
                redact_userinfo(
                    &format!("commit {revision} is not reachable from {url}"),
                    &[url],
                )
            })?
        }
        Err(error) => return Err(error),
    };
    git(
        bare,
        &["update-ref", &format!("refs/ah/pins/{commit}"), &commit],
    )?;
    Ok(commit)
}

/// The content of `path` at `commit` in `repo`.
pub fn show_file(repo: &Path, commit: &str, path: &str) -> Result<String, String> {
    git(repo, &["show", &format!("{commit}:{path}")])
}

/// Clone `url` to `target` (self-contained: no alternates, no hard links) and
/// check out `commit`, detached.
pub fn clone_at(url: &str, commit: &str, target: &Path) -> Result<(), String> {
    if url.starts_with('-') {
        return Err("a URL may not start with '-'".to_string());
    }
    if !is_full_object_id(commit) {
        return Err(format!("{commit} is not a full commit ID"));
    }
    let parent = target.parent().ok_or("the clone target has no parent")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    git(
        parent,
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            "--no-hardlinks",
            "--",
            url,
            &target.display().to_string(),
        ],
    )?;
    if git(target, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_err() {
        // This fetch names the remote `origin`, not its URL, so its error
        // is redacted with the URL the clone was given: ssh's refusal
        // repeats the user information without the scheme (#664).
        git(target, &["fetch", "--quiet", "--no-tags", "origin", commit])
            .map_err(|e| redact_userinfo(&e, &[url]))?;
    }
    git(
        target,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--detach",
            commit,
        ],
    )?;
    Ok(())
}

/// `HEAD` and `HEAD^{tree}` of the repository at `dir`.
pub fn head_and_tree(dir: &Path) -> Result<(String, String), String> {
    let text = git(dir, &["rev-parse", "HEAD", "HEAD^{tree}"])?;
    let mut lines = text.lines();
    match (lines.next(), lines.next()) {
        (Some(head), Some(tree)) => Ok((head.to_string(), tree.to_string())),
        _ => Err(format!("unexpected git rev-parse output {text:?}")),
    }
}

/// The branch the remote's `HEAD` names (`git ls-remote --symref <url> HEAD`
/// prints `ref: refs/heads/<branch>\tHEAD`), or `None` when the remote's
/// `HEAD` is detached or absent.
/// <https://git-scm.com/docs/git-ls-remote#Documentation/git-ls-remote.txt---symref>
pub fn remote_head_branch(dir: &Path, url: &str) -> Result<Option<String>, String> {
    if url.starts_with('-') {
        return Err("a URL may not start with '-'".to_string());
    }
    let listing = git(dir, &["ls-remote", "--symref", "--", url, "HEAD"])?;
    Ok(listing.lines().find_map(|line| {
        let (target, name) = line.strip_prefix("ref: ")?.split_once('\t')?;
        (name == "HEAD").then(|| target.strip_prefix("refs/heads/").map(str::to_string))?
    }))
}

/// Whether the remote has the branch `refs/heads/<branch>`. `ls-remote`
/// matches patterns against the tail of each ref, so the listing is filtered
/// for the exact ref.
pub fn remote_has_branch(dir: &Path, url: &str, branch: &str) -> Result<bool, String> {
    if url.starts_with('-') {
        return Err("a URL may not start with '-'".to_string());
    }
    let reference = format!("refs/heads/{branch}");
    let listing = git(dir, &["ls-remote", "--heads", "--", url, &reference])?;
    Ok(listing
        .lines()
        .any(|line| line.split_once('\t').is_some_and(|(_, name)| name == reference)))
}

/// Every directory of `commit`'s tree in `repo`, relative to its root and
/// `/`-separated (`git ls-tree -r -d --name-only -z`,
/// <https://git-scm.com/docs/git-ls-tree>). Path-prefix selections are
/// checked against this list (`specs/Workspace-Repositories.md`
/// § "Path-prefix selections").
pub fn tree_directories(repo: &Path, commit: &str) -> Result<Vec<String>, String> {
    let listing = git(repo, &["ls-tree", "-r", "-d", "--name-only", "-z", commit])?;
    let mut directories: Vec<String> = listing
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    directories.sort();
    Ok(directories)
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None: [`redact_userinfo`] is a pure function of its arguments. Its use
    //! on every failing path is tested end to end in
    //! `tests/url_userinfo_redaction.rs`.

    use super::redact_userinfo;

    /// #664: the user information of a URL is removed whole, whatever it
    /// holds, and the scheme, host, port and path are kept.
    #[test]
    fn redaction_strips_the_userinfo_and_keeps_the_rest_of_the_url() {
        for (url, expected) in [
            ("https://user:secret@host/repo", "https://host/repo"),
            // A token as the user name, and an empty password.
            ("https://secret@host/repo", "https://host/repo"),
            ("https://user:@host/repo", "https://host/repo"),
            (
                "https://user:se%40cret@host:8443/org/repo.git",
                "https://host:8443/org/repo.git",
            ),
            // Unencoded `@`, `?`, `#`, `/` and quotes do not end the user
            // information early: the last `@` before the host does.
            ("https://user:se@cr@et@host/repo", "https://host/repo"),
            ("https://user:s?e#c'r\"et@host/repo", "https://host/repo"),
            ("https://user:secret/x@host/repo", "https://host/repo"),
            ("https://user:secret?x@host/repo", "https://host/repo"),
            ("https://user:secret#x@host/repo", "https://host/repo"),
            // Extra slashes, which curl skips.
            ("https:///user:secret@host/repo", "https:///host/repo"),
            // An `@` in the query of a URL with user information.
            (
                "https://user:secret@host/repo?ref=a@b",
                "https://host/repo?ref=a@b",
            ),
            ("https://u:token@h?x=a@b", "https://h?x=a@b"),
            ("ssh://git@host:22/repo", "ssh://host:22/repo"),
            (
                "http://user:secret@[::1]:8080/repo",
                "http://[::1]:8080/repo",
            ),
            ("https://user:secret@host", "https://host"),
            ("https://usér:sécret@hôst/répo", "https://hôst/répo"),
            ("file://user:secret@/srv/repo.git", "file:///srv/repo.git"),
            // The documented price of the rules: text glued to a URL without
            // a path loses what precedes its `@`.
            ("https://host,a@b", "https://b"),
        ] {
            assert_eq!(redact_userinfo(url, &[]), expected, "{url}");
            assert_eq!(redact_userinfo(url, &[url]), expected, "{url} (given)");
            // Redacting twice changes nothing more.
            assert_eq!(redact_userinfo(expected, &[]), expected, "{expected}");
        }
    }

    /// Text without user information is returned as it is: a URL without
    /// it, an `@` in a URL's path or query, Git's scp-like syntax (which
    /// holds no password) and plain text.
    #[test]
    fn redaction_keeps_text_without_userinfo() {
        for text in [
            "https://host/repo",
            "https://host/org/repo@v1.git",
            "https://host:8443/org/repo@v1.git",
            "http://[::1]/a@b",
            "https://host?q=a@b",
            "file:///srv/a@b/repo.git",
            "git@host:org/repo.git",
            "mail user@example.invalid, then ://",
            "",
            "café ://",
        ] {
            assert_eq!(redact_userinfo(text, &[]), text);
            assert_eq!(redact_userinfo(text, &[text]), text);
        }
    }

    /// In a message, every URL loses its user information, whether bare,
    /// quoted by Git or quoted by `{:?}`, and the rest of the message stays.
    #[test]
    fn redaction_covers_every_url_of_a_message() {
        assert_eq!(
            redact_userinfo(
                "git fetch -- https://user:secret@host/repo +main:refs/ah/fetch/1 failed: \
                 fatal: unable to access 'https://user:secret@host/repo/': refused; \
                 then \"http://bot:token@mirror\" and ssh://git@host:22/r",
                &[],
            ),
            "git fetch -- https://host/repo +main:refs/ah/fetch/1 failed: \
             fatal: unable to access 'https://host/repo/': refused; \
             then \"http://mirror\" and ssh://host:22/r"
        );
    }

    /// The user information of a given URL goes wherever the message repeats
    /// it without its scheme (Git for `git://`, ssh for `ssh://`), cut at an
    /// unencoded `/` or percent-decoded, as Git hands it to ssh; so does that
    /// of a URL the message quotes. A password shorter than four characters
    /// is removed only with its `user:`.
    #[test]
    fn redaction_follows_the_userinfo_of_a_given_url_without_its_scheme() {
        for (text, url, expected) in [
            (
                "fatal: unable to look up user:secret@host (port 9418)",
                "git://user:secret@host/repo",
                "fatal: unable to look up host (port 9418)",
            ),
            (
                "user:secret@host:2222: Permission denied (publickey).",
                "ssh://user:secret@host:2222/repo",
                "host:2222: Permission denied (publickey).",
            ),
            (
                "user:secret: Permission denied (publickey).",
                "ssh://user:secret/x@host/repo",
                "user:: Permission denied (publickey).",
            ),
            (
                "user:se@cr: Permission denied (publickey).",
                "ssh://user:se%40cr%2Fet@host/repo",
                "user:: Permission denied (publickey).",
            ),
            (
                "secret@host: Permission denied (publickey).",
                "ssh://se%63ret@host/repo",
                "host: Permission denied (publickey).",
            ),
            (
                "git fetch -- https://user:secret x@host/repo failed",
                "https://user:secret x@host/repo",
                "git fetch -- https://host/repo failed",
            ),
            (
                "could not read Password for 'https://secret@host': prompts disabled",
                "https://secret@host/repo",
                "could not read Password for 'https://host': prompts disabled",
            ),
            (
                "https://u:p@h/r: http failed for u:p@h",
                "https://u:p@h/r",
                "https://h/r: http failed for h",
            ),
        ] {
            assert_eq!(redact_userinfo(text, &[url]), expected, "{text}");
        }
        // A URL the message quotes counts as given.
        assert_eq!(
            redact_userinfo(
                "ssh://user:secret@host/repo: user:secret@host: Permission denied",
                &[],
            ),
            "ssh://host/repo: host: Permission denied"
        );
    }
}
