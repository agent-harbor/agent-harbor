// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-664: a repository URL with user information
//! (`https://user:secret@host/repo`) never leaves the protocol's adapter side
//! or the credential broker with it.
//!
//! - The serve path: every error response a request can draw (a value the
//!   schema refuses, an unknown protocol version or operation, an adapter's
//!   own error) names the URL without its user information, also when its
//!   password holds a space (which ends the URL as a message quotes it) or
//!   the error repeats it without its scheme, as ssh does.
//! - The credential broker: the debug line for a grant it holds no HTTP
//!   credential for names the URL without it, a space in its password
//!   included.
//!
//! Each case asserts that the redacted URL is still named, so a message that
//! stops quoting the URL at all cannot pass for a redacted one.
//!
//! # Mocks
//!
//! The adapter is a stub whose every operation fails, quoting the URL it was
//! given as a fetch error does; the protocol code around it ([`serve`]) is
//! the production code. The broker's credential source is empty: the grants
//! it is started with are refused before any credential request.

use ah_project_materializer::adapter::{ProjectMaterializerAdapter, serve};
use ah_project_materializer::protocol::{
    DescribeParams, DescribeResult, ErrorCode, MaterializeParams, MaterializeResult, Plan,
    PlanParams, ProtocolError, ResolveParams, ResolveResult,
};
use serde_json::{Value, json};
use std::path::PathBuf;

/// The credential that must never be reported.
const SECRET: &str = "secret";
/// A repository URL that embeds it.
const URL: &str = "https://user:secret@host/repo";
/// [`URL`] with a space in its password, which ends the URL as a message
/// quotes it.
const SPACED_URL: &str = "https://user:secret word@host/repo";
/// [`URL`] as a report may name it.
const REDACTED: &str = "https://host/repo";

/// A per-test log under the target directory. Its path and size are
/// printed when the test fails; its text is never printed inline.
struct TestLog {
    path: PathBuf,
    text: String,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("test-logs")
            .join("url-userinfo-redaction");
        std::fs::create_dir_all(&dir).expect("the log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        Self {
            path,
            text: format!("{name}\n"),
        }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        self.text.push_str(text.as_ref());
        self.text.push('\n');
        // Written whole each time, so the file is complete when an
        // assertion fails.
        std::fs::write(&self.path, &self.text).expect("the log file");
    }

    /// Where to look, for an assertion's message.
    fn see(&self) -> String {
        format!("see {} ({} bytes)", self.path.display(), self.text.len())
    }
}

/// An adapter whose every operation fails with a message that quotes
/// [`URL`], or the source repository it was given, as a fetch error does
/// (Git's, or for an `ssh://` URL ssh's, which repeats its user information
/// and host without the scheme).
struct Failing;

impl ProjectMaterializerAdapter for Failing {
    fn describe(
        &self,
        _config: &Value,
        _params: DescribeParams,
    ) -> Result<DescribeResult, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::InvalidConfiguration,
            format!("cannot reach {URL}"),
        ))
    }

    fn resolve(
        &self,
        _config: &Value,
        params: ResolveParams,
    ) -> Result<ResolveResult, ProtocolError> {
        let url = params.source.repository;
        let message = match url.strip_prefix("ssh://") {
            Some(after_scheme) => format!(
                "{}: Permission denied (publickey).",
                after_scheme.split('/').next().unwrap_or_default()
            ),
            None => format!(
                "git fetch --quiet -- {url} +HEAD:refs/ah/fetch failed: \
                 fatal: unable to access '{url}/': Could not resolve host: host"
            ),
        };
        Err(ProtocolError::new(ErrorCode::ResolveFailed, message))
    }

    fn plan(&self, _config: &Value, _params: PlanParams) -> Result<Plan, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::PlanFailed,
            format!("cannot plan {URL}"),
        ))
    }

    fn materialize(
        &self,
        _config: &Value,
        _params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::MaterializeFailed,
            format!("cannot clone {URL}"),
        ))
    }
}

/// Every error response a request can draw on the serve path names the URL
/// the request or the adapter quoted without its user information: the
/// schema's refusal of a value, an unknown protocol version, an unknown
/// operation, and the adapter's own error; also when the password holds a
/// space, and when the error repeats the URL without its scheme.
#[test]
fn serve_never_echoes_url_userinfo() {
    let mut log = TestLog::new("serve_never_echoes_url_userinfo");
    let source = json!({ "repository": URL, "revision": "main" });
    let resolve = |repository: &str| {
        json!({
            "protocol_version": 1,
            "operation": "resolve",
            "params": {
                "source": { "repository": repository, "revision": "main" },
                "cache_dir": "/cache",
            },
        })
    };
    let cases = [
        (
            "a value the schema refuses",
            json!({
                "protocol_version": 1,
                "operation": "resolve",
                "params": { "source": source, "cache_dir": [URL] },
            }),
            "invalid-request",
            REDACTED,
        ),
        (
            // The source quotes no URL, so only the refused value names one.
            "a value the schema refuses, its password holding a space",
            json!({
                "protocol_version": 1,
                "operation": "resolve",
                "params": {
                    "source": { "repository": "/srv/metadata", "revision": "main" },
                    "cache_dir": [SPACED_URL],
                },
            }),
            "invalid-request",
            REDACTED,
        ),
        (
            "an unknown protocol version",
            json!({ "protocol_version": URL, "operation": "describe", "params": {} }),
            "unsupported-protocol-version",
            REDACTED,
        ),
        (
            "an unknown operation",
            json!({ "protocol_version": 1, "operation": URL, "params": {} }),
            "unknown-operation",
            REDACTED,
        ),
        (
            "the adapter's own error",
            resolve(URL),
            "resolve-failed",
            REDACTED,
        ),
        (
            "the adapter's own error, its password holding a space",
            resolve(SPACED_URL),
            "resolve-failed",
            REDACTED,
        ),
        (
            "the adapter's own error, as ssh repeats the URL without its scheme",
            resolve("ssh://user:secret@host/repo"),
            "resolve-failed",
            "host: Permission denied",
        ),
        (
            "the adapter's own error, of describe",
            json!({ "protocol_version": 1, "operation": "describe", "params": {} }),
            "invalid-configuration",
            REDACTED,
        ),
    ];
    for (case, request, code, named) in cases {
        let mut output = Vec::new();
        let status = serve(&Failing, request.to_string().as_bytes(), &mut output);
        let output = String::from_utf8(output).expect("the response is UTF-8");
        log.line(format!("{case}: exit {status}: {}", output.trim()));
        assert!(
            !output.contains(SECRET),
            "{case}: the response carries the URL's user information; {}",
            log.see()
        );
        assert_eq!(status, 1, "{case}: an error response; {}", log.see());
        let response: Value = serde_json::from_str(&output).expect("the response is JSON");
        assert_eq!(
            response["error"]["code"],
            code,
            "{case}: the refusal it is; {}",
            log.see()
        );
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(named),
            "{case}: the error names {named}; {}",
            log.see()
        );
    }
}

/// The broker logs, at debug level, each grant it holds no HTTP credential
/// for (an SSH or `git://` URL, or one that does not parse) with its URL:
/// the URL has no user information in the log. An HTTP grant is keyed
/// without it and not logged.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_credential_broker_never_logs_url_userinfo() {
    use ah_project_materializer::credentials::{
        CredentialBroker, CredentialGrant, CredentialSource, RepositoryCredential,
    };
    use std::sync::{Arc, Mutex};

    /// What the subscriber writes, kept for the assertions.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the capture").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[derive(Debug)]
    struct Empty;

    impl CredentialSource for Empty {
        fn credential(&self, _reference: &str) -> Option<RepositoryCredential> {
            None
        }
    }

    let mut log = TestLog::new("the_credential_broker_never_logs_url_userinfo");
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(captured.clone())
        .finish();
    // The current-thread runtime runs the test on this thread, where the
    // broker logs while it starts.
    let guard = tracing::subscriber::set_default(subscriber);
    let grants = [
        "ssh://user:secret@host/repo",
        // A space in the password ends the URL as a message quotes it.
        "ssh://user:secret word@host:2222/repo",
        "git://user:secret@host/repo",
        // An HTTP URL whose port is no number: it does not parse.
        "https://user:secret@host:port/repo",
        // Keyed as `https://host/repo`, and not logged.
        URL,
    ]
    .map(|url| CredentialGrant {
        reference: "acme".to_string(),
        url: url.to_string(),
    });
    let broker = CredentialBroker::start(Arc::new(Empty), &grants).expect("the broker starts");
    drop(broker);
    drop(guard);

    let text = String::from_utf8_lossy(&captured.0.lock().expect("the capture")).into_owned();
    log.line(&text);
    assert!(
        !text.contains(SECRET),
        "the log carries a URL's user information; {}",
        log.see()
    );
    for named in [
        "ssh://host/repo",
        "ssh://host:2222/repo",
        "git://host/repo",
        "https://host:port/repo",
    ] {
        assert!(
            text.contains(named),
            "the debug line names {named}; {}",
            log.see()
        );
    }
}
