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
    /// `launchTime` (empty: not reported).
    pub launch_time: String,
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

/// One resource the fake EC2 holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeResource {
    /// `instance`, `volume`, `network-interface`, `security-group`, `image`,
    /// `snapshot`, `address` or `key-pair`.
    pub kind: String,
    /// The resource id.
    pub id: String,
    /// Its tags.
    pub tags: BTreeMap<String, String>,
    /// An instance's state (`running`, `terminated`); empty for the others.
    pub state: String,
    /// An instance's type (`InstanceType`); empty for the others.
    pub instance_type: String,
    /// A security group's name; an instance's or a volume's attachment
    /// (the instance for a volume or interface, the groups for an instance);
    /// an image's snapshots; a key pair's name.
    pub links: Vec<String>,
    /// When EC2 says it was created (`launchTime`, `createTime`,
    /// `startTime`, `creationDate`; empty: not reported, as for addresses,
    /// interfaces and groups).
    pub created: String,
    /// The region it lives in; empty: whichever region a request is signed
    /// for (every resource a launch creates). EC2 is regional: a request
    /// signed for another region neither lists nor deletes it.
    pub region: String,
    /// The account that owns it; empty: the caller's. Another account's
    /// image or snapshot (a public or shared one) is listed only by a
    /// describe that does not restrict `Owner` to `self`; no other describe
    /// lists another account's resources, and no delete reaches them.
    pub owner: String,
}

/// The region a request was signed for (its SigV4 credential scope,
/// `<key>/<date>/<region>/<service>/aws4_request`).
fn signing_region(req: &CapturedRequest) -> String {
    req.headers
        .get("authorization")
        .and_then(|auth| auth.split("Credential=").nth(1))
        .and_then(|credential| credential.split('/').nth(2))
        .unwrap_or_default()
        .to_string()
}

/// Whether a request signed for `region` reaches `r` (to delete it, or to
/// list it other than as a public image or snapshot): it is in that region
/// and the caller's account owns it.
fn reachable(r: &FakeResource, region: &str) -> bool {
    (r.region.is_empty() || r.region == region) && r.owner.is_empty()
}

/// Whether a describe of `form`, signed for `region`, lists `r`: what it
/// [`reachable`]s, and another account's image or snapshot in the region
/// unless `Owner.N=self` restricts the describe to the caller's own.
fn listed(r: &FakeResource, region: &str, form: &BTreeMap<String, String>) -> bool {
    let own_only = numbered(form, "Owner").iter().any(|o| o == "self");
    reachable(r, region)
        || ((r.region.is_empty() || r.region == region)
            && matches!(r.kind.as_str(), "image" | "snapshot")
            && !own_only)
}

/// What the fake EC2 holds, and how it misbehaves on request.
#[derive(Debug, Default)]
pub struct Ec2Inventory {
    /// Every resource, terminated instances included (EC2 shows them for a
    /// while).
    pub resources: Vec<FakeResource>,
    /// Keep an instance's volumes after it is terminated (a volume created
    /// without `DeleteOnTermination`, or one detached before termination).
    pub keep_volumes_after_termination: bool,
    /// Answer every `DeleteSecurityGroup` with `DependencyViolation`.
    pub refuse_security_group_deletes: bool,
    /// The most instances one `DescribeInstances` page returns, whatever
    /// `MaxResults` asks for (to exercise pagination); `None` is no cap.
    pub page_size: Option<usize>,
    /// Answer each create with fresh ids, as EC2 does (`i-`, `vol-`, `eni-`
    /// and `ami-0awp2l<n>`, [`Ec2Fake::start_numbered`]).
    numbered: bool,
    /// The numbered mode's counter, shared by `RunInstances` and
    /// `CreateImage`.
    numbered_next: u32,
    /// Every `(resource type, id)` a numbered fake's creates returned.
    issued: Vec<(String, String)>,
    /// The images whose `DeregisterImage` fails.
    refused_images: BTreeSet<String>,
    /// Answer `DescribeVpcs` with no default VPC.
    pub no_default_vpc: bool,
    next: u32,
}

impl Ec2Inventory {
    fn next_id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}-0awp2{:04}", self.next)
    }

    /// The instances the account holds, as the limits' view reads them.
    fn instances(&self) -> Vec<FakeInstance> {
        self.resources
            .iter()
            .filter(|r| r.kind == "instance")
            .map(|r| FakeInstance {
                id: r.id.clone(),
                instance_type: r.instance_type.clone(),
                state: r.state.clone(),
                tags: r.tags.clone(),
                launch_time: r.created.clone(),
            })
            .collect()
    }
}

/// The `TagSpecification.N` of `form` for `kind`.
fn tags_for(form: &BTreeMap<String, String>, kind: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for spec in 1.. {
        let Some(k) = form.get(&format!("TagSpecification.{spec}.ResourceType")) else {
            break;
        };
        if k != kind {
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
            out.insert(key.clone(), value);
        }
    }
    out
}

/// The `Name.N` values of `form` (`InstanceId.1`, `SecurityGroupId.2`, …).
fn numbered(form: &BTreeMap<String, String>, name: &str) -> Vec<String> {
    (1..).map_while(|n| form.get(&format!("{name}.{n}")).cloned()).collect()
}

/// Whether `resource` matches the `Filter.N` of `form` (`tag:<key>`,
/// `tag-key`, `group-name`; other filters are not modelled and fail the
/// request's match).
fn matches_filters(form: &BTreeMap<String, String>, resource: &FakeResource) -> bool {
    (1..)
        .map_while(|n| {
            let name = form.get(&format!("Filter.{n}.Name"))?;
            Some((name.clone(), numbered(form, &format!("Filter.{n}.Value"))))
        })
        .all(|(name, values)| {
            if let Some(key) = name.strip_prefix("tag:") {
                resource.tags.get(key).is_some_and(|v| values.contains(v))
            } else if name == "tag-key" {
                values.iter().any(|k| resource.tags.contains_key(k))
            } else if name == "group-name" {
                resource.links.first().is_some_and(|n| values.contains(n))
            } else {
                false
            }
        })
}

fn tag_set(tags: &BTreeMap<String, String>) -> String {
    let items: String = tags
        .iter()
        .map(|(k, v)| format!("<item><key>{k}</key><value>{v}</value></item>"))
        .collect();
    format!("<tagSet>{items}</tagSet>")
}

fn ec2_error(code: &str, message: &str) -> CannedResponse {
    xml(
        400,
        format!(
            "<Response><Errors><Error><Code>{code}</Code><Message>{message}</Message></Error>\
             </Errors><RequestID>fake</RequestID></Response>"
        ),
    )
}

fn ec2_ok(action: &str, inner: &str) -> CannedResponse {
    CannedResponse::ok_xml(format!(
        "<{action}Response xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">{inner}</{action}Response>"
    ))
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

fn describe_instances(
    inv: &Ec2Inventory,
    form: &BTreeMap<String, String>,
    region: &str,
) -> CannedResponse {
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
    let reachable_ids: BTreeSet<&String> = inv
        .resources
        .iter()
        .filter(|r| r.kind == "instance" && reachable(r, region))
        .map(|r| &r.id)
        .collect();
    let instances = inv.instances();
    let matching: Vec<&FakeInstance> = instances
        .iter()
        .filter(|i| reachable_ids.contains(&i.id) && instance_matches(form, i))
        .collect();
    let start: usize = form.get("NextToken").map_or(0, |t| {
        t.strip_prefix("fake-page-")
            .and_then(|n| n.parse().ok())
            .expect("a NextToken the fake issued")
    });
    let mut size = form.get("MaxResults").map_or(usize::MAX, |m| m.parse().unwrap());
    if let Some(cap) = inv.page_size {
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
                 <instanceState><code>16</code><name>{state}</name></instanceState>{reason}\
                 {launch}<tagSet>{tags}</tagSet></item></instancesSet></item>",
                launch = if i.launch_time.is_empty() {
                    String::new()
                } else {
                    format!("<launchTime>{}</launchTime>", i.launch_time)
                },
                id = i.id,
                ty = i.instance_type,
                state = i.state,
                // Every termination the fake sees is a `TerminateInstances`
                // call (by the code under test or a test's stand-in reaper),
                // whose state reason EC2 reports as
                // `Client.UserInitiatedShutdown`
                // (https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_StateReason.html).
                reason = if i.state == "terminated" {
                    "<stateReason><code>Client.UserInitiatedShutdown</code>\
                     <message>Client.UserInitiatedShutdown: User initiated shutdown</message>\
                     </stateReason>"
                } else {
                    ""
                },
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

/// `DeleteVolume`, `DeleteSnapshot`, `DeleteNetworkInterface`,
/// `ReleaseAddress` and `DeleteKeyPair` against `inv`, refused as EC2 refuses
/// them: a volume or an interface attached to an instance that is not
/// terminated (`VolumeInUse`, `InvalidNetworkInterface.InUse`), a snapshot
/// a registered image is backed by (`InvalidSnapshot.InUse`), and an id the
/// account does not hold (the kind's `NotFound` code).
fn delete_resource(
    inv: &mut Ec2Inventory,
    action: &str,
    form: &BTreeMap<String, String>,
    region: &str,
) -> CannedResponse {
    let (kind, key, not_found) = match action {
        "DeleteVolume" => ("volume", "VolumeId", "InvalidVolume.NotFound"),
        "DeleteSnapshot" => ("snapshot", "SnapshotId", "InvalidSnapshot.NotFound"),
        "DeleteNetworkInterface" => (
            "network-interface",
            "NetworkInterfaceId",
            "InvalidNetworkInterfaceID.NotFound",
        ),
        "ReleaseAddress" => ("address", "AllocationId", "InvalidAllocationID.NotFound"),
        _ => ("key-pair", "KeyPairId", "InvalidKeyPair.NotFound"),
    };
    let by_name = kind == "key-pair" && form.contains_key("KeyName");
    let wanted = if by_name {
        form.get("KeyName").cloned().unwrap_or_default()
    } else {
        form.get(key).cloned().unwrap_or_default()
    };
    // Another region's or another account's resource is not found: EC2 is
    // regional, and an account deletes only what it owns.
    let matches = |r: &FakeResource| {
        r.kind == kind
            && reachable(r, region)
            && if by_name {
                r.links.first() == Some(&wanted)
            } else {
                r.id == wanted
            }
    };
    let Some(target) = inv.resources.iter().find(|r| matches(r)).cloned() else {
        return ec2_error(not_found, &format!("The {kind} '{wanted}' does not exist"));
    };
    let live_instance = |id: &String| {
        inv.resources
            .iter()
            .any(|r| r.kind == "instance" && &r.id == id && r.state != "terminated")
    };
    let refusal = match kind {
        "volume" if target.links.first().is_some_and(live_instance) => Some("VolumeInUse"),
        "network-interface" if target.links.first().is_some_and(live_instance) => {
            Some("InvalidNetworkInterface.InUse")
        }
        "snapshot"
            if inv.resources.iter().any(|r| r.kind == "image" && r.links.contains(&target.id)) =>
        {
            Some("InvalidSnapshot.InUse")
        }
        _ => None,
    };
    if let Some(code) = refusal {
        return ec2_error(code, &format!("{} is in use", target.id));
    }
    inv.resources.retain(|r| !matches(r));
    ec2_ok(action, "<return>true</return>")
}

/// Answer one EC2 request against `inv`.
fn ec2_answer(
    inv: &mut Ec2Inventory,
    action: &str,
    form: &BTreeMap<String, String>,
    region: &str,
) -> CannedResponse {
    let describe = |inv: &Ec2Inventory, kind: &str, set: &str, id_tag: &str| {
        let items: String = inv
            .resources
            .iter()
            .filter(|r| r.kind == kind && listed(r, region, form) && matches_filters(form, r))
            .map(|r| {
                let created = match (kind, r.created.is_empty()) {
                    (_, true) => String::new(),
                    ("volume" | "key-pair", _) => format!("<createTime>{}</createTime>", r.created),
                    ("snapshot", _) => format!("<startTime>{}</startTime>", r.created),
                    ("image", _) => format!("<creationDate>{}</creationDate>", r.created),
                    _ => String::new(),
                };
                let name = match (kind, r.links.first()) {
                    ("key-pair", Some(name)) => format!("<keyName>{name}</keyName>"),
                    _ => String::new(),
                };
                format!(
                    "<item><{id_tag}>{}</{id_tag}>{name}{created}{}</item>",
                    r.id,
                    tag_set(&r.tags)
                )
            })
            .collect();
        ec2_ok(action, &format!("<{set}>{items}</{set}>"))
    };
    let has_tag_filter = (1..)
        .map_while(|n| form.get(&format!("Filter.{n}.Name")))
        .any(|n| n.starts_with("tag:"));
    match action {
        // The base image the launches resolve (shaped as Canonical's plain
        // base, so a plain base lookup finds it too), or the image a launch
        // names (`ImageId.1`), which a contract launch describes for its root
        // device's name.
        "DescribeImages" if !has_tag_filter => {
            let image = form.get("ImageId.1").cloned().unwrap_or_else(|| "ami-0awp1".into());
            ec2_ok(
                action,
                &format!(
                    "<imagesSet><item><imageId>{image}</imageId><architecture>x86_64</architecture>\
                     <rootDeviceType>ebs</rootDeviceType><rootDeviceName>/dev/xvda</rootDeviceName>\
                     <name>ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20261017</name>\
                     <imageOwnerId>099720109477</imageOwnerId><imageState>available</imageState>\
                     <creationDate>2026-10-17T00:00:00.000Z</creationDate></item></imagesSet>"
                ),
            )
        }
        "RunInstances" => {
            let (instance_id, volume, interface) = if inv.numbered {
                inv.numbered_next += 1;
                let n = inv.numbered_next;
                let ids = (
                    format!("i-0awp2l{n:04}"),
                    format!("vol-0awp2l{n:04}"),
                    format!("eni-0awp2l{n:04}"),
                );
                inv.issued.push(("instance".into(), ids.0.clone()));
                inv.issued.push(("volume".into(), ids.1.clone()));
                inv.issued.push(("network-interface".into(), ids.2.clone()));
                ids
            } else {
                let instance = if inv.resources.iter().any(|r| r.kind == "instance") {
                    inv.next_id("i")
                } else {
                    "i-0awp1launched".to_string()
                };
                (instance, inv.next_id("vol"), inv.next_id("eni"))
            };
            let mut groups = numbered(form, "SecurityGroupId");
            groups.extend(numbered(form, "NetworkInterface.1.SecurityGroupId"));
            inv.resources.push(FakeResource {
                kind: "instance".into(),
                id: instance_id.clone(),
                tags: tags_for(form, "instance"),
                state: "running".into(),
                instance_type: form.get("InstanceType").cloned().unwrap_or_default(),
                links: groups,
                created: String::new(),
                region: String::new(),
                owner: String::new(),
            });
            for (kind, id) in [
                ("volume", volume.clone()),
                ("network-interface", interface.clone()),
            ] {
                inv.resources.push(FakeResource {
                    kind: kind.into(),
                    id,
                    tags: tags_for(form, kind),
                    state: String::new(),
                    instance_type: String::new(),
                    links: vec![instance_id.clone()],
                    created: String::new(),
                    region: String::new(),
                    owner: String::new(),
                });
            }
            ec2_ok(
                action,
                // The shape of the API reference's example, with the root
                // volume and the network interface the launch created
                // (https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html).
                &format!(
                    "<instancesSet><item><instanceId>{instance_id}</instanceId>\
                     <instanceState><code>0</code><name>pending</name></instanceState>\
                     <blockDeviceMapping><item><deviceName>/dev/xvda</deviceName>\
                     <ebs><volumeId>{volume}</volumeId><status>attaching</status>\
                     <deleteOnTermination>true</deleteOnTermination></ebs></item></blockDeviceMapping>\
                     <networkInterfaceSet><item><networkInterfaceId>{interface}</networkInterfaceId>\
                     </item></networkInterfaceSet></item></instancesSet>"
                ),
            )
        }
        "CreateImage" => {
            let image = if inv.numbered {
                inv.numbered_next += 1;
                let image = format!("ami-0awp2l{:04}", inv.numbered_next);
                inv.issued.push(("image".into(), image.clone()));
                image
            } else {
                "ami-0awp2created".to_string()
            };
            let snapshot = inv.next_id("snap");
            // The image is backed by its snapshot: `DeleteSnapshot` is
            // refused while the image is registered.
            for (kind, id, links) in [
                ("image", image.clone(), vec![snapshot.clone()]),
                ("snapshot", snapshot, Vec::new()),
            ] {
                inv.resources.push(FakeResource {
                    kind: kind.into(),
                    id,
                    tags: tags_for(form, kind),
                    state: String::new(),
                    instance_type: String::new(),
                    links,
                    created: String::new(),
                    region: String::new(),
                    owner: String::new(),
                });
            }
            ec2_ok(action, &format!("<imageId>{image}</imageId>"))
        }
        "DeregisterImage" => {
            let image = form.get("ImageId").cloned().unwrap_or_default();
            if inv.refused_images.contains(&image) {
                return error_response(503, "Unavailable", "the fake refuses this image");
            }
            inv.resources
                .retain(|r| !(r.kind == "image" && r.id == image && reachable(r, region)));
            ec2_ok(action, "<return>true</return>")
        }
        "CreateSecurityGroup" => {
            let name = form.get("GroupName").cloned().unwrap_or_default();
            if inv
                .resources
                .iter()
                .any(|r| r.kind == "security-group" && r.links.first() == Some(&name))
            {
                return ec2_error(
                    "InvalidGroup.Duplicate",
                    &format!("The security group '{name}' already exists"),
                );
            }
            let id = inv.next_id("sg");
            inv.resources.push(FakeResource {
                kind: "security-group".into(),
                id: id.clone(),
                tags: tags_for(form, "security-group"),
                state: String::new(),
                instance_type: String::new(),
                links: vec![name],
                created: String::new(),
                region: String::new(),
                owner: String::new(),
            });
            ec2_ok(
                action,
                &format!("<return>true</return><groupId>{id}</groupId>"),
            )
        }
        "AuthorizeSecurityGroupIngress" => ec2_ok(action, "<return>true</return>"),
        "DeleteSecurityGroup" => {
            let group = form.get("GroupId").cloned().unwrap_or_default();
            let in_use = inv.resources.iter().any(|r| {
                r.kind == "instance" && r.state != "terminated" && r.links.contains(&group)
            });
            if inv.refuse_security_group_deletes || in_use {
                return ec2_error(
                    "DependencyViolation",
                    &format!("resource {group} has a dependent object"),
                );
            }
            let before = inv.resources.len();
            inv.resources
                .retain(|r| !(r.kind == "security-group" && r.id == group && reachable(r, region)));
            if inv.resources.len() == before {
                return ec2_error(
                    "InvalidGroup.NotFound",
                    &format!("The security group '{group}' does not exist"),
                );
            }
            ec2_ok(action, "<return>true</return>")
        }
        "TerminateInstances" => {
            let named = numbered(form, "InstanceId");
            let mut ids = Vec::new();
            for r in inv.resources.iter_mut() {
                if r.kind == "instance" && named.contains(&r.id) && reachable(r, region) {
                    r.state = "terminated".into();
                    ids.push(r.id.clone());
                }
            }
            let keep_volumes = inv.keep_volumes_after_termination;
            inv.resources.retain(|r| {
                let attached = r.links.first().is_some_and(|i| ids.contains(i));
                !(attached
                    && (r.kind == "network-interface" || (r.kind == "volume" && !keep_volumes)))
            });
            ec2_ok(action, "<instancesSet/>")
        }
        "DeleteVolume"
        | "DeleteSnapshot"
        | "DeleteNetworkInterface"
        | "ReleaseAddress"
        | "DeleteKeyPair" => delete_resource(inv, action, form, region),
        "DescribeInstances" => describe_instances(inv, form, region),
        "DescribeInstanceTypes" => describe_instance_types(form),
        "DescribeVolumes" => describe(inv, "volume", "volumeSet", "volumeId"),
        "DescribeNetworkInterfaces" => describe(
            inv,
            "network-interface",
            "networkInterfaceSet",
            "networkInterfaceId",
        ),
        "DescribeAddresses" => describe(inv, "address", "addressesSet", "allocationId"),
        "DescribeSnapshots" => describe(inv, "snapshot", "snapshotSet", "snapshotId"),
        "DescribeImages" => describe(inv, "image", "imagesSet", "imageId"),
        "DescribeSecurityGroups" => describe(inv, "security-group", "securityGroupInfo", "groupId"),
        "DescribeKeyPairs" => describe(inv, "key-pair", "keySet", "keyPairId"),
        "DescribeSubnets" => ec2_ok(
            action,
            "<subnetSet><item><subnetId>subnet-0awp2</subnetId><vpcId>vpc-0awp2</vpcId></item></subnetSet>",
        ),
        // The region's default VPC (`Filter isDefault=true`), unless a test
        // removed it.
        "DescribeVpcs" if !inv.no_default_vpc => ec2_ok(
            action,
            "<vpcSet><item><vpcId>vpc-0awp2</vpcId><isDefault>true</isDefault></item></vpcSet>",
        ),
        "DescribeVpcs" => ec2_ok(action, "<vpcSet/>"),
        _ => ec2_ok(action, "<return>true</return>"),
    }
}

/// The fake EC2: records every request and verifies its signature against the
/// shared key store. It keeps an inventory ([`Ec2Inventory`]): `RunInstances`
/// creates an instance with a volume and a network interface, `CreateImage`
/// an image and a snapshot, `CreateSecurityGroup` a group, each with the tags
/// of its `TagSpecification`; `TerminateInstances` terminates the instance
/// and deletes its volume and interface; the `Describe*` calls answer from
/// the inventory with the request's tag filters applied. `DescribeImages`
/// without a tag filter answers the one base image the launches resolve.
/// `DescribeInstances` also honours the `instance-state-name` and
/// `instance-id` filters and `InstanceId.N`, and paginates with `MaxResults`
/// and `NextToken` as EC2 does; `DescribeInstanceTypes` answers
/// [`FAKE_INSTANCE_TYPES`]. The `Describe*` answers carry each resource's
/// creation time when it has one ([`FakeResource::created`]).
/// `DeleteVolume`, `DeleteSnapshot`, `DeleteNetworkInterface`,
/// `ReleaseAddress` and `DeleteKeyPair` remove a resource, refused as EC2
/// refuses them while an instance or a registered image still uses it; a
/// test puts resources in the account with [`Ec2Fake::seed_resource`].
/// Regions and accounts are modelled for seeded resources
/// ([`Ec2Fake::seed_resource_at`]): a request signed for another region
/// neither lists nor deletes a resource of one region, and another
/// account's resource is listed only as a public image or snapshot by a
/// describe without `Owner.1=self`, and never deleted.
///
/// [`Ec2Fake::start`] answers the first `RunInstances` with `i-0awp1launched`
/// and every `CreateImage` with the same image, as the AWP1 tests expect.
/// [`Ec2Fake::start_numbered`] (the AWP2 ledger tests) answers each create
/// with fresh ids: `RunInstances` an instance with a root volume and a
/// network interface (`i-`, `vol-` and `eni-0awp2l<n>`), `CreateImage` an
/// image (`ami-0awp2l<n>`); every id it returned is kept
/// ([`Ec2Fake::created_ids`]). `DeregisterImage` of an image named by
/// [`Ec2Fake::refuse_deregister`] fails.
///
/// Each fake owns a temporary directory for the run ledgers of the adapters
/// that launch against it: [`Ec2Fake::config`] is the adapter configuration
/// a test starts from, so a contract launch never writes a ledger into the
/// user's state directory. When the fake is dropped it fails the test if a
/// ledger of a run it saw created was written there all the same (an
/// adapter built with `AwsEc2Config::default()` instead).
pub struct Ec2Fake {
    /// The endpoint.
    pub server: MockServer,
    signers: Arc<Mutex<Vec<Result<String, String>>>>,
    inventory: Arc<Mutex<Ec2Inventory>>,
    /// The run ledgers of the adapters [`Ec2Fake::config`] configures.
    ledger_dir: tempfile::TempDir,
    /// When the fake started, for the drop check.
    started: std::time::SystemTime,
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
        let inventory = Arc::new(Mutex::new(Ec2Inventory {
            numbered,
            ..Ec2Inventory::default()
        }));
        let recorded = signers.clone();
        let held = inventory.clone();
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
            ec2_answer(
                &mut held.lock().unwrap(),
                &action,
                &form,
                &signing_region(req),
            )
        });
        Self {
            server,
            signers,
            inventory,
            ledger_dir: tempfile::tempdir().expect("a temporary ledger directory"),
            started: std::time::SystemTime::now(),
        }
    }

    /// The adapter configuration a test against this fake starts from
    /// (`..ec2.config()`): its endpoint, and its own temporary ledger
    /// directory ([`Self::ledger_dir`]) in place of the user's state
    /// directory.
    pub fn config(&self) -> ah_cloud_vm::aws::AwsEc2Config {
        ah_cloud_vm::aws::AwsEc2Config {
            endpoint_override: Some(self.url().to_string()),
            ledger_dir: Some(self.ledger_dir.path().to_path_buf()),
            ..ah_cloud_vm::aws::AwsEc2Config::default()
        }
    }

    /// The temporary directory [`Self::config`] keeps the run ledgers in.
    pub fn ledger_dir(&self) -> &std::path::Path {
        self.ledger_dir.path()
    }

    /// The runs (`<prefix>run` tag values) of every create request received.
    fn created_runs(&self) -> BTreeSet<String> {
        let mut runs = BTreeSet::new();
        for form in self.server.captured().iter().map(|r| parse_form(&r.body)) {
            for (key, value) in &form {
                let Some(stem) = key.strip_suffix(".Key") else {
                    continue;
                };
                if key.starts_with("TagSpecification.") && value.ends_with("run") {
                    if let Some(run) = form.get(&format!("{stem}.Value")) {
                        runs.insert(run.clone());
                    }
                }
            }
        }
        runs
    }

    /// Change or read the inventory.
    pub fn with_inventory<T>(&self, f: impl FnOnce(&mut Ec2Inventory) -> T) -> T {
        f(&mut self.inventory.lock().unwrap())
    }

    /// Every `(resource type, id)` a numbered fake's creates returned, in
    /// order.
    pub fn created_ids(&self) -> Vec<(String, String)> {
        self.with_inventory(|inv| inv.issued.clone())
    }

    /// Make `DeregisterImage` of `image` fail (`true`) or succeed again.
    pub fn refuse_deregister(&self, image: &str, refuse: bool) {
        self.with_inventory(|inv| {
            if refuse {
                inv.refused_images.insert(image.to_string());
            } else {
                inv.refused_images.remove(image);
            }
        });
    }

    /// Put an instance in the account, as another run or another workload
    /// launched it (no local state of the code under test knows it).
    pub fn seed_instance(&self, id: &str, instance_type: &str, state: &str, tags: &[(&str, &str)]) {
        self.with_inventory(|inv| {
            inv.resources.push(FakeResource {
                kind: "instance".into(),
                id: id.to_string(),
                tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                state: state.to_string(),
                instance_type: instance_type.to_string(),
                links: Vec::new(),
                created: String::new(),
                region: String::new(),
                owner: String::new(),
            })
        });
    }

    /// Put a resource of `kind` in the account (another run's, another
    /// host's, or one no tag marks as managed), with its `links` (see
    /// [`FakeResource::links`]) and the creation time EC2 reports (empty for
    /// none). An instance is `running`. It is seen from every region.
    pub fn seed_resource(
        &self,
        kind: &str,
        id: &str,
        tags: &[(&str, &str)],
        created: &str,
        links: &[&str],
    ) {
        self.seed_resource_at("", "", kind, id, tags, created, links);
    }

    /// [`Self::seed_resource`] in `region` only, owned by `owner` (empty:
    /// the caller's account; see [`FakeResource::region`] and
    /// [`FakeResource::owner`]).
    #[allow(clippy::too_many_arguments)]
    pub fn seed_resource_at(
        &self,
        region: &str,
        owner: &str,
        kind: &str,
        id: &str,
        tags: &[(&str, &str)],
        created: &str,
        links: &[&str],
    ) {
        self.with_inventory(|inv| {
            inv.resources.push(FakeResource {
                kind: kind.to_string(),
                id: id.to_string(),
                tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                state: if kind == "instance" {
                    "running".to_string()
                } else {
                    String::new()
                },
                instance_type: if kind == "instance" {
                    "t3.small".to_string()
                } else {
                    String::new()
                },
                links: links.iter().map(|l| l.to_string()).collect(),
                created: created.to_string(),
                region: region.to_string(),
                owner: owner.to_string(),
            })
        });
    }

    /// Whether the account holds `kind` `id` (an instance: not terminated).
    pub fn holds(&self, kind: &str, id: &str) -> bool {
        self.with_inventory(|inv| {
            inv.resources
                .iter()
                .any(|r| r.kind == kind && r.id == id && r.state != "terminated")
        })
    }

    /// Move an instance the account holds to `state`.
    pub fn set_state(&self, id: &str, state: &str) {
        let mut inv = self.inventory.lock().unwrap();
        let instance = inv
            .resources
            .iter_mut()
            .find(|r| r.kind == "instance" && r.id == id)
            .unwrap_or_else(|| panic!("the fake account holds no {id}"));
        instance.state = state.to_string();
    }

    /// The instances the account holds.
    pub fn instances(&self) -> Vec<FakeInstance> {
        self.inventory.lock().unwrap().instances()
    }

    /// Cap each `DescribeInstances` page at `size` instances.
    pub fn set_page_size(&self, size: usize) {
        self.inventory.lock().unwrap().page_size = Some(size);
    }

    /// Make each `RunInstances` add its instance to the account. Every
    /// launch is recorded since the fake keeps an inventory (AWP2's teardown
    /// verification needs the run's instance and security group), so this
    /// only states a test's reliance on it.
    pub fn record_launches(&self) {}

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
}

impl Drop for Ec2Fake {
    /// A test whose adapter was not configured from [`Ec2Fake::config`] (or
    /// another temporary `ledger_dir`) wrote its runs' ledgers into the
    /// user's state directory: fail it, naming the file. Only a ledger
    /// modified since the fake started counts, so an older file of the same
    /// name is never blamed on this test.
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let Some(dir) = ah_cloud_vm::aws_ledger::default_ledger_dir() else {
            return;
        };
        for run in self.created_runs() {
            let path = dir.join(ah_cloud_vm::aws_ledger::ledger_file_name(&run));
            let written = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .is_ok_and(|modified| modified >= self.started);
            assert!(
                !written,
                "run {run}'s ledger was written into the user's state directory ({}): \
                 configure the test's adapter from `Ec2Fake::config()` (a temporary ledger_dir)",
                path.display()
            );
        }
    }
}
