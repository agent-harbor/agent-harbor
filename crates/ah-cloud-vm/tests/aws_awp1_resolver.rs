// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: the credential resolver of AWC-AREQ2 mints a narrowed, named,
//! at-most-one-hour STS session for each of its five sources, and the AWS
//! adapter signs its next EC2 call with that session.
//! `specs/Cloud-VM-AWS-Account-Contract.md`,
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`.
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for STS, IAM Roles Anywhere
//! or EC2, so each is a recording endpoint
//! (`support::aws_fakes`, on `ah_cloud_vm::mock_http`). They are strict where
//! the real services are: every signed request is verified by recomputing its
//! SigV4 signature with the secret the endpoint issued for the signing key (a
//! wrong key or session token is `403`), the Roles Anywhere endpoint verifies
//! the X.509 signature against the certificate's public key, and STS requires
//! a session policy and a duration of 900 to 3600 seconds. The IMDS endpoint
//! of the `ambient` source and the `credential_process` helper of the
//! `profile` source are stand-ins for a metadata service and an SSO login,
//! which exist only on EC2 and after a browser login. Everything else is
//! real: the vault is a real `ah_vault::Vault` on a temp directory (the
//! credential is sealed and opened through it), the resolver, the signing and
//! the adapter are the production code, and the shared AWS files are real
//! files under a temp `HOME`.
//!
//! Per launch: the daemon builds one adapter and shares it between launches,
//! so two launches through that one adapter
//! (`AwsEc2Orchestrator::for_launch`) must mint two sessions, each named
//! after its own session and narrowed to its own run id; a retried create of
//! the same launch (the same launch id) narrows to the same run.
//!
//! Vacuity guard: the recording STS rejects a request with no session policy
//! and one with a duration over 3600 seconds, and the test sends it a
//! hand-made bad request of each kind (and a good one) to show the rules
//! bite. Negative controls: a resolver configured with a role ARN STS does not
//! allow fails with the diagnostic for its source and no EC2 call is sent;
//! the same launch id twice yields the same run tag.
//! Falsifying mutations (performed by hand, recorded in the milestone file):
//! dropping the session policy from the `AssumeRole` request in
//! `aws_session.rs` turns the policy assertion red; minting every launch with
//! the adapter's construction-time ids turns the per-launch assertions red.

#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerMaterial, ProvisionerMetadata, Secret,
    VaultProvisionerStore,
};
use ah_cloud_vm::aws_query::{CallCredentials, QueryCall, QueryService, execute};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
    RolesAnywhereConfig, SessionMinter, WebIdentityConfig,
};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_vault::Vault;
use ah_vm::VmOrchestrator;
use base64::Engine as _;
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use support::TestLog;
use support::aws_fakes::{
    Ec2Fake, EventLog, IssuedSession, KeyRecord, KeyStore, StsFake, event_log, key_store,
};

const ACCOUNT: &str = "123456789012";
const PROVISIONER_ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
const ENTRY_ROLE: &str = "arn:aws:iam::123456789012:role/ah-roles-anywhere-entry";
const RUN_ID: &str = "run-awp1-0001";
const SESSION_ID: &str = "sess-awp1-0001";
const VAULT_PASSPHRASE: &str = "awp1-resolver-vault-passphrase";
const STATIC_KEY_ID: &str = "AKIAAWPRESOLVER00001";
const STATIC_SECRET: &str = "awp1ResolverStaticSecretKeyValue01234567";
const TRUST_ANCHOR: &str = "arn:aws:rolesanywhere:us-east-1:123456789012:trust-anchor/ta-awp1";
const RA_PROFILE: &str = "arn:aws:rolesanywhere:us-east-1:123456789012:profile/pr-awp1";
const CERT_SERIAL: u64 = 424_242;

/// Everything a case needs: the shared key store, the endpoints, the log.
struct World {
    keys: KeyStore,
    sts: StsFake,
    ec2: Ec2Fake,
    events: EventLog,
}

impl World {
    fn new() -> Self {
        let keys = key_store();
        let events = event_log();
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        sts.allow_role(PROVISIONER_ROLE);
        sts.allow_role(ENTRY_ROLE);
        let ec2 = Ec2Fake::start(keys.clone(), events.clone());
        Self {
            keys,
            sts,
            ec2,
            events,
        }
    }

    /// Register a long-lived key the endpoints accept.
    fn register_key(&self, id: &str, secret: &str, token: Option<&str>, arn: &str) {
        self.keys.lock().unwrap().insert(
            id.to_string(),
            KeyRecord {
                secret: secret.to_string(),
                token: token.map(str::to_string),
                arn: arn.to_string(),
            },
        );
    }

    fn env(&self) -> AwsEnvironment {
        AwsEnvironment {
            endpoint_sts: Some(self.sts.url().to_string()),
            region: Some("us-east-1".to_string()),
            ..AwsEnvironment::default()
        }
    }

    fn config(&self, credential: AwsCredentialConfig) -> AwsEc2Config {
        AwsEc2Config {
            endpoint_override: Some(self.ec2.url().to_string()),
            credential,
            session: Some(AwsSessionContext::new(RUN_ID, SESSION_ID).unwrap()),
            ..AwsEc2Config::default()
        }
    }
}

fn credential_config(source: AwsCredentialSource) -> AwsCredentialConfig {
    AwsCredentialConfig {
        selection: CredentialSelection::Session(source),
        role_arn: Some(PROVISIONER_ROLE.to_string()),
        ..AwsCredentialConfig::default()
    }
}

/// A real, unlocked vault in `dir` holding `credential`.
fn vault_store_with(
    dir: &Path,
    credential: &AwsProvisionerCredential,
) -> Arc<VaultProvisionerStore> {
    let mut vault = Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the vault");
    let store = Arc::new(VaultProvisionerStore::new(vault));
    store.put(credential).expect("seal the credential");
    store
}

fn static_key_credential() -> AwsProvisionerCredential {
    AwsProvisionerCredential {
        name: "aws-provisioner".into(),
        metadata: ProvisionerMetadata {
            account_id: ACCOUNT.into(),
            role_arn: PROVISIONER_ROLE.into(),
            region: "us-east-1".into(),
            key_id: STATIC_KEY_ID.into(),
            created_at: "2026-11-25T10:00:00Z".parse().unwrap(),
            rotated_at: None,
        },
        material: ProvisionerMaterial::StaticKey {
            access_key_id: STATIC_KEY_ID.into(),
            secret_access_key: Secret::new(STATIC_SECRET),
        },
    }
}

/// What every minted session must look like on the wire.
fn assert_session_request(issued: &IssuedSession, action: &str, role: &str, log: &TestLog) {
    log.line(format!("issued: {issued:?}"));
    assert_eq!(issued.action, action);
    let form = &issued.form;
    assert_eq!(form.get("RoleArn").map(String::as_str), Some(role));
    // Named after the session.
    assert_eq!(
        form.get("RoleSessionName").map(String::as_str),
        Some("ah-sess-awp1-0001"),
        "the session is named after the launch's session"
    );
    // One hour, not more.
    let seconds: u32 = form.get("DurationSeconds").unwrap().parse().unwrap();
    assert!((900..=3600).contains(&seconds), "{seconds}");
    assert_eq!(seconds, 3600);
    // Narrowed by a session policy to the run tag.
    let policy: serde_json::Value =
        serde_json::from_str(form.get("Policy").expect("a session policy")).unwrap();
    let text = policy.to_string();
    assert!(
        text.contains("aws:RequestTag/ah:run") && text.contains(RUN_ID),
        "the policy names the run tag and this run: {text}"
    );
    assert!(
        text.contains("aws:ResourceTag/ah:run"),
        "changes are limited to resources of this run: {text}"
    );
    assert!(form.get("Policy").unwrap().len() <= 2048);
}

/// The adapter's next EC2 call is signed with the session just minted, and
/// with nothing else.
fn assert_ec2_uses_session(world: &World, session: &IssuedSession, log: &TestLog) {
    let signers = world.ec2.signers();
    log.line(format!("ec2 signers: {signers:?}"));
    assert_eq!(signers.len(), 1, "exactly one EC2 call");
    let signer = signers[0].as_ref().expect("the EC2 call's signature verifies");
    assert_eq!(signer, &session.access_key_id);
    assert!(
        signer.starts_with("ASIA"),
        "a session key, not a long-lived one: {signer}"
    );
    let req = &world.ec2.requests()[0];
    assert!(req.headers.contains_key("x-amz-security-token"));
    // The session was minted first: every STS call precedes the EC2 call.
    let events = world.events.lock().unwrap().clone();
    let first_ec2 = events.iter().position(|e| e.starts_with("ec2:")).unwrap();
    let last_sts = events.iter().rposition(|e| e.starts_with("sts:")).unwrap();
    assert!(last_sts < first_ec2, "STS before EC2: {events:?}");
    assert!(
        !String::from_utf8_lossy(&req.body).contains(STATIC_SECRET),
        "no long-lived secret on the EC2 wire"
    );
}

/// Make the adapter send its first EC2 call. Only a failure to obtain
/// credentials is an error here: the fake answers `DescribeInstances` with no
/// instance, which the adapter may report as "not found".
fn first_ec2_call(orch: &AwsEc2Orchestrator) -> Result<(), String> {
    match orch.get_vm(&"i-0awp1probe".to_string()) {
        Err(e) if e.to_string().contains("aws creds") => Err(e.to_string()),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Roles Anywhere endpoint (a recording stand-in; verifies the X.509 signature)
// ---------------------------------------------------------------------------

struct RolesAnywhereFake {
    server: MockServer,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

fn start_roles_anywhere(keys: KeyStore, public_key: Vec<u8>) -> RolesAnywhereFake {
    let server = MockServer::start();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    server.route(
        Method::Post,
        "/sessions",
        move |req: &CapturedRequest| match verify_x509_request(req, &public_key) {
            Err(e) => CannedResponse {
                status: 403,
                body: serde_json::json!({"message": e}).to_string(),
                content_type: "application/json",
            },
            Ok(()) => {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                let n = recorded.lock().unwrap().len() + 1;
                recorded.lock().unwrap().push(body);
                let id = format!("ASIAFAKEROLESANY{n:04}");
                let token = format!("fake-ra-token-{n:04}");
                keys.lock().unwrap().insert(
                    id.clone(),
                    KeyRecord {
                        secret: format!("fake-ra-secret-{n:04}-{}", "y".repeat(12)),
                        token: Some(token.clone()),
                        arn: format!(
                            "arn:aws:sts::{ACCOUNT}:assumed-role/ah-roles-anywhere-entry/x"
                        ),
                    },
                );
                let secret = keys.lock().unwrap().get(&id).unwrap().secret.clone();
                CannedResponse::ok_json(serde_json::json!({
                    "credentialSet": [{
                        "credentials": {
                            "accessKeyId": id,
                            "secretAccessKey": secret,
                            "sessionToken": token,
                            "expiration": (chrono::Utc::now() + chrono::Duration::hours(1))
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                        },
                        "roleArn": ENTRY_ROLE,
                    }],
                    "subjectArn": "arn:aws:rolesanywhere:us-east-1:123456789012:subject/s",
                }))
            }
        },
    );
    RolesAnywhereFake { server, requests }
}

/// Check the `AWS4-X509-ECDSA-SHA256` signature of a `CreateSession` request
/// against the certificate's public key, as the service does
/// (<https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-sign-process.html>).
fn verify_x509_request(req: &CapturedRequest, public_key: &[u8]) -> Result<(), String> {
    let auth = req.headers.get("authorization").ok_or("no Authorization")?;
    let (algorithm, rest) = auth.split_once(' ').ok_or("malformed Authorization")?;
    if algorithm != "AWS4-X509-ECDSA-SHA256" {
        return Err(format!("unexpected algorithm {algorithm}"));
    }
    let field = |name: &str| {
        rest.split(", ")
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .map(str::to_string)
            .ok_or_else(|| format!("no {name}"))
    };
    let credential = field("Credential")?;
    let mut parts = credential.split('/');
    let serial = parts.next().unwrap_or_default();
    if serial != CERT_SERIAL.to_string() {
        return Err(format!(
            "the certificate serial is {serial}, expected {CERT_SERIAL}"
        ));
    }
    let (date, region, service, term) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    if service != "rolesanywhere" || term != "aws4_request" {
        return Err(format!("bad credential scope {credential}"));
    }
    let signed_headers = field("SignedHeaders")?;
    if signed_headers != "content-type;host;x-amz-date;x-amz-x509" {
        return Err(format!("unexpected SignedHeaders {signed_headers}"));
    }
    let amz_date = req.headers.get("x-amz-date").ok_or("no X-Amz-Date")?;
    let x509 = req.headers.get("x-amz-x509").ok_or("no X-Amz-X509")?;
    base64::engine::general_purpose::STANDARD
        .decode(x509)
        .map_err(|_| "X-Amz-X509 is not base64")?;
    let canonical = format!(
        "POST\n/sessions\n\ncontent-type:{}\nhost:{}\nx-amz-date:{amz_date}\nx-amz-x509:{x509}\n\n{signed_headers}\n{}",
        req.headers.get("content-type").cloned().unwrap_or_default(),
        req.headers.get("host").cloned().unwrap_or_default(),
        hex::encode(Sha256::digest(&req.body))
    );
    let string_to_sign = format!(
        "{algorithm}\n{amz_date}\n{date}/{region}/{service}/{term}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let signature = hex::decode(field("Signature")?).map_err(|_| "the signature is not hex")?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, public_key)
        .verify(string_to_sign.as_bytes(), &signature)
        .map_err(|_| "the X.509 signature does not verify".to_string())
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
fn aws_resolver_mints_a_narrowed_short_lived_session() {
    let log = TestLog::new("aws_resolver_mints_a_narrowed_short_lived_session");
    let work = tempfile::tempdir().unwrap();

    // ---- Vacuity guard: the recording STS enforces its rules, and the ----
    // ---- test shows it on hand-made requests.                          ----
    {
        let world = World::new();
        world.register_key(
            STATIC_KEY_ID,
            STATIC_SECRET,
            None,
            "arn:aws:iam::123456789012:user/ah",
        );
        let creds = CallCredentials {
            access_key_id: STATIC_KEY_ID,
            secret_access_key: STATIC_SECRET,
            session_token: None,
        };
        let call = |params: Vec<(&str, &str)>| {
            execute(QueryCall::signed(
                QueryService::Sts,
                Some(world.sts.url()),
                "us-east-1",
                "AssumeRole",
                params.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                creds,
            ))
        };
        let policy = r#"{"Version":"2012-10-17","Statement":[]}"#;
        let no_policy = call(vec![
            ("RoleArn", PROVISIONER_ROLE),
            ("RoleSessionName", "hand-made"),
            ("DurationSeconds", "3600"),
        ]);
        assert_eq!(
            no_policy.unwrap_err().code(),
            Some("ValidationError"),
            "no policy is refused"
        );
        let too_long = call(vec![
            ("RoleArn", PROVISIONER_ROLE),
            ("RoleSessionName", "hand-made"),
            ("DurationSeconds", "7200"),
            ("Policy", policy),
        ]);
        assert_eq!(
            too_long.unwrap_err().code(),
            Some("ValidationError"),
            "7200 s is refused"
        );
        let good = call(vec![
            ("RoleArn", PROVISIONER_ROLE),
            ("RoleSessionName", "hand-made"),
            ("DurationSeconds", "3600"),
            ("Policy", policy),
        ]);
        assert!(
            good.is_ok(),
            "a request that meets the rules is accepted: {good:?}"
        );
        assert_eq!(
            world.sts.rejected().len(),
            2,
            "the endpoint counted both refusals"
        );
        // And the resolver refuses an over-long session before any call.
        let too_long_config = AwsCredentialConfig {
            session_seconds: 7200,
            ..credential_config(AwsCredentialSource::VaultStaticKey)
        };
        let calls_before = world.sts.server.captured().len();
        let refused = SessionMinter::new(
            AwsCredentialSource::VaultStaticKey,
            too_long_config,
            AwsSessionContext::new(RUN_ID, SESSION_ID).unwrap(),
            world.env(),
            None,
        );
        assert!(refused.is_err());
        assert_eq!(
            world.sts.server.captured().len(),
            calls_before,
            "refused locally, no call"
        );
        log.line("vacuity guard: the endpoint refused no-policy and 7200 s; the resolver refuses 7200 s locally");
    }

    // ---- Source 1: the vault's static key, AssumeRole. ----
    {
        let world = World::new();
        world.register_key(
            STATIC_KEY_ID,
            STATIC_SECRET,
            None,
            "arn:aws:iam::123456789012:user/ah",
        );
        let dir = work.path().join("vault-static");
        let store = vault_store_with(&dir, &static_key_credential());
        let orch = AwsEc2Orchestrator::from_session_credentials(
            world.env(),
            world.config(credential_config(AwsCredentialSource::VaultStaticKey)),
            Some(store),
        )
        .expect("construct");
        assert_eq!(
            world.sts.server.captured().len(),
            0,
            "construction mints nothing"
        );
        first_ec2_call(&orch).expect("the first EC2 call succeeds");
        let issued = world.sts.issued();
        assert_eq!(issued.len(), 1);
        assert_session_request(&issued[0], "AssumeRole", PROVISIONER_ROLE, &log);
        assert_eq!(
            issued[0].signer.as_deref(),
            Some(STATIC_KEY_ID),
            "signed with the vault key"
        );
        assert_ec2_uses_session(&world, &issued[0], &log);
        log.line("source vault-static-key: ok");
    }

    // ---- Source 2: Roles Anywhere (certificate, CreateSession, chained AssumeRole). ----
    {
        let world = World::new();
        let mut params = rcgen::CertificateParams::new(vec!["awp1.ah.test".to_string()]).unwrap();
        params.serial_number = Some(rcgen::SerialNumber::from(CERT_SERIAL));
        let key_pair = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key_pair).unwrap();
        let ra = start_roles_anywhere(world.keys.clone(), key_pair.public_key_raw().to_vec());
        let credential = AwsProvisionerCredential {
            name: "aws-provisioner".into(),
            metadata: ProvisionerMetadata {
                account_id: ACCOUNT.into(),
                role_arn: PROVISIONER_ROLE.into(),
                region: "us-east-1".into(),
                key_id: CERT_SERIAL.to_string(),
                created_at: "2026-11-25T10:00:00Z".parse().unwrap(),
                rotated_at: None,
            },
            material: ProvisionerMaterial::Certificate {
                certificate_pem: cert.pem(),
                trust_anchor_arn: TRUST_ANCHOR.into(),
                profile_arn: RA_PROFILE.into(),
                private_key_pem: Secret::new(key_pair.serialize_pem()),
            },
        };
        let dir = work.path().join("vault-ra");
        let store = vault_store_with(&dir, &credential);
        let mut config = credential_config(AwsCredentialSource::RolesAnywhere);
        config.roles_anywhere = RolesAnywhereConfig {
            role_arn: Some(ENTRY_ROLE.into()),
            ..RolesAnywhereConfig::default()
        };
        let mut env = world.env();
        env.endpoint_roles_anywhere = Some(ra.server.base_url.clone());
        let orch =
            AwsEc2Orchestrator::from_session_credentials(env, world.config(config), Some(store))
                .expect("construct");
        first_ec2_call(&orch).expect("the first EC2 call succeeds");
        let ra_requests = ra.requests.lock().unwrap().clone();
        log.line(format!("roles anywhere requests: {ra_requests:?}"));
        assert_eq!(
            ra_requests.len(),
            1,
            "one CreateSession (its signature verified by the endpoint)"
        );
        assert_eq!(ra_requests[0]["roleArn"], ENTRY_ROLE);
        assert_eq!(ra_requests[0]["trustAnchorArn"], TRUST_ANCHOR);
        assert_eq!(ra_requests[0]["profileArn"], RA_PROFILE);
        assert_eq!(ra_requests[0]["durationSeconds"], 3600);
        let issued = world.sts.issued();
        assert_eq!(
            issued.len(),
            1,
            "then one chained AssumeRole that narrows and names the session"
        );
        assert_session_request(&issued[0], "AssumeRole", PROVISIONER_ROLE, &log);
        assert!(
            issued[0].signer.as_deref().is_some_and(|s| s.starts_with("ASIAFAKEROLESANY")),
            "the chained AssumeRole is signed with the Roles Anywhere session"
        );
        assert_ec2_uses_session(&world, &issued[0], &log);
        log.line("source roles-anywhere: ok");
    }

    // ---- Source 3: a named profile with a credential_process (the SSO / aws login shape). ----
    {
        let world = World::new();
        let home = work.path().join("home-profile");
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        let helper = home.join("credential-helper.sh");
        let helper_doc = serde_json::json!({
            "Version": 1,
            "AccessKeyId": "ASIAPROFILEPERSON001",
            "SecretAccessKey": "awp1-profile-person-secret-0000000000000",
            "SessionToken": "awp1-profile-person-token",
            "Expiration": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        });
        std::fs::write(home.join("doc.json"), helper_doc.to_string()).unwrap();
        std::fs::write(
            &helper,
            format!("#!/bin/sh\ncat '{}'\n", home.join("doc.json").display()),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The config file spells the profile `[profile dev]`: the section
        // regression of AWP1 (a bare `[dev]` is not a config-file profile).
        std::fs::write(
            home.join(".aws/config"),
            format!(
                "[default]\nregion = us-east-1\n\n[profile   dev]\ncredential_process = {}\n",
                helper.display()
            ),
        )
        .unwrap();
        world.register_key(
            "ASIAPROFILEPERSON001",
            "awp1-profile-person-secret-0000000000000",
            Some("awp1-profile-person-token"),
            "arn:aws:sts::123456789012:assumed-role/PersonSso/me",
        );
        let mut env = world.env();
        env.home = Some(home.clone());
        env.config_file = Some(home.join(".aws/config"));
        env.credentials_file = Some(home.join(".aws/credentials"));
        let mut config = credential_config(AwsCredentialSource::Profile);
        config.profile = Some("dev".into());
        let orch = AwsEc2Orchestrator::from_session_credentials(env, world.config(config), None)
            .expect("construct");
        first_ec2_call(&orch).expect("the first EC2 call succeeds");
        let issued = world.sts.issued();
        assert_eq!(issued.len(), 1);
        assert_session_request(&issued[0], "AssumeRole", PROVISIONER_ROLE, &log);
        assert_eq!(issued[0].signer.as_deref(), Some("ASIAPROFILEPERSON001"));
        assert_ec2_uses_session(&world, &issued[0], &log);
        log.line("source profile: ok");
    }

    // ---- Source 4: web identity (unsigned AssumeRoleWithWebIdentity). ----
    {
        let world = World::new();
        let token_file = work.path().join("oidc-token");
        std::fs::write(&token_file, "oidc-token-awp1\n").unwrap();
        world.sts.accept_web_identity_token("oidc-token-awp1");
        let mut config = credential_config(AwsCredentialSource::WebIdentity);
        config.web_identity = WebIdentityConfig {
            token_file: Some(token_file),
            role_arn: None,
        };
        let orch =
            AwsEc2Orchestrator::from_session_credentials(world.env(), world.config(config), None)
                .expect("construct");
        first_ec2_call(&orch).expect("the first EC2 call succeeds");
        let issued = world.sts.issued();
        assert_eq!(issued.len(), 1);
        assert_session_request(
            &issued[0],
            "AssumeRoleWithWebIdentity",
            PROVISIONER_ROLE,
            &log,
        );
        assert_eq!(
            issued[0].signer, None,
            "the web identity exchange is unsigned"
        );
        assert_eq!(
            issued[0].form.get("WebIdentityToken").map(String::as_str),
            Some("oidc-token-awp1")
        );
        assert_ec2_uses_session(&world, &issued[0], &log);
        log.line("source web-identity: ok");
    }

    // ---- Source 5: ambient (the instance role through IMDSv2), narrowed by AssumeRole. ----
    {
        let world = World::new();
        let imds = MockServer::start();
        imds.route(Method::Put, "/latest/api/token", |_| CannedResponse {
            status: 200,
            body: "imds-token".into(),
            content_type: "text/plain",
        });
        imds.route(
            Method::Get,
            "/latest/meta-data/iam/security-credentials/ah-host",
            |req| {
                assert_eq!(
                    req.headers.get("x-aws-ec2-metadata-token").map(String::as_str),
                    Some("imds-token")
                );
                CannedResponse::ok_json(serde_json::json!({
                    "Code": "Success",
                    "AccessKeyId": "ASIAINSTANCEROLE0001",
                    "SecretAccessKey": "awp1-instance-role-secret-000000000000",
                    "Token": "awp1-instance-role-token",
                    "Expiration": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                }))
            },
        );
        imds.route(
            Method::Get,
            "/latest/meta-data/iam/security-credentials/",
            |_| CannedResponse {
                status: 200,
                body: "ah-host\n".into(),
                content_type: "text/plain",
            },
        );
        world.register_key(
            "ASIAINSTANCEROLE0001",
            "awp1-instance-role-secret-000000000000",
            Some("awp1-instance-role-token"),
            "arn:aws:sts::123456789012:assumed-role/ah-host/i-0abc",
        );
        let mut env = world.env();
        env.imds_endpoint = Some(imds.base_url.clone());
        let orch = AwsEc2Orchestrator::from_session_credentials(
            env,
            world.config(credential_config(AwsCredentialSource::Ambient)),
            None,
        )
        .expect("construct");
        first_ec2_call(&orch).expect("the first EC2 call succeeds");
        let issued = world.sts.issued();
        assert_eq!(issued.len(), 1);
        assert_session_request(&issued[0], "AssumeRole", PROVISIONER_ROLE, &log);
        assert_eq!(issued[0].signer.as_deref(), Some("ASIAINSTANCEROLE0001"));
        assert_ec2_uses_session(&world, &issued[0], &log);
        log.line("source ambient: ok");
    }

    // ---- Per launch: two launches through ONE shared adapter (the ----
    // ---- daemon's) mint two sessions, each named after its own session ----
    // ---- and narrowed to its own run; the same launch again narrows to ----
    // ---- the same run.                                                  ----
    {
        let world = World::new();
        world.register_key(
            STATIC_KEY_ID,
            STATIC_SECRET,
            None,
            "arn:aws:iam::123456789012:user/ah",
        );
        let dir = work.path().join("vault-per-launch");
        let store = vault_store_with(&dir, &static_key_credential());
        // Built as the daemon builds it: for no launch in particular.
        let shared = AwsEc2Orchestrator::from_session_credentials(
            world.env(),
            AwsEc2Config {
                session: None,
                ..world.config(credential_config(AwsCredentialSource::VaultStaticKey))
            },
            Some(store),
        )
        .expect("construct the shared adapter");
        assert!(shared.mints_sessions());
        let launches = [
            ("lease-awp1-launch-a", Some("sess-awp1-launch-a")),
            ("lease-awp1-launch-b", Some("sess-awp1-launch-b")),
            // A retried create of launch A, which arrives with the same
            // launch id.
            ("lease-awp1-launch-a", Some("sess-awp1-launch-a")),
        ];
        for (launch_id, session_id) in launches {
            let context = AwsSessionContext::for_launch(launch_id, session_id).unwrap();
            let launch = shared.for_launch(context).expect("the launch's adapter");
            first_ec2_call(&launch).expect("the launch's EC2 call succeeds");
        }
        let issued = world.sts.issued();
        log.line(format!("per-launch issued: {issued:?}"));
        assert_eq!(issued.len(), 3, "one session per launch, none shared");
        let run_of = |i: usize| -> String {
            let policy: serde_json::Value =
                serde_json::from_str(issued[i].form.get("Policy").expect("a session policy"))
                    .unwrap();
            policy["Statement"][0]["Condition"]["StringEquals"]["aws:RequestTag/ah:run"]
                .as_str()
                .expect("the create statement names the run tag")
                .to_string()
        };
        let name_of = |i: usize| issued[i].form.get("RoleSessionName").cloned().unwrap_or_default();
        assert_eq!(name_of(0), "ah-sess-awp1-launch-a");
        assert_eq!(run_of(0), "lease-awp1-launch-a");
        assert_eq!(name_of(1), "ah-sess-awp1-launch-b");
        assert_eq!(run_of(1), "lease-awp1-launch-b");
        assert_ne!(
            issued[0].form.get("Policy"),
            issued[1].form.get("Policy"),
            "two launches, two narrowings"
        );
        for i in 0..2 {
            let policy = issued[i].form.get("Policy").unwrap();
            let other = ["lease-awp1-launch-b", "lease-awp1-launch-a"][i];
            assert!(
                !policy.contains(other),
                "launch {i}'s session does not reach the other run: {policy}"
            );
        }
        // Negative control: the same launch id yields the same run tag (and
        // name), so a retried create stays inside its run.
        assert_eq!(name_of(2), name_of(0));
        assert_eq!(run_of(2), run_of(0));
        assert_eq!(issued[2].form.get("Policy"), issued[0].form.get("Policy"));
        // Each launch's EC2 call is signed with its own session.
        let signers = world.ec2.signers();
        log.line(format!("per-launch ec2 signers: {signers:?}"));
        assert_eq!(signers.len(), 3, "one EC2 call per launch");
        for (i, signer) in signers.iter().enumerate() {
            assert_eq!(
                signer.as_ref().ok().map(String::as_str),
                Some(issued[i].access_key_id.as_str()),
                "launch {i} signs with the session minted for it"
            );
        }
        log.line("per launch: two launches, two sessions; the same launch, the same run");
    }

    // ---- Negative control: a wrong role ARN fails with the source's ----
    // ---- diagnostic and sends no EC2 call.                           ----
    {
        let world = World::new();
        world.register_key(
            STATIC_KEY_ID,
            STATIC_SECRET,
            None,
            "arn:aws:iam::123456789012:user/ah",
        );
        let dir = work.path().join("vault-wrong-role");
        let store = vault_store_with(&dir, &static_key_credential());
        let mut config = credential_config(AwsCredentialSource::VaultStaticKey);
        config.role_arn = Some("arn:aws:iam::123456789012:role/not-the-provisioner".into());
        let orch = AwsEc2Orchestrator::from_session_credentials(
            world.env(),
            world.config(config),
            Some(store),
        )
        .expect("construct");
        let err = first_ec2_call(&orch).expect_err("a wrong role cannot be assumed");
        log.line(format!("wrong role: {err}"));
        assert!(err.contains("vault-static-key"), "names the source: {err}");
        assert!(
            err.contains("AssumeRole of arn:aws:iam::123456789012:role/not-the-provisioner"),
            "{err}"
        );
        assert!(err.contains("AccessDenied"), "{err}");
        assert!(!err.contains(STATIC_SECRET), "no secret in the diagnostic");
        assert_eq!(
            world.ec2.requests().len(),
            0,
            "no EC2 call after a failed mint"
        );
        assert!(world.sts.issued().is_empty(), "nothing was issued");
        log.line("negative control: wrong role ARN fails and sends no EC2 call");
    }
}
