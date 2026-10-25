// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local extraction of the identity bound into an executor bootstrap JWT.
//!
//! This module deliberately does **not** authenticate the JWT. The enrollment
//! server does that before it returns an SVID. The client still has to decode
//! the claims before redemption so it can bind the successful response to the
//! exact executor and organization that the submitted token names. Otherwise a
//! local enrollment profile name (for example `production-smoke`) can be
//! confused with the server-authoritative, tenant-qualified executor ID.

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

/// Identity and replay key carried by an executor bootstrap token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BootstrapTokenIdentity {
    pub vm_id: String,
    pub org_id: String,
    pub project_id: Option<String>,
    pub jti: String,
}

/// The `exp` claim of an executor bootstrap token, without verifying it.
///
/// Fleet Connect M2's reconciler uses this to decide whether a capability it
/// already staged is still worth waiting on, so it must not require a full
/// identity decode: a token this host cannot make sense of is one it should
/// replace, not one it should reason about. Returns `None` for anything that is
/// not a JWT carrying an integer `exp`.
pub(crate) fn bootstrap_token_expiry_unix(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims.get("exp").and_then(serde_json::Value::as_i64)
}

/// Decode the identity claims needed to validate a later enrollment response.
///
/// Signature verification remains server-side. Requiring the expected issuer,
/// audience, non-empty single-use `jti`, executor ID, and organization makes
/// this extraction fail closed and prevents a successful response from being
/// accepted for an unrelated token scope.
pub(crate) fn decode_bootstrap_token_identity(token: &str) -> Result<BootstrapTokenIdentity> {
    let mut segments = token.split('.');
    let header = segments.next().unwrap_or_default();
    let payload = segments.next().unwrap_or_default();
    let signature = segments.next().unwrap_or_default();
    ensure!(
        !header.is_empty()
            && !payload.is_empty()
            && !signature.is_empty()
            && segments.next().is_none(),
        "executor bootstrap token is not a compact three-segment JWT"
    );

    // Decode the header as well as the payload. We do not select or trust its
    // algorithm locally, but malformed header bytes must not be accepted as a
    // JWT-shaped enrollment capability.
    let header_bytes =
        URL_SAFE_NO_PAD.decode(header).context("decode executor bootstrap JWT header")?;
    let header_json: serde_json::Value =
        serde_json::from_slice(&header_bytes).context("parse executor bootstrap JWT header")?;
    let algorithm = required_nonempty_string(&header_json, "alg", "JWT header")?;
    ensure!(
        algorithm != "none",
        "executor bootstrap JWT must use a signed algorithm"
    );

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .context("decode executor bootstrap JWT claims")?;
    let claims: serde_json::Value =
        serde_json::from_slice(&payload_bytes).context("parse executor bootstrap JWT claims")?;

    let issuer = required_nonempty_string(&claims, "iss", "JWT claims")?;
    ensure!(
        issuer == "ah-enrollment",
        "executor bootstrap JWT has unexpected issuer `{issuer}`"
    );
    let audience = required_nonempty_string(&claims, "aud", "JWT claims")?;
    ensure!(
        audience == "ah-executors-enroll",
        "executor bootstrap JWT has unexpected audience `{audience}`"
    );
    let vm_id = required_nonempty_string(&claims, "vm_id", "JWT claims")?.to_string();
    let jti = required_nonempty_string(&claims, "jti", "JWT claims")?.to_string();
    ensure!(
        claims.get("exp").and_then(serde_json::Value::as_i64).is_some(),
        "executor bootstrap JWT claims missing integer `exp`"
    );

    let org_id = compatible_org_id(&claims, "executor bootstrap JWT claims")?.to_string();
    let project_id =
        optional_nonempty_string(&claims, "project_id", "executor bootstrap JWT claims")?
            .map(str::to_string);
    Ok(BootstrapTokenIdentity {
        vm_id,
        org_id,
        project_id,
        jti,
    })
}

pub(crate) fn compatible_org_id<'a>(
    value: &'a serde_json::Value,
    context: &str,
) -> Result<&'a str> {
    let org_id = optional_nonempty_string(value, "org_id", context)?;
    let tenant_id = optional_nonempty_string(value, "tenant_id", context)?;
    match (org_id, tenant_id) {
        (Some(org_id), Some(tenant_id)) if org_id != tenant_id => {
            bail!("{context} has conflicting `org_id` (`{org_id}`) and `tenant_id` (`{tenant_id}`)")
        }
        (Some(org_id), _) => Ok(org_id),
        (_, Some(tenant_id)) => Ok(tenant_id),
        (None, None) => bail!("{context} missing non-empty `org_id` or `tenant_id`"),
    }
}

fn required_nonempty_string<'a>(
    value: &'a serde_json::Value,
    key: &str,
    context: &str,
) -> Result<&'a str> {
    optional_nonempty_string(value, key, context)?
        .with_context(|| format!("{context} missing non-empty `{key}`"))
}

fn optional_nonempty_string<'a>(
    value: &'a serde_json::Value,
    key: &str,
    context: &str,
) -> Result<Option<&'a str>> {
    let Some(raw) = value.get(key) else {
        return Ok(None);
    };
    let string = raw.as_str().with_context(|| format!("{context} `{key}` must be a string"))?;
    ensure!(
        !string.is_empty(),
        "{context} `{key}` must be non-empty when present"
    );
    Ok(Some(string))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            use std::io::Write as _;

            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = std::path::PathBuf::from("target/test-logs/ah-cli/bootstrap-token");
            std::fs::create_dir_all(&dir).expect("create bootstrap-token test log dir");
            let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
            let mut file = std::fs::File::create(&path).expect("create bootstrap-token test log");
            writeln!(file, "test={name}").expect("write bootstrap-token test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            use std::io::Write as _;

            writeln!(self.file, "{}", message.as_ref()).expect("write bootstrap-token test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let _ = self.file.flush();
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    fn token(claims: serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        format!("{header}.{payload}.test-signature")
    }

    fn valid_claims() -> serde_json::Value {
        serde_json::json!({
            "iss": "ah-enrollment",
            "aud": "ah-executors-enroll",
            "exp": 2_000_000_000_i64,
            "iat": 1_999_999_000_i64,
            "jti": "single-use-jti",
            "vm_id": "byo-9f80f2fc51521691-gha-32583074998-1",
            "org_id": "org-production",
            "project_id": "project-production"
        })
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_token_identity_accepts_current_and_compatibility_org_spelling() {
        let mut log =
            TestLog::new("bootstrap_token_identity_accepts_current_and_compatibility_org_spelling");
        let current = decode_bootstrap_token_identity(&token(valid_claims())).unwrap();
        log.record(format!("current={current:?}"));
        assert_eq!(current.vm_id, "byo-9f80f2fc51521691-gha-32583074998-1");
        assert_eq!(current.org_id, "org-production");
        assert_eq!(current.project_id.as_deref(), Some("project-production"));
        assert_eq!(current.jti, "single-use-jti");

        let mut compatibility = valid_claims();
        let org_id = compatibility
            .as_object_mut()
            .expect("claims object")
            .remove("org_id")
            .expect("org_id claim");
        compatibility["tenant_id"] = org_id;
        let decoded = decode_bootstrap_token_identity(&token(compatibility)).unwrap();
        log.record(format!("compatibility={decoded:?}"));
        assert_eq!(decoded.org_id, "org-production");

        let mut matching_aliases = valid_claims();
        matching_aliases["tenant_id"] = serde_json::json!("org-production");
        let decoded = decode_bootstrap_token_identity(&token(matching_aliases)).unwrap();
        log.record(format!("matching_aliases={decoded:?}"));
        assert_eq!(decoded.org_id, "org-production");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_token_identity_rejects_missing_single_use_or_identity_scope() {
        let mut log =
            TestLog::new("bootstrap_token_identity_rejects_missing_single_use_or_identity_scope");
        for claim in ["jti", "vm_id", "org_id", "exp"] {
            let mut claims = valid_claims();
            claims.as_object_mut().unwrap().remove(claim);
            let error = decode_bootstrap_token_identity(&token(claims)).unwrap_err();
            log.record(format!("missing_{claim}={error:#}"));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_token_identity_rejects_conflicting_tenant_aliases() {
        let mut log = TestLog::new("bootstrap_token_identity_rejects_conflicting_tenant_aliases");
        let mut claims = valid_claims();
        claims["tenant_id"] = serde_json::json!("org-hostile");
        let error = decode_bootstrap_token_identity(&token(claims)).unwrap_err();
        log.record(format!("error={error:#}"));
        assert!(
            error.to_string().contains("conflicting `org_id`"),
            "{error:#}"
        );

        let mut empty_current_alias = valid_claims();
        empty_current_alias["tenant_id"] = serde_json::json!("org-production");
        empty_current_alias["org_id"] = serde_json::json!("");
        let error = decode_bootstrap_token_identity(&token(empty_current_alias)).unwrap_err();
        log.record(format!("empty_current_alias={error:#}"));
        assert!(error.to_string().contains("must be non-empty"), "{error:#}");

        let mut empty_legacy_alias = valid_claims();
        empty_legacy_alias["tenant_id"] = serde_json::json!("");
        let error = decode_bootstrap_token_identity(&token(empty_legacy_alias)).unwrap_err();
        log.record(format!("empty_legacy_alias={error:#}"));
        assert!(error.to_string().contains("must be non-empty"), "{error:#}");

        let mut empty_project = valid_claims();
        empty_project["project_id"] = serde_json::json!("");
        let error = decode_bootstrap_token_identity(&token(empty_project)).unwrap_err();
        log.record(format!("empty_project={error:#}"));
        assert!(error.to_string().contains("must be non-empty"), "{error:#}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_token_identity_rejects_wrong_protocol_and_malformed_jwt() {
        let mut log =
            TestLog::new("bootstrap_token_identity_rejects_wrong_protocol_and_malformed_jwt");
        let mut wrong_audience = valid_claims();
        wrong_audience["aud"] = serde_json::json!("unrelated-service");
        let error = decode_bootstrap_token_identity(&token(wrong_audience)).unwrap_err();
        log.record(format!("wrong_audience={error:#}"));

        let mut wrong_issuer = valid_claims();
        wrong_issuer["iss"] = serde_json::json!("hostile-issuer");
        let error = decode_bootstrap_token_identity(&token(wrong_issuer)).unwrap_err();
        log.record(format!("wrong_issuer={error:#}"));

        let error = decode_bootstrap_token_identity("not-a-jwt").unwrap_err();
        log.record(format!("malformed={error:#}"));
        let error = decode_bootstrap_token_identity("e30.e30.unsigned.extra").unwrap_err();
        log.record(format!("extra_segment={error:#}"));
    }
}
