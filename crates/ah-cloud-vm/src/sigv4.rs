// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWS Signature Version 4 request signing.
//!
//! A self-contained implementation of the algorithm documented in the AWS
//! developer guide ("Create a signed AWS API request",
//! <https://docs.aws.amazon.com/IAM/latest/UserGuide/create-signed-request.html>,
//! and "Elements of an AWS API request signature",
//! <https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-signing-elements.html>).
//! It is general enough to run every vector of AWS's published SigV4 test
//! suite (vendored under `third_party/aws-sig-v4-test-suite/`), in both of
//! the suite's modes: signing in the `Authorization` header and presigning in
//! the query string.
//!
//! The EC2 adapter ([`crate::aws`]) signs with
//! [`SessionTokenPlacement::Signed`]: with temporary credentials the
//! `x-amz-security-token` header is part of `SignedHeaders`, as AWS requires
//! for every service except the few legacy ones that accept an unsigned token
//! (the suite's `post-sts-header-after` vector exercises that legacy form,
//! [`SessionTokenPlacement::AddedAfterSigning`], which only the tests use).

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

/// The signing algorithm identifier.
pub const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// Credentials used to sign one request.
#[derive(Debug, Clone, Copy)]
pub struct SigningCredentials<'a> {
    /// The access key id.
    pub access_key_id: &'a str,
    /// The secret access key.
    pub secret_access_key: &'a str,
    /// The STS session token, for temporary credentials.
    pub session_token: Option<&'a str>,
}

/// Where the session token goes relative to the signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTokenPlacement {
    /// The token is added before signing and is covered by the signature
    /// (`x-amz-security-token` in `SignedHeaders`, or `X-Amz-Security-Token`
    /// in the canonical query string). What every current AWS service needs.
    Signed,
    /// The token is added after signing and is not covered by it. Only the
    /// legacy form of the test suite's `post-sts-header-after` vector uses it.
    AddedAfterSigning,
}

/// Where the signature is carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureLocation {
    /// In the `Authorization` header, with `X-Amz-Date` as a header.
    Headers,
    /// In the query string (a presigned request), valid for `expires_in`
    /// seconds.
    QueryParams {
        /// The `X-Amz-Expires` value.
        expires_in: u64,
    },
}

/// Everything besides the request that determines a signature.
#[derive(Debug, Clone, Copy)]
pub struct SigningParams<'a> {
    /// The credentials.
    pub credentials: SigningCredentials<'a>,
    /// The region (`us-east-1`).
    pub region: &'a str,
    /// The signing name of the service (`ec2`).
    pub service: &'a str,
    /// The signing time.
    pub time: DateTime<Utc>,
    /// Whether the canonical URI has its dot segments and empty segments
    /// removed (every service except S3).
    pub normalize_path: bool,
    /// Whether an `x-amz-content-sha256` header carrying the payload hash is
    /// added and signed.
    pub sign_body: bool,
    /// Where the session token goes.
    pub token_placement: SessionTokenPlacement,
    /// Where the signature goes.
    pub location: SignatureLocation,
}

/// The request to sign. `path` is the raw request target as it appears on the
/// request line (it may carry a query string after `?`); its bytes are
/// URI-encoded by the signer, so it must not be pre-encoded.
#[derive(Debug, Clone, Default)]
pub struct SignableRequest {
    /// The HTTP method.
    pub method: String,
    /// The raw request target (path and optional query).
    pub path: String,
    /// The request headers, in order, as `(name, value)`. A repeated name
    /// is a repeated header.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

/// The result of signing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningOutput {
    /// The canonical request (step 1 of the algorithm).
    pub canonical_request: String,
    /// The string to sign (step 3).
    pub string_to_sign: String,
    /// The hex signature (step 5).
    pub signature: String,
    /// The `SignedHeaders` value.
    pub signed_headers: String,
    /// Headers the caller must add to the request, in this order.
    pub headers_to_add: Vec<(String, String)>,
    /// Query parameters the caller must append to the request (presigned
    /// mode), already URI-encoded, in this order.
    pub query_to_add: Vec<(String, String)>,
}

impl SigningOutput {
    /// The `Authorization` header value (header mode only).
    pub fn authorization(&self) -> Option<&str> {
        self.headers_to_add
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.as_str())
    }
}

/// Sign `request` with `params`.
pub fn sign(request: &SignableRequest, params: &SigningParams<'_>) -> SigningOutput {
    let amz_date = params.time.format("%Y%m%dT%H%M%SZ").to_string();
    let datestamp = params.time.format("%Y%m%d").to_string();
    let scope = format!(
        "{datestamp}/{}/{}/aws4_request",
        params.region, params.service
    );
    let payload_hash = hex_sha256(&request.body);
    let token = params.credentials.session_token.filter(|t| !t.is_empty());
    let token_signed = token.is_some() && params.token_placement == SessionTokenPlacement::Signed;

    let (raw_path, raw_query) = match request.path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (request.path.as_str(), None),
    };

    // Headers that take part in the signature: the request's own, plus the
    // ones the algorithm adds in header mode.
    let mut headers: Vec<(String, String)> = request.headers.clone();
    let mut headers_to_add: Vec<(String, String)> = Vec::new();
    if params.location == SignatureLocation::Headers {
        headers_to_add.push(("X-Amz-Date".to_string(), amz_date.clone()));
        if params.sign_body {
            headers_to_add.push(("X-Amz-Content-Sha256".to_string(), payload_hash.clone()));
        }
        if let (true, Some(token)) = (token_signed, token) {
            headers_to_add.push(("X-Amz-Security-Token".to_string(), token.to_string()));
        }
        headers.extend(headers_to_add.iter().cloned());
    }
    let canonical_headers = canonical_headers(&headers);
    let signed_headers = canonical_headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");

    // The canonical query string: the request's own parameters, plus the
    // presigning parameters in query mode.
    let mut query: Vec<(String, String)> = raw_query.map(parse_query).unwrap_or_default();
    let mut query_to_add: Vec<(String, String)> = Vec::new();
    if let SignatureLocation::QueryParams { expires_in } = params.location {
        let credential = format!("{}/{scope}", params.credentials.access_key_id);
        query_to_add.push(("X-Amz-Algorithm".to_string(), ALGORITHM.to_string()));
        query_to_add.push((
            "X-Amz-Credential".to_string(),
            uri_encode(&credential, true),
        ));
        query_to_add.push(("X-Amz-Date".to_string(), amz_date.clone()));
        query_to_add.push((
            "X-Amz-SignedHeaders".to_string(),
            uri_encode(&signed_headers, true),
        ));
        query_to_add.push(("X-Amz-Expires".to_string(), expires_in.to_string()));
        if let (true, Some(token)) = (token_signed, token) {
            query_to_add.push(("X-Amz-Security-Token".to_string(), uri_encode(token, true)));
        }
        query.extend(query_to_add.iter().cloned());
    }
    query.sort();
    let canonical_query =
        query.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");

    let canonical_uri = canonical_uri(raw_path, params.normalize_path);
    let canonical_header_block: String = canonical_headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let canonical_request = format!(
        "{}\n{canonical_uri}\n{canonical_query}\n{canonical_header_block}\n{signed_headers}\n{payload_hash}",
        request.method
    );
    let string_to_sign = format!(
        "{ALGORITHM}\n{amz_date}\n{scope}\n{}",
        hex_sha256(canonical_request.as_bytes())
    );
    let signing_key = signing_key(
        params.credentials.secret_access_key,
        &datestamp,
        params.region,
        params.service,
    );
    let signature = hex(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    match params.location {
        SignatureLocation::Headers => {
            if let (false, Some(token)) = (token_signed, token) {
                headers_to_add.push(("X-Amz-Security-Token".to_string(), token.to_string()));
            }
            headers_to_add.push((
                "Authorization".to_string(),
                format!(
                    "{ALGORITHM} Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                    params.credentials.access_key_id
                ),
            ));
        }
        SignatureLocation::QueryParams { .. } => {
            if let (false, Some(token)) = (token_signed, token) {
                query_to_add.push(("X-Amz-Security-Token".to_string(), uri_encode(token, true)));
            }
            query_to_add.push(("X-Amz-Signature".to_string(), signature.clone()));
        }
    }

    SigningOutput {
        canonical_request,
        string_to_sign,
        signature,
        signed_headers,
        headers_to_add,
        query_to_add,
    }
}

/// The derived signing key: `HMAC(HMAC(HMAC(HMAC("AWS4" + secret, date),
/// region), service), "aws4_request")`.
fn signing_key(secret: &str, datestamp: &str, region: &str, service: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), datestamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

/// Canonical headers: names lowercased, values trimmed with internal runs of
/// whitespace collapsed to one space, repeated names joined by `,` in their
/// order of appearance, sorted by name.
fn canonical_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        let name = name.trim().to_ascii_lowercase();
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        match out.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, existing)) => {
                existing.push(',');
                existing.push_str(&value);
            }
            None => out.push((name, value)),
        }
    }
    // A stable sort keeps the joined values' order; names are unique here.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The canonical URI: the path's bytes URI-encoded (`/` kept), after removing
/// dot segments and empty segments when `normalize` is set.
fn canonical_uri(raw_path: &str, normalize: bool) -> String {
    let path = if raw_path.is_empty() { "/" } else { raw_path };
    let path = if normalize {
        normalize_path(path)
    } else {
        path.to_string()
    };
    uri_encode(&path, false)
}

/// RFC 3986 §5.2.4 dot-segment removal plus collapsing of empty segments,
/// keeping a trailing slash.
fn normalize_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = format!("/{}", segments.join("/"));
    if out != "/" && path.ends_with('/') {
        out.push('/');
    }
    out
}

/// Parse a raw query string into URI-encoded `(key, value)` pairs. Each
/// component is percent-decoded first, so an already-encoded and a raw
/// spelling canonicalize identically.
fn parse_query(raw: &str) -> Vec<(String, String)> {
    raw.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (
                uri_encode(&percent_decode(k), true),
                uri_encode(&percent_decode(v), true),
            )
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// SigV4 URI encoding: every byte except the unreserved characters
/// (`A-Z a-z 0-9 - _ . ~`) becomes `%XX` (uppercase hex); `/` is kept unless
/// `encode_slash` is set.
pub fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if !encode_slash => out.push('/'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// HMAC-SHA256 (RFC 2104) over SHA-256's 64-byte block.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut key = if key.len() > 64 {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    key.resize(64, 0);
    let ipad: Vec<u8> = key.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(inner);
    outer.finalize().to_vec()
}

/// Lowercase hex SHA-256 of `data`.
pub fn hex_sha256(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_path_matches_the_suite_cases() {
        assert_eq!(normalize_path("/example/.."), "/");
        assert_eq!(normalize_path("/example1/example2/../.."), "/");
        assert_eq!(normalize_path("/./"), "/");
        assert_eq!(normalize_path("//example//"), "/example/");
        assert_eq!(normalize_path("//"), "/");
        assert_eq!(normalize_path("/./example"), "/example");
    }

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        // RFC 4231 §4.3, test case 2.
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn percent_decode_round_trips_encoded_bytes() {
        assert_eq!(percent_decode("%E1%88%B4"), "\u{1234}");
        assert_eq!(percent_decode("a%2"), "a%2");
    }
}
