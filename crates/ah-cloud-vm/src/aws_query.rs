// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signed AWS Query-API calls for the credential side of the adapter (STS and
//! IAM), shared by session minting ([`crate::aws_session`]) and key rotation
//! ([`crate::aws_rotation`]).
//!
//! STS and IAM speak the same protocol as EC2: a form-encoded `POST /` whose
//! `Action` and `Version` fields name the operation, signed with SigV4
//! (<https://docs.aws.amazon.com/STS/latest/APIReference/CommonParameters.html>).
//! Two operations are called without a signature:
//! `AssumeRoleWithWebIdentity` and `AssumeRoleWithSAML`
//! (<https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRoleWithWebIdentity.html>),
//! because the caller has no AWS credentials yet; [`QueryCall::unsigned`] is
//! for those.
//!
//! Every call runs on its own thread with a blocking client: these helpers
//! are reached from synchronous credential providers that async runtimes call
//! into, where building or dropping a blocking client on the runtime's thread
//! panics (as for IMDS in [`crate::aws_credentials`]).

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
};

/// How long one STS or IAM call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded; charset=utf-8";

/// An STS or IAM service as the credential code calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryService {
    /// `sts`, regional (`https://sts.<region>.amazonaws.com`).
    Sts,
    /// `iam`, a global service served from `us-east-1`
    /// (<https://docs.aws.amazon.com/general/latest/gr/iam-service.html>).
    Iam,
}

impl QueryService {
    /// The SigV4 signing name.
    pub fn signing_name(self) -> &'static str {
        match self {
            Self::Sts => "sts",
            Self::Iam => "iam",
        }
    }

    /// The API version the service's `Version` field carries.
    fn version(self) -> &'static str {
        match self {
            Self::Sts => "2011-06-15",
            Self::Iam => "2010-05-08",
        }
    }

    /// The region requests are signed for and the default endpoint is in.
    pub fn signing_region(self, region: &str) -> String {
        match self {
            Self::Sts => region.to_string(),
            Self::Iam => "us-east-1".to_string(),
        }
    }

    /// The default endpoint when no override is configured.
    pub fn default_endpoint(self, region: &str) -> String {
        match self {
            Self::Sts => format!("https://sts.{region}.amazonaws.com"),
            Self::Iam => "https://iam.amazonaws.com".to_string(),
        }
    }
}

/// Long-lived or session credentials to sign a call with. Borrowed: the
/// caller owns (and wipes) the material.
#[derive(Clone, Copy)]
pub struct CallCredentials<'a> {
    /// The access key id.
    pub access_key_id: &'a str,
    /// The secret access key.
    pub secret_access_key: &'a str,
    /// The session token, for temporary credentials.
    pub session_token: Option<&'a str>,
}

/// One Query-API call.
pub struct QueryCall<'a> {
    /// The service.
    pub service: QueryService,
    /// The endpoint URL (the override, else [`QueryService::default_endpoint`]).
    pub endpoint: String,
    /// The region the service is addressed in.
    pub region: String,
    /// The operation (`AssumeRole`, `CreateAccessKey`, …).
    pub action: &'a str,
    /// The operation's parameters.
    pub params: Vec<(String, String)>,
    /// Sign with these credentials; `None` sends the call unsigned.
    pub credentials: Option<CallCredentials<'a>>,
}

impl<'a> QueryCall<'a> {
    /// A call signed with `credentials`.
    pub fn signed(
        service: QueryService,
        endpoint: Option<&str>,
        region: &str,
        action: &'a str,
        params: Vec<(String, String)>,
        credentials: CallCredentials<'a>,
    ) -> Self {
        Self {
            service,
            endpoint: endpoint
                .map(str::to_string)
                .unwrap_or_else(|| service.default_endpoint(region)),
            region: region.to_string(),
            action,
            params,
            credentials: Some(credentials),
        }
    }

    /// An unsigned call (the web-identity exchange).
    pub fn unsigned(
        service: QueryService,
        endpoint: Option<&str>,
        region: &str,
        action: &'a str,
        params: Vec<(String, String)>,
    ) -> Self {
        Self {
            service,
            endpoint: endpoint
                .map(str::to_string)
                .unwrap_or_else(|| service.default_endpoint(region)),
            region: region.to_string(),
            action,
            params,
            credentials: None,
        }
    }
}

/// Why a call failed. `code` and `message` are the service's own error, which
/// never echoes the caller's secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// The service answered with an error document.
    #[error("{action} was refused with HTTP {status}: {code}: {message}")]
    Service {
        /// The operation.
        action: String,
        /// The HTTP status.
        status: u16,
        /// The service's error code (`AccessDenied`, …).
        code: String,
        /// The service's message.
        message: String,
    },
    /// The request did not complete.
    #[error("{action} request failed: {detail}")]
    Transport {
        /// The operation.
        action: String,
        /// What went wrong.
        detail: String,
    },
}

impl QueryError {
    /// The service's error code, when the service answered.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Service { code, .. } => Some(code),
            Self::Transport { .. } => None,
        }
    }
}

/// Run `call` and return the response body.
pub fn execute(call: QueryCall<'_>) -> Result<String, QueryError> {
    let action = call.action.to_string();
    let transport = |detail: String| QueryError::Transport {
        action: action.clone(),
        detail,
    };
    let mut form: Vec<(String, String)> = vec![
        ("Action".to_string(), call.action.to_string()),
        ("Version".to_string(), call.service.version().to_string()),
    ];
    form.extend(call.params.iter().cloned());
    let body = serde_urlencoded::to_string(&form).map_err(|e| transport(e.to_string()))?;
    let parsed = url::Url::parse(&call.endpoint)
        .map_err(|e| transport(format!("endpoint `{}`: {e}", call.endpoint)))?;
    // The Host header the HTTP client sends: the host, plus the port when it
    // is not the scheme's default.
    let host = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        (None, _) => {
            return Err(transport(format!(
                "endpoint `{}` has no host",
                call.endpoint
            )));
        }
    };
    let mut headers_to_add = Vec::new();
    if let Some(creds) = call.credentials {
        let signed = crate::sigv4::sign(
            &SignableRequest {
                method: "POST".to_string(),
                path: parsed.path().to_string(),
                headers: vec![
                    ("Host".to_string(), host),
                    ("Content-Type".to_string(), FORM_CONTENT_TYPE.to_string()),
                ],
                body: body.clone().into_bytes(),
            },
            &SigningParams {
                credentials: SigningCredentials {
                    access_key_id: creds.access_key_id,
                    secret_access_key: creds.secret_access_key,
                    session_token: creds.session_token,
                },
                region: &call.service.signing_region(&call.region),
                service: call.service.signing_name(),
                time: Utc::now(),
                normalize_path: true,
                sign_body: true,
                token_placement: SessionTokenPlacement::Signed,
                location: SignatureLocation::Headers,
            },
        );
        headers_to_add = signed.headers_to_add;
    }
    let url = call.endpoint.clone();
    let (status, text) = std::thread::scope(|scope| {
        scope
            .spawn(move || -> Result<(u16, String), String> {
                let client = reqwest::blocking::Client::builder()
                    .timeout(CALL_TIMEOUT)
                    .build()
                    .map_err(|e| e.to_string())?;
                let mut req = client
                    .post(&url)
                    .header(reqwest::header::CONTENT_TYPE, FORM_CONTENT_TYPE)
                    .body(body);
                for (name, value) in headers_to_add {
                    req = req.header(name, value);
                }
                let resp = req.send().map_err(|e| e.to_string())?;
                let status = resp.status().as_u16();
                let text = resp.text().map_err(|e| e.to_string())?;
                Ok((status, text))
            })
            .join()
            .map_err(|_| "the request thread panicked".to_string())
            .and_then(|r| r)
    })
    .map_err(transport)?;
    if !(200..300).contains(&status) {
        let (code, message) = error_document(&text);
        return Err(QueryError::Service {
            action,
            status,
            code,
            message,
        });
    }
    Ok(text)
}

/// The `Code` and `Message` of an STS, IAM or EC2 error document
/// (`<ErrorResponse><Error>…` or `<Response><Errors><Error>…`).
fn error_document(xml: &str) -> (String, String) {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return ("Unparseable".to_string(), truncate(xml));
    };
    let text_of = |name: &str| {
        doc.descendants()
            .find(|n| n.has_tag_name(name))
            .and_then(|n| n.text())
            .map(|t| t.trim().to_string())
    };
    (
        text_of("Code").unwrap_or_else(|| "Unknown".to_string()),
        text_of("Message").unwrap_or_default(),
    )
}

fn truncate(text: &str) -> String {
    text.chars().take(200).collect()
}

/// The text of the first element called `name` in `xml`.
pub fn xml_text(doc: &roxmltree::Document<'_>, name: &str) -> Option<String> {
    doc.descendants()
        .find(|n| n.has_tag_name(name))
        .and_then(|n| n.text())
        .map(|t| t.trim().to_string())
}

/// Temporary credentials as an STS `<Credentials>` element carries them.
pub struct StsCredentials {
    /// `AccessKeyId`.
    pub access_key_id: String,
    /// `SecretAccessKey`.
    pub secret_access_key: String,
    /// `SessionToken`.
    pub session_token: String,
    /// `Expiration`.
    pub expiration: DateTime<Utc>,
    /// `AssumedRoleUser/Arn`: the session's own principal
    /// (`arn:aws:sts::<account>:assumed-role/<role>/<session name>`), which
    /// `AssumeRole` and `AssumeRoleWithWebIdentity` report
    /// (<https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumedRoleUser.html>);
    /// `None` when the response names none.
    pub assumed_role_arn: Option<String>,
}

/// Parse the `<Credentials>` of an `AssumeRole*` response.
pub fn parse_sts_credentials(xml: &str) -> Result<StsCredentials, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("not XML: {e}"))?;
    let field =
        |name: &str| xml_text(&doc, name).ok_or_else(|| format!("the response has no <{name}>"));
    let expiration = field("Expiration")?;
    // The `Arn` inside `AssumedRoleUser`, not any other `Arn` of the response.
    let assumed_role_arn = doc
        .descendants()
        .find(|n| n.has_tag_name("AssumedRoleUser"))
        .and_then(|user| user.children().find(|n| n.has_tag_name("Arn")))
        .and_then(|n| n.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    Ok(StsCredentials {
        assumed_role_arn,
        access_key_id: field("AccessKeyId")?,
        secret_access_key: field("SecretAccessKey")?,
        session_token: field("SessionToken")?,
        expiration: DateTime::parse_from_rfc3339(&expiration)
            .map_err(|_| format!("Expiration `{expiration}` is not RFC 3339"))?
            .with_timezone(&Utc),
    })
}
