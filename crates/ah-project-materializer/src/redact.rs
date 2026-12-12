// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The user information of URLs, removed from text (SEC-664).
//!
//! A repository URL, as a membership file, a Reprobuild repo fragment or a
//! request writes it, may embed a credential (`https://user:token@host/…`).
//! No message or log line that quotes such a URL may carry it.
//! [`redact_userinfo`] is the one redaction that the protocol's adapter side
//! ([`crate::adapter`]), the credential broker ([`crate::credentials`]) and
//! the adapters built on this crate pass such text through, each with the
//! URLs it was given ([`url_strings`]).
//!
//! It is SEC-664's redaction of the Git materializer's paths, unchanged, kept
//! in the crate every adapter and the preparer depend on: the protocol
//! boundary and the credential broker sit below `ah-git-materializer` and
//! cannot call into it.

use serde_json::Value;

/// `text` with the user information (`user[:password]@`, RFC 3986
/// § 3.2.1, <https://www.rfc-editor.org/rfc/rfc3986#section-3.2.1>) of every
/// URL it quotes, and of every URL of `urls`, removed wherever it appears,
/// and the rest kept: `https://user:token@host/repo` becomes
/// `https://host/repo`.
///
/// A repository URL, as a membership file or a request writes it, may embed a
/// credential, and Git's own messages may repeat it. This is the one
/// redaction of the adapter (SEC-664): every error and log line that can
/// carry a URL passes through it. `urls` are the URLs the failing operation
/// was given: their user information is removed even where the message
/// repeats it without the `scheme://` before it, as Git does for `git://`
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

/// Every string of `value`, object keys included, that holds `://`: the URLs
/// a request or a configuration gives an operation, as [`redact_userinfo`]
/// takes them. Only a given URL loses its user information where a message
/// cuts it at a space in its password (`https://user:pass word@host/…`) or
/// repeats it without its scheme (`user:pass@host: Permission denied`).
pub fn url_strings(value: &Value) -> Vec<&str> {
    let mut found = Vec::new();
    // Depth first without recursion: a request's nesting is the sender's.
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) => found.push(text.as_str()),
            Value::Array(items) => pending.extend(items),
            Value::Object(fields) => {
                for (key, field) in fields {
                    found.push(key.as_str());
                    pending.push(field);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    found.retain(|text| text.contains("://"));
    found.sort_unstable();
    found.dedup();
    found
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

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None: [`redact_userinfo`] is a pure function of its arguments. Its use
    //! at the protocol boundary and in the credential broker is tested end to
    //! end in `tests/url_userinfo_redaction.rs`.

    use super::{redact_userinfo, url_strings};
    use serde_json::json;

    /// SEC-664: the user information of a URL is removed whole, whatever it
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

    /// The URLs a document gives are its strings, keys included and at any
    /// depth, that hold `://`, once each; other strings are not URLs.
    #[test]
    fn url_strings_are_every_string_of_a_document_that_quotes_a_url() {
        let document = json!({
            "source": { "repository": "ssh://user:secret@host/repo", "revision": "main" },
            "repositories": [
                { "url": "https://user:secret word@host/a" },
                { "url": "ssh://user:secret@host/repo" },
                [["file:///srv/b.git"]],
            ],
            "by url": { "git://user:secret@host/c": 1 },
            "plain": "user:secret@host",
            "count": 2,
            "flag": true,
            "none": null,
        });
        assert_eq!(
            url_strings(&document),
            [
                "file:///srv/b.git",
                "git://user:secret@host/c",
                "https://user:secret word@host/a",
                "ssh://user:secret@host/repo",
            ]
        );
        assert!(url_strings(&json!("no url here")).is_empty());
        assert_eq!(url_strings(&json!("https://host/r")), ["https://host/r"]);
    }
}
