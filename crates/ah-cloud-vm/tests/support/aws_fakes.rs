// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording stand-ins for AWS's STS, IAM and EC2 query endpoints, shared by
//! the AWP1 credential tests.
//!
//! These are the `allowed_mocks` of the AWS provisioning campaign: AWS has no
//! local mode for STS or IAM, and EC2 costs money. They are deliberately
//! strict where the real services are:
//!
//! - every signed request is **verified**: the fake recomputes the SigV4
//!   signature from the recorded bytes with the secret it issued for the
//!   signing key id, so a request signed with the wrong key, or with a
//!   session whose token does not match, is refused with `403`, exactly as
//!   AWS refuses it;
//! - STS enforces the organisation-style rules the contract relies on: a
//!   session policy is required, the duration is 900 to 3600 seconds, the
//!   session name has STS's character set, and only the roles it was told
//!   about may be assumed (anything else is `AccessDenied`).
//!
//! The responses follow the API reference's shapes
//! (<https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRole.html>,
//! <https://docs.aws.amazon.com/IAM/latest/APIReference/API_CreateAccessKey.html>).

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_cloud_vm::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
};

use super::parse_form;

/// A credential the fakes accept as a signer.
#[derive(Debug, Clone)]
pub struct KeyRecord {
    /// The secret access key.
    pub secret: String,
    /// The session token a temporary credential must present.
    pub token: Option<String>,
    /// The ARN `GetCallerIdentity` reports for it.
    pub arn: String,
}

/// Every credential the fakes accept, by access key id. Shared between the
/// STS, IAM and EC2 fakes of one test so that a session STS issues is a valid
/// signer at EC2, and a key IAM creates is a valid signer at STS.
pub type KeyStore = Arc<Mutex<BTreeMap<String, KeyRecord>>>;

/// A fresh store.
pub fn key_store() -> KeyStore {
    Arc::new(Mutex::new(BTreeMap::new()))
}

/// An ordered log of what happened across the fakes and the code under test,
/// so a test can assert the order of calls made to different endpoints.
pub type EventLog = Arc<Mutex<Vec<String>>>;

/// A fresh log.
pub fn event_log() -> EventLog {
    Arc::new(Mutex::new(Vec::new()))
}

/// Append to a log.
pub fn push_event(log: &EventLog, event: impl Into<String>) {
    log.lock().unwrap().push(event.into());
}

fn xml(status: u16, body: String) -> CannedResponse {
    CannedResponse {
        status,
        body,
        content_type: "text/xml",
    }
}

/// An STS/IAM style error document.
pub fn error_response(status: u16, code: &str, message: &str) -> CannedResponse {
    xml(
        status,
        format!(
            "<ErrorResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><Error>\
             <Type>Sender</Type><Code>{code}</Code><Message>{message}</Message></Error>\
             <RequestId>fake-request</RequestId></ErrorResponse>"
        ),
    )
}

/// Recompute the SigV4 signature of a recorded request and return the access
/// key id that signed it, or why the request is not validly signed.
pub fn verify_sigv4(
    req: &CapturedRequest,
    service: &str,
    keys: &KeyStore,
    base_url: &str,
) -> Result<String, String> {
    let auth = req
        .headers
        .get("authorization")
        .ok_or_else(|| "no Authorization header".to_string())?;
    let credential = auth
        .split("Credential=")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .ok_or_else(|| "no Credential in Authorization".to_string())?;
    let mut parts = credential.split('/');
    let key_id = parts.next().unwrap_or_default().to_string();
    let _date = parts.next();
    let region = parts.next().unwrap_or_default().to_string();
    let scope_service = parts.next().unwrap_or_default();
    if scope_service != service {
        return Err(format!("signed for `{scope_service}`, not `{service}`"));
    }
    let record = keys
        .lock()
        .unwrap()
        .get(&key_id)
        .cloned()
        .ok_or_else(|| format!("unknown access key id {key_id}"))?;
    let presented = req.headers.get("x-amz-security-token").cloned();
    if presented != record.token {
        return Err(format!("the session token for {key_id} does not match"));
    }
    let amz_date = req.headers.get("x-amz-date").ok_or_else(|| "no X-Amz-Date".to_string())?;
    let time = chrono::NaiveDateTime::parse_from_str(amz_date, "%Y%m%dT%H%M%SZ")
        .map_err(|e| e.to_string())?
        .and_utc();
    let host = base_url.trim_start_matches("http://").to_string();
    let out = ah_cloud_vm::sigv4::sign(
        &SignableRequest {
            method: "POST".into(),
            path: "/".into(),
            headers: vec![
                ("Host".into(), host),
                (
                    "Content-Type".into(),
                    req.headers.get("content-type").cloned().unwrap_or_default(),
                ),
            ],
            body: req.body.clone(),
        },
        &SigningParams {
            credentials: SigningCredentials {
                access_key_id: &key_id,
                secret_access_key: &record.secret,
                session_token: record.token.as_deref(),
            },
            region: &region,
            service,
            time,
            normalize_path: true,
            sign_body: true,
            token_placement: SessionTokenPlacement::Signed,
            location: SignatureLocation::Headers,
        },
    );
    if out.authorization() == Some(auth.as_str()) {
        Ok(key_id)
    } else {
        Err(format!("the signature of {key_id} does not verify"))
    }
}

/// One `AssumeRole*` the fake STS accepted.
#[derive(Debug, Clone)]
pub struct IssuedSession {
    /// The action (`AssumeRole`, `AssumeRoleWithWebIdentity`).
    pub action: String,
    /// The parsed request form.
    pub form: BTreeMap<String, String>,
    /// The key id that signed the request (`None` for the unsigned action).
    pub signer: Option<String>,
    /// The session's access key id.
    pub access_key_id: String,
}

/// The fake STS.
pub struct StsFake {
    /// The endpoint.
    pub server: MockServer,
    state: Arc<StsState>,
}

struct StsState {
    keys: KeyStore,
    events: EventLog,
    allowed_roles: Mutex<BTreeSet<String>>,
    web_identity_token: Mutex<Option<String>>,
    issued: Mutex<Vec<IssuedSession>>,
    rejected: Mutex<Vec<(String, String)>>,
    /// Key ids whose `GetCallerIdentity` is refused (a replacement key that
    /// does not verify).
    unusable_keys: Mutex<BTreeSet<String>>,
    counter: AtomicU32,
    account: String,
    base_url: Mutex<String>,
}

impl StsFake {
    /// Start a fake STS for `account` that accepts the signers in `keys`.
    pub fn start(keys: KeyStore, events: EventLog, account: &str) -> Self {
        let server = MockServer::start();
        let state = Arc::new(StsState {
            keys,
            events,
            allowed_roles: Mutex::new(BTreeSet::new()),
            web_identity_token: Mutex::new(None),
            issued: Mutex::new(Vec::new()),
            rejected: Mutex::new(Vec::new()),
            unusable_keys: Mutex::new(BTreeSet::new()),
            counter: AtomicU32::new(0),
            account: account.to_string(),
            base_url: Mutex::new(server.base_url.clone()),
        });
        let handler_state = state.clone();
        server.route(Method::Post, "/", move |req: &CapturedRequest| {
            handle_sts(&handler_state, req)
        });
        Self { server, state }
    }

    /// The endpoint URL.
    pub fn url(&self) -> &str {
        &self.server.base_url
    }

    /// Allow `role_arn` to be assumed.
    pub fn allow_role(&self, role_arn: &str) {
        self.state.allowed_roles.lock().unwrap().insert(role_arn.to_string());
    }

    /// The OIDC token `AssumeRoleWithWebIdentity` accepts.
    pub fn accept_web_identity_token(&self, token: &str) {
        *self.state.web_identity_token.lock().unwrap() = Some(token.to_string());
    }

    /// Make `GetCallerIdentity` refuse `key_id`.
    pub fn refuse_identity_of(&self, key_id: &str) {
        self.state.unusable_keys.lock().unwrap().insert(key_id.to_string());
    }

    /// The sessions issued so far.
    pub fn issued(&self) -> Vec<IssuedSession> {
        self.state.issued.lock().unwrap().clone()
    }

    /// The requests refused so far, as `(code, message)`.
    pub fn rejected(&self) -> Vec<(String, String)> {
        self.state.rejected.lock().unwrap().clone()
    }
}

fn reject(state: &StsState, status: u16, code: &str, message: &str) -> CannedResponse {
    state.rejected.lock().unwrap().push((code.to_string(), message.to_string()));
    error_response(status, code, message)
}

fn handle_sts(state: &StsState, req: &CapturedRequest) -> CannedResponse {
    let form = parse_form(&req.body);
    let action = form.get("Action").cloned().unwrap_or_default();
    push_event(&state.events, format!("sts:{action}"));
    let base_url = state.base_url.lock().unwrap().clone();
    match action.as_str() {
        "AssumeRole" | "AssumeRoleWithWebIdentity" => {
            let signer = if action == "AssumeRole" {
                match verify_sigv4(req, "sts", &state.keys, &base_url) {
                    Ok(id) => Some(id),
                    Err(e) => return reject(state, 403, "InvalidClientTokenId", &e),
                }
            } else {
                None
            };
            let role = form.get("RoleArn").cloned().unwrap_or_default();
            // The recording endpoint's own rules (the vacuity guard of the
            // AWP1 resolver test exercises them with a hand-made bad request).
            let Some(policy) = form.get("Policy") else {
                return reject(
                    state,
                    400,
                    "ValidationError",
                    "a session policy is required",
                );
            };
            if serde_json::from_str::<serde_json::Value>(policy).is_err() || policy.len() > 2048 {
                return reject(
                    state,
                    400,
                    "MalformedPolicyDocument",
                    "the session policy is not valid",
                );
            }
            let seconds: u32 =
                form.get("DurationSeconds").and_then(|d| d.parse().ok()).unwrap_or(3600);
            if !(900..=3600).contains(&seconds) {
                return reject(
                    state,
                    400,
                    "ValidationError",
                    &format!("DurationSeconds {seconds} is outside 900..3600"),
                );
            }
            let name = form.get("RoleSessionName").cloned().unwrap_or_default();
            if name.len() < 2
                || name.len() > 64
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || "+=,.@_-".contains(c))
            {
                return reject(
                    state,
                    400,
                    "ValidationError",
                    &format!("RoleSessionName `{name}` is invalid"),
                );
            }
            if action == "AssumeRoleWithWebIdentity" {
                let expected = state.web_identity_token.lock().unwrap().clone();
                if form.get("WebIdentityToken").cloned() != expected || expected.is_none() {
                    return reject(
                        state,
                        403,
                        "InvalidIdentityToken",
                        "the web identity token is not accepted",
                    );
                }
            }
            if !state.allowed_roles.lock().unwrap().contains(&role) {
                return reject(
                    state,
                    403,
                    "AccessDenied",
                    &format!("not authorized to perform: sts:{action} on resource: {role}"),
                );
            }
            let n = state.counter.fetch_add(1, Ordering::SeqCst) + 1;
            let key_id = format!("ASIAFAKESESSION{n:05}");
            // The session's principal, as STS reports it in
            // `AssumedRoleUser/Arn`: the role's name (its path dropped) and
            // the session name.
            let role_name = role.rsplit('/').next().unwrap_or_default();
            let principal = format!(
                "arn:aws:sts::{}:assumed-role/{role_name}/{name}",
                state.account
            );
            let secret = format!("fake-session-secret-{n:05}-{}", "x".repeat(10));
            let token = format!("fake-session-token-{n:05}");
            state.keys.lock().unwrap().insert(
                key_id.clone(),
                KeyRecord {
                    secret: secret.clone(),
                    token: Some(token.clone()),
                    arn: principal.clone(),
                },
            );
            state.issued.lock().unwrap().push(IssuedSession {
                action: action.clone(),
                form: form.clone(),
                signer,
                access_key_id: key_id.clone(),
            });
            let expiration = (chrono::Utc::now() + chrono::Duration::seconds(i64::from(seconds)))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            xml(
                200,
                format!(
                    "<{action}Response xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\">\
                     <{action}Result><Credentials><AccessKeyId>{key_id}</AccessKeyId>\
                     <SecretAccessKey>{secret}</SecretAccessKey><SessionToken>{token}</SessionToken>\
                     <Expiration>{expiration}</Expiration></Credentials>\
                     <AssumedRoleUser><AssumedRoleId>AROAFAKEROLE:{name}</AssumedRoleId>\
                     <Arn>{principal}</Arn></AssumedRoleUser></{action}Result>\
                     </{action}Response>"
                ),
            )
        }
        "GetCallerIdentity" => {
            let key_id = match verify_sigv4(req, "sts", &state.keys, &base_url) {
                Ok(id) => id,
                Err(e) => return reject(state, 403, "InvalidClientTokenId", &e),
            };
            if state.unusable_keys.lock().unwrap().contains(&key_id) {
                return reject(
                    state,
                    403,
                    "InvalidClientTokenId",
                    "the security token is invalid",
                );
            }
            let arn = state
                .keys
                .lock()
                .unwrap()
                .get(&key_id)
                .map(|r| r.arn.clone())
                .unwrap_or_default();
            xml(
                200,
                format!(
                    "<GetCallerIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\">\
                     <GetCallerIdentityResult><Arn>{arn}</Arn><UserId>AIDAFAKE</UserId>\
                     <Account>{}</Account></GetCallerIdentityResult></GetCallerIdentityResponse>",
                    state.account
                ),
            )
        }
        other => reject(
            state,
            400,
            "InvalidAction",
            &format!("unexpected action {other}"),
        ),
    }
}

/// The fake IAM: one user, with the access keys it holds.
pub struct IamFake {
    /// The endpoint.
    pub server: MockServer,
    state: Arc<IamState>,
}

struct IamState {
    keys: KeyStore,
    events: EventLog,
    /// The user's access key ids, in creation order.
    user_keys: Mutex<Vec<String>>,
    user_arn: String,
    counter: AtomicU32,
    base_url: Mutex<String>,
    /// Calls that were refused, as `(action, reason)`.
    refused: Mutex<Vec<(String, String)>>,
}

impl IamFake {
    /// Start a fake IAM for the user `user_arn` who holds `initial_keys`
    /// (already registered in `keys`).
    pub fn start(keys: KeyStore, events: EventLog, user_arn: &str, initial_keys: &[&str]) -> Self {
        let server = MockServer::start();
        let state = Arc::new(IamState {
            keys,
            events,
            user_keys: Mutex::new(initial_keys.iter().map(|k| k.to_string()).collect()),
            user_arn: user_arn.to_string(),
            counter: AtomicU32::new(0),
            base_url: Mutex::new(server.base_url.clone()),
            refused: Mutex::new(Vec::new()),
        });
        let handler_state = state.clone();
        server.route(Method::Post, "/", move |req: &CapturedRequest| {
            handle_iam(&handler_state, req)
        });
        Self { server, state }
    }

    /// The endpoint URL.
    pub fn url(&self) -> &str {
        &self.server.base_url
    }

    /// The access key ids the user holds now.
    pub fn user_keys(&self) -> Vec<String> {
        self.state.user_keys.lock().unwrap().clone()
    }

    /// Refused calls, as `(action, reason)`.
    pub fn refused(&self) -> Vec<(String, String)> {
        self.state.refused.lock().unwrap().clone()
    }

    /// The id the next `CreateAccessKey` will issue.
    pub fn next_key_id(&self) -> String {
        format!(
            "AKIAFAKEROTATED{:05}",
            self.state.counter.load(Ordering::SeqCst) + 1
        )
    }
}

fn handle_iam(state: &IamState, req: &CapturedRequest) -> CannedResponse {
    let form = parse_form(&req.body);
    let action = form.get("Action").cloned().unwrap_or_default();
    let base_url = state.base_url.lock().unwrap().clone();
    let signer = match verify_sigv4(req, "iam", &state.keys, &base_url) {
        Ok(id) => id,
        Err(e) => {
            state.refused.lock().unwrap().push((action.clone(), e.clone()));
            return error_response(403, "InvalidClientTokenId", &e);
        }
    };
    let mine = state.user_keys.lock().unwrap().contains(&signer);
    if !mine {
        let reason = format!("{signer} is not a key of the user");
        state.refused.lock().unwrap().push((action.clone(), reason.clone()));
        return error_response(403, "AccessDenied", &reason);
    }
    match action.as_str() {
        "ListAccessKeys" => {
            push_event(&state.events, "iam:ListAccessKeys");
            let members: String = state
                .user_keys
                .lock()
                .unwrap()
                .iter()
                .map(|k| {
                    format!(
                        "<member><AccessKeyId>{k}</AccessKeyId><Status>Active</Status></member>"
                    )
                })
                .collect();
            xml(
                200,
                format!(
                    "<ListAccessKeysResponse xmlns=\"https://iam.amazonaws.com/doc/2010-05-08/\">\
                     <ListAccessKeysResult><AccessKeyMetadata>{members}</AccessKeyMetadata>\
                     <IsTruncated>false</IsTruncated></ListAccessKeysResult></ListAccessKeysResponse>"
                ),
            )
        }
        "CreateAccessKey" => {
            let mut user_keys = state.user_keys.lock().unwrap();
            if user_keys.len() >= 2 {
                state.refused.lock().unwrap().push((action.clone(), "LimitExceeded".into()));
                return error_response(
                    409,
                    "LimitExceeded",
                    "Cannot exceed quota for AccessKeysPerUser: 2",
                );
            }
            let n = state.counter.fetch_add(1, Ordering::SeqCst) + 1;
            let id = format!("AKIAFAKEROTATED{n:05}");
            let secret = format!("fakeRotatedSecret{n:05}{}", "A".repeat(18));
            push_event(&state.events, format!("iam:CreateAccessKey:{id}"));
            state.keys.lock().unwrap().insert(
                id.clone(),
                KeyRecord {
                    secret: secret.clone(),
                    token: None,
                    arn: state.user_arn.clone(),
                },
            );
            user_keys.push(id.clone());
            xml(
                200,
                format!(
                    "<CreateAccessKeyResponse xmlns=\"https://iam.amazonaws.com/doc/2010-05-08/\">\
                     <CreateAccessKeyResult><AccessKey><UserName>ah-provisioner</UserName>\
                     <AccessKeyId>{id}</AccessKeyId><Status>Active</Status>\
                     <SecretAccessKey>{secret}</SecretAccessKey></AccessKey></CreateAccessKeyResult>\
                     </CreateAccessKeyResponse>"
                ),
            )
        }
        "DeleteAccessKey" => {
            let id = form.get("AccessKeyId").cloned().unwrap_or_default();
            push_event(&state.events, format!("iam:DeleteAccessKey:{id}"));
            state.user_keys.lock().unwrap().retain(|k| *k != id);
            state.keys.lock().unwrap().remove(&id);
            xml(
                200,
                "<DeleteAccessKeyResponse xmlns=\"https://iam.amazonaws.com/doc/2010-05-08/\">\
                 <ResponseMetadata><RequestId>fake</RequestId></ResponseMetadata></DeleteAccessKeyResponse>"
                    .to_string(),
            )
        }
        other => {
            state.refused.lock().unwrap().push((other.to_string(), "unexpected".into()));
            error_response(400, "InvalidAction", &format!("unexpected action {other}"))
        }
    }
}

/// One instance the fake EC2 account holds.
#[derive(Debug, Clone)]
pub struct FakeInstance {
    /// `instanceId`.
    pub id: String,
    /// `instanceType`.
    pub instance_type: String,
    /// `instanceState/name`.
    pub state: String,
    /// `tagSet`.
    pub tags: BTreeMap<String, String>,
}

/// The `defaultVCpus` the fake's `DescribeInstanceTypes` reports (the
/// published values of these types).
pub const FAKE_INSTANCE_TYPES: &[(&str, u32)] = &[
    ("t3.micro", 2),
    ("t3.small", 2),
    ("t3.medium", 2),
    ("m5.large", 2),
    ("m5.xlarge", 4),
    ("m5.2xlarge", 8),
    ("c5.4xlarge", 16),
];

/// The fake EC2 account's state.
#[derive(Default)]
struct Ec2Account {
    /// The instances the account holds, in creation order.
    instances: Vec<FakeInstance>,
    /// The most instances one `DescribeInstances` page returns, whatever
    /// `MaxResults` asks for (to exercise pagination); `None` is no cap.
    page_size: Option<usize>,
    /// Whether a `RunInstances` adds its instance (with the request's type
    /// and instance tags) to [`Self::instances`].
    record_launches: bool,
    launched: u32,
}

/// The fake EC2: records every request and verifies its signature against the
/// shared key store. Answers `DescribeInstances` with the instances the
/// account holds (none unless seeded), honouring the `tag:<key>`,
/// `instance-state-name` and `instance-id` filters and `InstanceId.N`, and
/// paginating with `MaxResults` and `NextToken` as EC2 does;
/// `DescribeInstanceTypes` with [`FAKE_INSTANCE_TYPES`]; `DescribeImages`
/// with one image, `RunInstances` with one instance and `CreateImage` with
/// one image id.
///
/// [`Ec2Fake::start`] answers every `RunInstances` with the same instance and
/// every `CreateImage` with the same image, as the AWP1 tests expect.
/// [`Ec2Fake::start_numbered`] (the AWP2 ledger tests) answers each create
/// with fresh ids, as EC2 does: `RunInstances` returns an instance with a
/// root volume and a network interface (`i-`, `vol-` and `eni-0awp2l<n>`),
/// `CreateImage` an image (`ami-0awp2l<n>`); every id it returned is kept
/// ([`Ec2Fake::created_ids`]), and `DeregisterImage` of an image named by
/// [`Ec2Fake::refuse_deregister`] fails.
pub struct Ec2Fake {
    /// The endpoint.
    pub server: MockServer,
    signers: Arc<Mutex<Vec<Result<String, String>>>>,
    created: Arc<Mutex<Vec<(String, String)>>>,
    refused_images: Arc<Mutex<BTreeSet<String>>>,
    account: Arc<Mutex<Ec2Account>>,
}

/// EC2's filter semantics: an instance matches when, for every filter, one
/// of its values matches (values OR-ed, filters AND-ed).
fn instance_matches(form: &BTreeMap<String, String>, instance: &FakeInstance) -> bool {
    let ids: Vec<&String> = (1..).map_while(|n| form.get(&format!("InstanceId.{n}"))).collect();
    if !ids.is_empty() && !ids.contains(&&instance.id) {
        return false;
    }
    for f in 1.. {
        let Some(name) = form.get(&format!("Filter.{f}.Name")) else {
            break;
        };
        let values: Vec<&String> =
            (1..).map_while(|n| form.get(&format!("Filter.{f}.Value.{n}"))).collect();
        let actual = if let Some(key) = name.strip_prefix("tag:") {
            instance.tags.get(key)
        } else if name == "instance-state-name" {
            Some(&instance.state)
        } else if name == "instance-id" {
            Some(&instance.id)
        } else {
            // Refused up front by `describe_instances`.
            None
        };
        if !actual.is_some_and(|a| values.contains(&a)) {
            return false;
        }
    }
    true
}

fn describe_instances(account: &Ec2Account, form: &BTreeMap<String, String>) -> CannedResponse {
    for f in 1.. {
        let Some(name) = form.get(&format!("Filter.{f}.Name")) else {
            break;
        };
        if !name.starts_with("tag:") && name != "instance-state-name" && name != "instance-id" {
            return error_response(
                400,
                "InvalidParameterValue",
                &format!("the fake EC2 does not know the filter {name}"),
            );
        }
    }
    let matching: Vec<&FakeInstance> =
        account.instances.iter().filter(|i| instance_matches(form, i)).collect();
    let start: usize = form.get("NextToken").map_or(0, |t| {
        t.strip_prefix("fake-page-")
            .and_then(|n| n.parse().ok())
            .expect("a NextToken the fake issued")
    });
    let mut size = form.get("MaxResults").map_or(usize::MAX, |m| m.parse().unwrap());
    if let Some(cap) = account.page_size {
        size = size.min(cap);
    }
    let end = start.saturating_add(size).min(matching.len());
    let items: String = matching[start.min(end)..end]
        .iter()
        .map(|i| {
            let tags: String = i
                .tags
                .iter()
                .map(|(k, v)| format!("<item><key>{k}</key><value>{v}</value></item>"))
                .collect();
            format!(
                "<item><reservationId>r-{id}</reservationId><instancesSet><item>\
                 <instanceId>{id}</instanceId><instanceType>{ty}</instanceType>\
                 <instanceState><code>16</code><name>{state}</name></instanceState>\
                 <tagSet>{tags}</tagSet></item></instancesSet></item>",
                id = i.id,
                ty = i.instance_type,
                state = i.state,
            )
        })
        .collect();
    let next = if end < matching.len() {
        format!("<nextToken>fake-page-{end}</nextToken>")
    } else {
        String::new()
    };
    CannedResponse::ok_xml(format!(
        "<DescribeInstancesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
         <reservationSet>{items}</reservationSet>{next}</DescribeInstancesResponse>"
    ))
}

fn describe_instance_types(form: &BTreeMap<String, String>) -> CannedResponse {
    let mut items = String::new();
    for n in 1.. {
        let Some(name) = form.get(&format!("InstanceType.{n}")) else {
            break;
        };
        // EC2 refuses the whole request for a type it does not offer.
        let Some((_, vcpus)) = FAKE_INSTANCE_TYPES.iter().find(|(t, _)| t == name) else {
            return error_response(
                400,
                "InvalidInstanceType",
                &format!("The following supplied instance types do not exist: [{name}]"),
            );
        };
        items.push_str(&format!(
            "<item><instanceType>{name}</instanceType><vCpuInfo>\
             <defaultVCpus>{vcpus}</defaultVCpus></vCpuInfo></item>"
        ));
    }
    CannedResponse::ok_xml(format!(
        "<DescribeInstanceTypesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
         <instanceTypeSet>{items}</instanceTypeSet></DescribeInstanceTypesResponse>"
    ))
}

/// The tags of the request's `instance` `TagSpecification`.
fn instance_tags(form: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    for spec in 1.. {
        let Some(kind) = form.get(&format!("TagSpecification.{spec}.ResourceType")) else {
            break;
        };
        if kind != "instance" {
            continue;
        }
        for n in 1.. {
            let Some(key) = form.get(&format!("TagSpecification.{spec}.Tag.{n}.Key")) else {
                break;
            };
            let value = form
                .get(&format!("TagSpecification.{spec}.Tag.{n}.Value"))
                .cloned()
                .unwrap_or_default();
            tags.insert(key.clone(), value);
        }
    }
    tags
}

impl Ec2Fake {
    /// Start a fake EC2 that verifies signatures against `keys`.
    pub fn start(keys: KeyStore, events: EventLog) -> Self {
        Self::start_with(keys, events, false)
    }

    /// Like [`Self::start`], answering each create with fresh ids.
    pub fn start_numbered(keys: KeyStore, events: EventLog) -> Self {
        Self::start_with(keys, events, true)
    }

    fn start_with(keys: KeyStore, events: EventLog, numbered: bool) -> Self {
        let server = MockServer::start();
        let signers: Arc<Mutex<Vec<Result<String, String>>>> = Arc::new(Mutex::new(Vec::new()));
        let created: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let refused_images: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
        let account: Arc<Mutex<Ec2Account>> = Arc::default();
        let recorded = signers.clone();
        let issued = created.clone();
        let refused = refused_images.clone();
        let counter = Arc::new(AtomicU32::new(0));
        let state = account.clone();
        let base_url = server.base_url.clone();
        server.route(Method::Post, "/", move |req: &CapturedRequest| {
            let form = parse_form(&req.body);
            let action = form.get("Action").cloned().unwrap_or_default();
            push_event(&events, format!("ec2:{action}"));
            let verified = verify_sigv4(req, "ec2", &keys, &base_url);
            recorded.lock().unwrap().push(verified.clone());
            if let Err(e) = verified {
                return error_response(403, "AuthFailure", &e);
            }
            match action.as_str() {
                "DescribeImages" => CannedResponse::ok_xml(
                    "<DescribeImagesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
                     <imagesSet><item><imageId>ami-0awp1</imageId><architecture>x86_64</architecture>\
                     <rootDeviceType>ebs</rootDeviceType><rootDeviceName>/dev/xvda</rootDeviceName>\
                     </item></imagesSet></DescribeImagesResponse>",
                ),
                "RunInstances" if numbered => {
                    let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let (instance, volume, eni) = (
                        format!("i-0awp2l{n:04}"),
                        format!("vol-0awp2l{n:04}"),
                        format!("eni-0awp2l{n:04}"),
                    );
                    let mut account = state.lock().unwrap();
                    if account.record_launches {
                        account.instances.push(FakeInstance {
                            id: instance.clone(),
                            instance_type: form.get("InstanceType").cloned().unwrap_or_default(),
                            state: "pending".into(),
                            tags: instance_tags(&form),
                        });
                    }
                    drop(account);
                    let mut ids = issued.lock().unwrap();
                    ids.push(("instance".into(), instance.clone()));
                    ids.push(("volume".into(), volume.clone()));
                    ids.push(("network-interface".into(), eni.clone()));
                    // The shape of the API reference's example
                    // (https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html).
                    CannedResponse::ok_xml(format!(
                        "<RunInstancesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
                         <instancesSet><item><instanceId>{instance}</instanceId>\
                         <instanceState><code>0</code><name>pending</name></instanceState>\
                         <blockDeviceMapping><item><deviceName>/dev/xvda</deviceName>\
                         <ebs><volumeId>{volume}</volumeId><status>attaching</status>\
                         <deleteOnTermination>true</deleteOnTermination></ebs></item></blockDeviceMapping>\
                         <networkInterfaceSet><item><networkInterfaceId>{eni}</networkInterfaceId>\
                         <privateIpAddress>10.0.0.{n}</privateIpAddress></item></networkInterfaceSet>\
                         </item></instancesSet></RunInstancesResponse>"
                    ))
                }
                "DescribeInstanceTypes" => describe_instance_types(&form),
                "RunInstances" => {
                    let mut account = state.lock().unwrap();
                    let id = if account.record_launches {
                        account.launched += 1;
                        let id = format!("i-0awp1launched{:04}", account.launched);
                        account.instances.push(FakeInstance {
                            id: id.clone(),
                            instance_type: form.get("InstanceType").cloned().unwrap_or_default(),
                            state: "pending".into(),
                            tags: instance_tags(&form),
                        });
                        id
                    } else {
                        "i-0awp1launched".to_string()
                    };
                    CannedResponse::ok_xml(format!(
                        "<RunInstancesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
                         <instancesSet><item><instanceId>{id}</instanceId>\
                         <instanceState><code>0</code><name>pending</name></instanceState></item>\
                         </instancesSet></RunInstancesResponse>"
                    ))
                }
                "CreateImage" if numbered => {
                    let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let image = format!("ami-0awp2l{n:04}");
                    issued.lock().unwrap().push(("image".into(), image.clone()));
                    CannedResponse::ok_xml(format!(
                        "<CreateImageResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
                         <imageId>{image}</imageId></CreateImageResponse>"
                    ))
                }
                "CreateImage" => CannedResponse::ok_xml(
                    "<CreateImageResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
                     <imageId>ami-0awp2created</imageId></CreateImageResponse>",
                ),
                "DeregisterImage"
                    if form
                        .get("ImageId")
                        .is_some_and(|id| refused.lock().unwrap().contains(id)) =>
                {
                    error_response(503, "Unavailable", "the fake refuses this image")
                }
                "DescribeInstances" => describe_instances(&state.lock().unwrap(), &form),
                _ => CannedResponse::ok_xml(
                    "<DescribeInstancesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
                     <reservationSet/></DescribeInstancesResponse>",
                ),
            }
        });
        Self {
            server,
            signers,
            created,
            refused_images,
            account,
        }
    }

    /// Put an instance in the account, as another run or another workload
    /// launched it (no local state of the code under test knows it).
    pub fn seed_instance(&self, id: &str, instance_type: &str, state: &str, tags: &[(&str, &str)]) {
        self.account.lock().unwrap().instances.push(FakeInstance {
            id: id.to_string(),
            instance_type: instance_type.to_string(),
            state: state.to_string(),
            tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        });
    }

    /// Move an instance the account holds to `state`.
    pub fn set_state(&self, id: &str, state: &str) {
        let mut account = self.account.lock().unwrap();
        let instance = account
            .instances
            .iter_mut()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("the fake account holds no {id}"));
        instance.state = state.to_string();
    }

    /// The instances the account holds.
    pub fn instances(&self) -> Vec<FakeInstance> {
        self.account.lock().unwrap().instances.clone()
    }

    /// Cap each `DescribeInstances` page at `size` instances.
    pub fn set_page_size(&self, size: usize) {
        self.account.lock().unwrap().page_size = Some(size);
    }

    /// Make each `RunInstances` add its instance to the account.
    pub fn record_launches(&self) {
        self.account.lock().unwrap().record_launches = true;
    }

    /// The endpoint URL.
    pub fn url(&self) -> &str {
        &self.server.base_url
    }

    /// For each request received, the access key id that signed it, or why
    /// the signature was refused.
    pub fn signers(&self) -> Vec<Result<String, String>> {
        self.signers.lock().unwrap().clone()
    }

    /// The requests received.
    pub fn requests(&self) -> Vec<CapturedRequest> {
        self.server.captured()
    }

    /// Every `(resource type, id)` a numbered fake's creates returned, in
    /// order.
    pub fn created_ids(&self) -> Vec<(String, String)> {
        self.created.lock().unwrap().clone()
    }

    /// Make `DeregisterImage` of `image` fail (`true`) or succeed again.
    pub fn refuse_deregister(&self, image: &str, refuse: bool) {
        let mut refused = self.refused_images.lock().unwrap();
        if refuse {
            refused.insert(image.to_string());
        } else {
            refused.remove(image);
        }
    }
}
