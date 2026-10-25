// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Target classifier for `ah session join` (Stage 1 — pure plumbing).
//!
//! [`classify_target`] disambiguates the single positional `<target>` a user
//! passes to `ah session join` into a [`JoinTarget`]: a WebUI permalink, an
//! `agent-harbor://` scheme link, a bare `<session_id>` reached with an explicit
//! `--token`/`--server`, or a bare local session name/id. It is **pure** — it
//! performs no I/O — so it is fully unit-testable. The command that consumes a
//! [`JoinTarget`] (opening the stream / joining the roster via the rest-client)
//! is wired in a later stage.

use ah_rest_api_contract::sharing::{
    PermalinkParseError, ShareMode, parse_ah_scheme_share, parse_permalink,
};

/// A classified `ah session join` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinTarget {
    /// A session on the local daemon, addressed by name or id.
    LocalSession {
        /// The session name or id the user typed.
        name_or_id: String,
    },
    /// A shared session reached through a capability token. `base_url` is the
    /// origin to reach it at, when known (from the link's `host=`, the permalink
    /// origin, or an explicit `--server`); `None` means the origin must still be
    /// resolved from configuration.
    RemoteShare {
        /// The origin to reach the share at, when known.
        base_url: Option<String>,
        /// The shared session id.
        session_id: String,
        /// The opaque capability token.
        token: String,
        /// The mode the user asked to exercise (`--mode`), when supplied.
        mode_hint: Option<ShareMode>,
    },
    /// A session on a remote server the caller has ordinary access to (no share
    /// token). Reserved for a later stage — the Stage 1 classifier never
    /// produces this variant.
    RemoteSession {
        /// The server origin to reach.
        server: String,
        /// The remote session id.
        session_id: String,
    },
}

/// The flags that steer classification of an ambiguous target.
#[derive(Debug, Clone, Default)]
pub struct JoinFlags {
    /// An explicit capability token (`--token`), turning a bare id into a share.
    pub token: Option<String>,
    /// An explicit server origin (`--server`) to reach a share/session at.
    pub server: Option<String>,
    /// The mode the user wants to exercise (`--mode`).
    pub mode: Option<ShareMode>,
}

/// Why a `<target>` could not be classified into a [`JoinTarget`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JoinTargetError {
    /// The target looked like a URL but was not well-formed.
    #[error("malformed target URL: {0}")]
    MalformedUrl(String),
    /// A `--token` was given for a bare session id, but no `--server` to reach it.
    #[error("a --token was provided without a --server to reach the shared session")]
    TokenWithoutServer,
    /// A share link omitted its host and no `--server` could resolve one.
    #[error("could not resolve a host for the share: {0}")]
    UnresolvableHost(String),
    /// The link parsed as a permalink/scheme link but was otherwise invalid.
    #[error("failed to parse share target: {0}")]
    Parse(#[from] PermalinkParseError),
}

/// Map a permalink/scheme parse error, surfacing a malformed URL as
/// [`JoinTargetError::MalformedUrl`] and everything else through [`From`].
fn from_parse(err: PermalinkParseError) -> JoinTargetError {
    match err {
        PermalinkParseError::Malformed(m) => JoinTargetError::MalformedUrl(m),
        other => JoinTargetError::Parse(other),
    }
}

/// Classify a `<target>` into a [`JoinTarget`], applying the disambiguation
/// order:
///
/// 1. `agent-harbor://` prefix → parse the scheme link; the origin comes from the
///    link's `host=` or, failing that, `--server`.
/// 2. an `http`/`https` URL, or a string containing `/s/` or `?st=` → parse it as
///    a WebUI permalink; the origin is the permalink's origin.
/// 3. a `--token` flag → a bare `<session_id>` reached via `--server` (required).
/// 4. otherwise → a bare local session name/id.
pub fn classify_target(target: &str, flags: &JoinFlags) -> Result<JoinTarget, JoinTargetError> {
    let t = target.trim();

    // 1. `agent-harbor://shared/<id>?st=...`
    if t.starts_with("agent-harbor://") {
        let parsed = parse_ah_scheme_share(t).map_err(from_parse)?;
        let base_url = parsed.host.or_else(|| flags.server.clone());
        return Ok(JoinTarget::RemoteShare {
            base_url,
            session_id: parsed.session_id,
            token: parsed.token,
            mode_hint: flags.mode,
        });
    }

    // 2. A WebUI permalink (full URL, or a fragment carrying `/s/` or `?st=`).
    if t.starts_with("http://")
        || t.starts_with("https://")
        || t.contains("/s/")
        || t.contains("?st=")
    {
        let parsed = parse_permalink(t).map_err(from_parse)?;
        return Ok(JoinTarget::RemoteShare {
            base_url: Some(parsed.origin),
            session_id: parsed.session_id,
            token: parsed.token,
            mode_hint: flags.mode,
        });
    }

    // 3. A bare `<session_id>` with an explicit `--token` (needs a `--server`).
    if let Some(token) = &flags.token {
        let server = flags.server.clone().ok_or(JoinTargetError::TokenWithoutServer)?;
        return Ok(JoinTarget::RemoteShare {
            base_url: Some(server),
            session_id: t.to_string(),
            token: token.clone(),
            mode_hint: flags.mode,
        });
    }

    // 4. A bare local session name/id.
    Ok(JoinTarget::LocalSession {
        name_or_id: t.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn classify_full_permalink_yields_remote_share_with_origin() {
        let flags = JoinFlags::default();
        let got =
            classify_target("https://ah.example.com/s/01ABCSESSION?st=tok123", &flags).unwrap();
        assert_eq!(
            got,
            JoinTarget::RemoteShare {
                base_url: Some("https://ah.example.com".to_string()),
                session_id: "01ABCSESSION".to_string(),
                token: "tok123".to_string(),
                mode_hint: None,
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_bare_s_fragment_is_treated_as_permalink() {
        // A string that only *contains* `/s/` still routes through the permalink
        // parser (it must still be a well-formed URL to parse).
        let flags = JoinFlags::default();
        let got = classify_target("http://127.0.0.1:8080/s/sess-123?st=abc", &flags).unwrap();
        match got {
            JoinTarget::RemoteShare {
                base_url,
                session_id,
                token,
                ..
            } => {
                assert_eq!(base_url.as_deref(), Some("http://127.0.0.1:8080"));
                assert_eq!(session_id, "sess-123");
                assert_eq!(token, "abc");
            }
            other => panic!("expected RemoteShare, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_ah_scheme_with_host() {
        let flags = JoinFlags::default();
        let got = classify_target(
            "agent-harbor://shared/01ABCSESSION?st=tok&host=https://ah.example.com",
            &flags,
        )
        .unwrap();
        assert_eq!(
            got,
            JoinTarget::RemoteShare {
                base_url: Some("https://ah.example.com".to_string()),
                session_id: "01ABCSESSION".to_string(),
                token: "tok".to_string(),
                mode_hint: None,
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_ah_scheme_without_host_falls_back_to_server_flag() {
        let flags = JoinFlags {
            server: Some("https://fallback.example.com".to_string()),
            mode: Some(ShareMode::Drive),
            ..Default::default()
        };
        let got = classify_target("agent-harbor://shared/01ABCSESSION?st=tok", &flags).unwrap();
        assert_eq!(
            got,
            JoinTarget::RemoteShare {
                base_url: Some("https://fallback.example.com".to_string()),
                session_id: "01ABCSESSION".to_string(),
                token: "tok".to_string(),
                mode_hint: Some(ShareMode::Drive),
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_ah_scheme_without_host_or_server_leaves_base_url_none() {
        let flags = JoinFlags::default();
        let got = classify_target("agent-harbor://shared/01ABCSESSION?st=tok", &flags).unwrap();
        match got {
            JoinTarget::RemoteShare { base_url, .. } => assert_eq!(base_url, None),
            other => panic!("expected RemoteShare, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_id_and_token_with_server_yields_remote_share() {
        let flags = JoinFlags {
            token: Some("tok".to_string()),
            server: Some("https://ah.example.com".to_string()),
            mode: None,
        };
        let got = classify_target("01ABCSESSION", &flags).unwrap();
        assert_eq!(
            got,
            JoinTarget::RemoteShare {
                base_url: Some("https://ah.example.com".to_string()),
                session_id: "01ABCSESSION".to_string(),
                token: "tok".to_string(),
                mode_hint: None,
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_id_and_token_without_server_errors() {
        let flags = JoinFlags {
            token: Some("tok".to_string()),
            server: None,
            mode: None,
        };
        assert_eq!(
            classify_target("01ABCSESSION", &flags),
            Err(JoinTargetError::TokenWithoutServer)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_bare_string_is_local_session() {
        let flags = JoinFlags::default();
        assert_eq!(
            classify_target("my-session", &flags).unwrap(),
            JoinTarget::LocalSession {
                name_or_id: "my-session".to_string()
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_malformed_url_errors() {
        let flags = JoinFlags::default();
        // Looks like a permalink (https + /s/ + ?st=) but has an invalid port,
        // so `url::Url::parse` rejects it.
        assert!(matches!(
            classify_target("https://ah.example.com:notaport/s/session123?st=t", &flags),
            Err(JoinTargetError::MalformedUrl(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classify_bad_session_id_in_permalink_surfaces_parse_error() {
        let flags = JoinFlags::default();
        assert_eq!(
            classify_target("https://ah.example.com/s/ab?st=t", &flags),
            Err(JoinTargetError::Parse(PermalinkParseError::BadSessionId))
        );
    }
}
