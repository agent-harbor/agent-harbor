// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The request target of every request the client sends: a typed call's
//! path and query built from a template ([`ApiPath`], [`api_path!`]), and a
//! caller's raw path confined to the client's own server
//! ([`path_url_on`]).
//!
//! Two defects motivated this module (audit-mgr #695 and #696):
//!
//! - **#695**: typed calls put ids and query values into the request path
//!   unencoded, so an id holding path syntax (`a/b`, `..`, `x?y=1`,
//!   `%2e%2e`) reached a different route of the server, with the same
//!   credential. Every value now goes through [`ApiPath`], which
//!   percent-encodes it ([`PATH_SEGMENT`], [`QUERY_COMPONENT`]) into the one
//!   segment or query value its template gives it, and refuses a value the
//!   URL standard would resolve as a dot segment.
//! - **#696**: the generic calls (`get_json`, `post_json`, ...) sent the
//!   credential to any absolute URL passed as their path. A raw path is now
//!   refused unless it is a path on the configured server ([`path_url_on`]).

use std::fmt::Display;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use url::Url;

use crate::error::{RestClientError, RestClientResult};

/// The bytes of one path segment that pass through unencoded: RFC 3986
/// `unreserved` (ALPHA / DIGIT / `-` / `.` / `_` / `~`,
/// <https://www.rfc-editor.org/rfc/rfc3986#section-2.3>). Every other byte is
/// percent-encoded, among them `/`, `\` (which the URL standard reads as `/`
/// in an `http(s)` path, <https://url.spec.whatwg.org/#path-state>), `?`,
/// `#`, `;` and `%` (so `%2e%2e` stays four literal characters instead of
/// decoding to `..`), and every non-ASCII byte.
pub(crate) const PATH_SEGMENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// The bytes of one query key or value that pass through unencoded: the same
/// unreserved set as [`PATH_SEGMENT`], so `&`, `=`, `+`, `#`, `%` and spaces
/// stay inside the value and cannot add or change a parameter. A server's
/// `application/x-www-form-urlencoded` parser
/// (<https://url.spec.whatwg.org/#urlencoded-parsing>) decodes the result to
/// the original value.
pub(crate) const QUERY_COMPONENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// The placeholder of one value: a whole path segment (or part of one) in
/// the path, one key's value in the query.
const VALUE: &str = "{}";

/// The placeholder of a relative file path in the path: `/`-separated
/// segments, each encoded on its own ([`push_file_path`]).
const FILE_PATH: &str = "{*}";

/// A refusal made before anything is sent. The message never echoes the
/// value: a path can carry an id or a file name a caller did not mean to log.
fn refused(why: &str) -> RestClientError {
    RestClientError::UnexpectedResponse(why.to_string())
}

/// The path and query of one typed call, relative to the server's origin.
///
/// The only way a typed call names its route: the fixed text is the crate's
/// own template, and every value in it was percent-encoded by
/// [`Self::from_template`], [`Self::query`] or [`Self::query_params`], so a
/// value can fill only the one segment or query value its template gives
/// it (#695).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApiPath {
    /// The absolute path, every value in it encoded: `/api/v1/tasks/a%2Fb`.
    path: String,
    /// The query without its `?`, every key and value encoded; empty when
    /// there is none.
    query: String,
}

/// [`ApiPath::from_template`] with the values given inline:
/// `api_path!("/api/v1/sessions/{}/events?after={}", session_id, after)`.
///
/// Each value is anything [`Display`]; it is encoded, never interpolated
/// verbatim.
macro_rules! api_path {
    ($template:expr $(, $value:expr)* $(,)?) => {
        $crate::client::request_path::ApiPath::from_template(
            $template,
            &[$(&$value as &dyn ::std::fmt::Display),*],
        )
    };
}
pub(crate) use api_path;

impl ApiPath {
    /// `template` with each placeholder replaced by the next of `values`,
    /// encoded:
    ///
    /// - `{}` in the path: one segment (or the part of one the template
    ///   leaves to it), encoded with [`PATH_SEGMENT`]. A value that is empty,
    ///   `.` or `..` is refused: the URL standard resolves the last two as dot
    ///   segments (<https://url.spec.whatwg.org/#double-dot-path-segment>),
    ///   and an empty one names another route (`/api/v1/tasks/`).
    /// - `{*}` in the path: a relative file path ([`push_file_path`]).
    /// - `{}` in the query (after the template's `?`): one value, encoded
    ///   with [`QUERY_COMPONENT`]; it may be empty.
    ///
    /// `template` must start with `/` and holds no other `{`; it and
    /// `values` must agree in number. A mismatch is a bug in this crate and
    /// is refused like a bad value, before anything is sent.
    pub(crate) fn from_template(
        template: &'static str,
        values: &[&dyn Display],
    ) -> RestClientResult<Self> {
        if !template.starts_with('/') {
            return Err(refused("a request path template must be absolute"));
        }
        let (path_template, query_template) = match template.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (template, None),
        };
        let mut values = values.iter().map(|value| value.to_string());
        let mut path = String::with_capacity(path_template.len());
        let mut rest = path_template;
        while let Some(at) = rest.find('{') {
            path.push_str(&rest[..at]);
            rest = &rest[at..];
            let value = values.next().ok_or_else(|| {
                refused("a request path template has more placeholders than values")
            })?;
            if let Some(tail) = rest.strip_prefix(FILE_PATH) {
                push_file_path(&mut path, &value)?;
                rest = tail;
            } else if let Some(tail) = rest.strip_prefix(VALUE) {
                push_segment(&mut path, &value)?;
                rest = tail;
            } else {
                return Err(refused(
                    "a request path template holds an unknown placeholder",
                ));
            }
        }
        path.push_str(rest);

        let mut query = String::new();
        if let Some(mut rest) = query_template {
            while let Some(at) = rest.find('{') {
                query.push_str(&rest[..at]);
                rest = &rest[at..];
                let Some(tail) = rest.strip_prefix(VALUE) else {
                    return Err(refused(
                        "a request query template holds an unknown placeholder",
                    ));
                };
                let value = values.next().ok_or_else(|| {
                    refused("a request path template has more placeholders than values")
                })?;
                query.extend(utf8_percent_encode(&value, QUERY_COMPONENT));
                rest = tail;
            }
            query.push_str(rest);
        }
        if values.next().is_some() {
            return Err(refused(
                "a request path template has more values than placeholders",
            ));
        }
        Ok(Self { path, query })
    }

    /// This path with `key=value` appended to its query, both encoded with
    /// [`QUERY_COMPONENT`].
    #[must_use]
    pub(crate) fn query(mut self, key: &str, value: impl Display) -> Self {
        if !self.query.is_empty() {
            self.query.push('&');
        }
        self.query.extend(utf8_percent_encode(key, QUERY_COMPONENT));
        self.query.push('=');
        self.query.extend(utf8_percent_encode(&value.to_string(), QUERY_COMPONENT));
        self
    }

    /// [`Self::query`] when `value` is `Some`; this path unchanged otherwise.
    #[must_use]
    pub(crate) fn query_opt(self, key: &str, value: Option<impl Display>) -> Self {
        match value {
            Some(value) => self.query(key, value),
            None => self,
        }
    }

    /// This path with each field of `params` (a struct serialized to a JSON
    /// object) appended to its query through [`Self::query`], in the order
    /// the JSON object yields them (by key, unless `serde_json`'s
    /// `preserve_order` is enabled). A `null` field is left out; a string, number or bool
    /// is its plain text; any other value is its JSON text. Nothing is added
    /// when `params` is not an object.
    #[must_use]
    pub(crate) fn query_params<T: serde::Serialize + ?Sized>(mut self, params: &T) -> Self {
        if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(params) {
            for (key, value) in map {
                let text = match value {
                    serde_json::Value::Null => continue,
                    serde_json::Value::String(text) => text,
                    serde_json::Value::Number(number) => number.to_string(),
                    serde_json::Value::Bool(flag) => flag.to_string(),
                    other => other.to_string(),
                };
                self = self.query(&key, text);
            }
        }
        self
    }

    /// The path, without the query.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// The URL of this path and query on `base`'s origin. The path is
    /// absolute, so it replaces `base`'s path, as every typed call always
    /// resolved. The origin is checked again although the encoding already
    /// keeps it: the credential is presented only there (#696).
    pub(crate) fn url_on(&self, base: &Url) -> RestClientResult<Url> {
        let mut url = base.join(&self.path)?;
        url.set_query((!self.query.is_empty()).then_some(self.query.as_str()));
        url.set_fragment(None);
        if url.origin() != base.origin() {
            return Err(refused("the request path names another server"));
        }
        Ok(url)
    }
}

impl std::fmt::Display for ApiPath {
    /// `path?query`, or the path alone without a query.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.path)?;
        if !self.query.is_empty() {
            write!(f, "?{}", self.query)?;
        }
        Ok(())
    }
}

/// Append `value` to `out` as (part of) one path segment, refusing a value
/// that is empty, `.` or `..` ([`ApiPath::from_template`]).
fn push_segment(out: &mut String, value: &str) -> RestClientResult<()> {
    if value.is_empty() || value == "." || value == ".." {
        return Err(refused("a request path value is empty or a dot segment"));
    }
    out.extend(utf8_percent_encode(value, PATH_SEGMENT));
    Ok(())
}

/// Append the relative file path `value` to `out`: its `/`-separated
/// segments, each encoded with [`PATH_SEGMENT`] and joined by `/`.
///
/// Dot segments are resolved here exactly as the URL standard would resolve
/// them after the request path was built (`./a` is `a`, `a/../b` is `b`), so
/// a path that stays inside the file tree reaches the server unchanged from
/// before. A `..` that would climb above the file path's start is refused:
/// it would move the request onto another route of the server
/// (`files/../../../tasks/x`). Empty segments (a leading `/`, `a//b`) are
/// kept, as the URL standard keeps them.
fn push_file_path(out: &mut String, value: &str) -> RestClientResult<()> {
    let mut segments: Vec<String> = Vec::new();
    let mut parts = value.split('/').peekable();
    while let Some(part) = parts.next() {
        match part {
            "." => {
                // A final `.` keeps the directory form (`a/.` is `a/`).
                if parts.peek().is_none() {
                    segments.push(String::new());
                }
            }
            ".." => {
                if segments.pop().is_none() {
                    return Err(refused("a request file path climbs above its start"));
                }
                if parts.peek().is_none() {
                    segments.push(String::new());
                }
            }
            part => segments.push(utf8_percent_encode(part, PATH_SEGMENT).to_string()),
        }
    }
    out.push_str(&segments.join("/"));
    Ok(())
}

/// `path`, a request path a caller built itself (the generic `get_json`,
/// `post_json`, ... calls), resolved against `base`, refused before anything
/// is sent unless it is a path on `base`'s server (#696):
///
/// - a URL is refused: anything with a scheme (`https://other/x`,
///   `http:x`) or an authority (`//other/x`, `\\other\x`), as the URL parser
///   would read it, that is after dropping leading and trailing C0 controls
///   and spaces and every tab and newline
///   (<https://url.spec.whatwg.org/#concept-basic-url-parser>);
/// - a dot segment (`..`, `.`, and their percent-encoded spellings `%2e%2e`,
///   `.%2E`, ...) is refused, so a value interpolated by the caller cannot
///   move the request onto another route;
/// - the resolved URL must keep `base`'s origin (scheme, host and port).
///
/// An absolute path (`/api/v1/...`) replaces `base`'s path and a relative one
/// resolves under it, as before.
pub(crate) fn path_url_on(base: &Url, path: &str) -> RestClientResult<Url> {
    let parsed: String = path
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if names_a_server(&parsed) {
        return Err(refused(
            "the request path is a URL; only a path on the configured server is accepted",
        ));
    }
    let path_part = parsed.split(['?', '#']).next().unwrap_or_default();
    if path_part.split(['/', '\\']).any(is_dot_segment) {
        return Err(refused("the request path holds a dot segment"));
    }
    let url = base.join(&parsed)?;
    if url.origin() != base.origin() {
        return Err(refused("the request path names another server"));
    }
    Ok(url)
}

/// Whether `input` (already stripped as the URL parser strips it) is a URL
/// rather than a path: it starts with a scheme (`ALPHA *( ALPHA / DIGIT /
/// "+" / "-" / "." ) ":"`, <https://url.spec.whatwg.org/#scheme-state>) or
/// with two slashes or backslashes in any mix (an authority,
/// <https://url.spec.whatwg.org/#special-authority-slashes-state>).
fn names_a_server(input: &str) -> bool {
    let bytes = input.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\') {
        return true;
    }
    let Some(first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for byte in &bytes[1..] {
        match byte {
            b':' => return true,
            byte if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.') => {}
            _ => return false,
        }
    }
    false
}

/// Whether `segment` is `.` or `..`, in any of the spellings the URL
/// standard resolves as such (`%2e`, `.%2E`, `%2e%2e`, ...).
pub(crate) fn is_dot_segment(segment: &str) -> bool {
    let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
    decoded == "." || decoded == ".."
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://hub.example:8443/").unwrap()
    }

    #[test]
    fn values_fill_only_their_own_segment() {
        let cases = [
            ("a/b", "/api/v1/tasks/a%2Fb"),
            ("x?y=1", "/api/v1/tasks/x%3Fy%3D1"),
            ("%2e%2e", "/api/v1/tasks/%252e%252e"),
            ("a\\..\\b", "/api/v1/tasks/a%5C..%5Cb"),
            ("x#frag", "/api/v1/tasks/x%23frag"),
            ("sp ace;é", "/api/v1/tasks/sp%20ace%3B%C3%A9"),
            ("run-1.2_~", "/api/v1/tasks/run-1.2_~"),
        ];
        for (id, want) in cases {
            let path = api_path!("/api/v1/tasks/{}", id).unwrap();
            assert_eq!(path.path(), want, "id {id:?}");
            let url = path.url_on(&base()).unwrap();
            assert_eq!(url.path(), want, "id {id:?}");
            assert_eq!(url.query(), None, "id {id:?}");
            assert_eq!(url.origin(), base().origin());
        }
    }

    #[test]
    fn dot_and_empty_values_are_refused() {
        for id in ["", ".", ".."] {
            assert!(api_path!("/api/v1/tasks/{}", id).is_err(), "id {id:?}");
        }
    }

    #[test]
    fn query_values_stay_one_value() {
        let path = api_path!("/api/v1/sessions/{}/events?after={}", "s/1", "3&admin=1#x")
            .unwrap()
            .query("kinds", "a b+c")
            .query_opt("none", None::<&str>);
        assert_eq!(
            path.to_string(),
            "/api/v1/sessions/s%2F1/events?after=3%26admin%3D1%23x&kinds=a%20b%2Bc"
        );
        let url = path.url_on(&base()).unwrap();
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![
                ("after".to_string(), "3&admin=1#x".to_string()),
                ("kinds".to_string(), "a b+c".to_string()),
            ]
        );
    }

    #[test]
    fn query_params_encode_each_field() {
        #[derive(serde::Serialize)]
        struct Params {
            status: Option<String>,
            limit: Option<u32>,
            skipped: Option<String>,
        }
        let path = api_path!("/api/v1/sessions").unwrap().query_params(&Params {
            status: Some("a&b=c".to_string()),
            limit: Some(5),
            skipped: None,
        });
        let text = path.to_string();
        let (route, query) = text.split_once('?').expect("a query");
        assert_eq!(route, "/api/v1/sessions");
        let mut pairs: Vec<&str> = query.split('&').collect();
        pairs.sort_unstable();
        assert_eq!(pairs, ["limit=5", "status=a%26b%3Dc"]);
    }

    #[test]
    fn file_paths_keep_their_segments_and_never_climb_out() {
        let cases = [
            ("src/main.rs", "/api/v1/branches/b/files/src/main.rs"),
            ("./src/x y.rs", "/api/v1/branches/b/files/src/x%20y.rs"),
            ("a/../b?c", "/api/v1/branches/b/files/b%3Fc"),
            ("a/%2e%2e/b", "/api/v1/branches/b/files/a/%252e%252e/b"),
            ("a\\..\\..\\x", "/api/v1/branches/b/files/a%5C..%5C..%5Cx"),
            ("dir/.", "/api/v1/branches/b/files/dir/"),
        ];
        for (file, want) in cases {
            let path = api_path!("/api/v1/branches/{}/files/{*}", "b", file).unwrap();
            assert_eq!(path.path(), want, "file {file:?}");
            assert_eq!(path.url_on(&base()).unwrap().path(), want, "file {file:?}");
        }
        for file in ["..", "../tasks/x", "a/../../tasks/x"] {
            assert!(
                api_path!("/api/v1/branches/{}/files/{*}", "b", file).is_err(),
                "file {file:?}"
            );
        }
    }

    #[test]
    fn templates_and_values_must_agree() {
        assert!(api_path!("/api/v1/tasks/{}").is_err());
        assert!(api_path!("/api/v1/tasks", "extra").is_err());
        assert!(api_path!("api/v1/tasks").is_err());
        assert!(api_path!("/api/v1/tasks/{x}", "id").is_err());
    }

    #[test]
    fn raw_paths_must_be_paths_on_the_server() {
        for url in [
            "https://evil.example/x",
            "http://hub.example:8443/x",
            "https://hub.example:8443/api/v1/x",
            "//evil.example/x",
            "\\\\evil.example\\x",
            "/\\evil.example/x",
            " //evil.example/x",
            "\t//evil.example/x",
            "ht\ttp://evil.example/x",
            "https:evil.example",
            "mailto:x",
            "javascript:alert(1)",
        ] {
            assert!(path_url_on(&base(), url).is_err(), "{url:?}");
        }
        for dotted in [
            "/api/v1/../admin",
            "/api/v1/%2e%2e/admin",
            "/api/v1/.%2E/x",
            "a/./b",
        ] {
            assert!(path_url_on(&base(), dotted).is_err(), "{dotted:?}");
        }
        let url = path_url_on(&base(), "/api/v1/health?verbose=1").unwrap();
        assert_eq!(
            url.as_str(),
            "https://hub.example:8443/api/v1/health?verbose=1"
        );
        let relative = path_url_on(&Url::parse("https://hub.example/prefix/").unwrap(), "api/x");
        assert_eq!(
            relative.unwrap().as_str(),
            "https://hub.example/prefix/api/x"
        );
        assert!(
            path_url_on(&base(), "/a:b/c").is_ok(),
            "a colon after the first slash is a path"
        );
        // A route with a colon in it (ah-cli's account-limits batch).
        for colon in ["/api/v1/account-limits/observations:batch", "api/v1/x:y"] {
            let url = path_url_on(&base(), colon).expect(colon);
            assert_eq!(url.origin(), base().origin(), "{colon}");
        }
    }
}
