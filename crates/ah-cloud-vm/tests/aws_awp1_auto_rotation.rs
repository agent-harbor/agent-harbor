// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: the `aws-provisioner` static key rotates **by default**, at mint
//! time, when it is older than `credential.rotate_after_days` (default 30;
//! `0` disables it); a failed rotation keeps the old key and the launch still
//! mints a session with it, after a loud warning.
//! `specs/Cloud-VM-AWS-Account-Contract.md` (Parameters; "Self-rotation
//! permission", "Automatic rotation at mint time").
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for IAM or STS, so both are
//! the recording endpoints of `support::aws_fakes` (EC2 too, in the launch
//! case). They verify every request's SigV4 signature against the secrets
//! they issued, enforce IAM's limit of two access keys per user, and make a
//! key unusable on demand. The vault is a real `ah_vault::Vault` on a temp
//! directory, sealed and opened through the production
//! `VaultProvisionerStore`; the minter and the rotation are the production
//! code. The only injected knob is the rotation's verification pause (zero,
//! so a failed verification does not sleep through real IAM propagation).
//!
//! Age is real: the credential's `created_at` is set to "now minus N days"
//! and the minter reads the real clock, so no clock is faked.
//!
//! Vacuity guard: in the old-key case the endpoint's own event log shows the
//! rotation's IAM calls happen, in order, before the `AssumeRole`, and the
//! session is signed with the **new** key; so the later "no IAM call" cases
//! are not trivially true of an endpoint that never answers. Negative
//! controls: a key younger than the parameter, and a disabled parameter with
//! a very old key, make no IAM call and mint with the old key. Falsifying
//! mutation (performed by hand, recorded in the milestone file): ignoring the
//! key's age in `aws_session.rs` (rotating on every mint) turns the young-key
//! control red; never rotating turns the old-key case red.

#![cfg(unix)]

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerMaterial, ProvisionerMetadata, ProvisionerStore, Secret,
    VaultProvisionerStore,
};
use ah_cloud_vm::aws_rotation::RotationOptions;
use ah_cloud_vm::aws_session::{
    AutoRotation, AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
    SessionMinter,
};
use ah_vault::Vault;
use ah_vm::VmOrchestrator;
use chrono::{Duration, Utc};
use support::TestLog;
use support::aws_fakes::{
    Ec2Fake, EventLog, IamFake, KeyRecord, KeyStore, StsFake, event_log, key_store,
};

const ACCOUNT: &str = "123456789012";
const USER_ARN: &str = "arn:aws:iam::123456789012:user/ah-provisioner";
const ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
const OLD_KEY_ID: &str = "AKIAAWPAUTOROTAT0001";
const OLD_SECRET: &str = "awp1AutoRotOldSecretKeyValue01234567890a";
const PASSPHRASE: &str = "awp1-auto-rotation-vault-passphrase";

struct World {
    keys: KeyStore,
    events: EventLog,
    sts: StsFake,
    iam: IamFake,
    store: Arc<VaultProvisionerStore>,
    _dir: tempfile::TempDir,
}

impl World {
    /// A vault holding the static key as it was created `age_days` days ago.
    fn new(age_days: i64) -> Self {
        let keys = key_store();
        let events = event_log();
        keys.lock().unwrap().insert(
            OLD_KEY_ID.to_string(),
            KeyRecord {
                secret: OLD_SECRET.into(),
                token: None,
                arn: USER_ARN.into(),
            },
        );
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        sts.allow_role(ROLE);
        let iam = IamFake::start(keys.clone(), events.clone(), USER_ARN, &[OLD_KEY_ID]);
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::open(dir.path());
        vault.create(PASSPHRASE).unwrap();
        let store = Arc::new(VaultProvisionerStore::new(vault));
        store
            .put(&AwsProvisionerCredential {
                name: "aws-provisioner".into(),
                metadata: ProvisionerMetadata {
                    account_id: ACCOUNT.into(),
                    role_arn: ROLE.into(),
                    region: "us-east-1".into(),
                    key_id: OLD_KEY_ID.into(),
                    created_at: Utc::now() - Duration::days(age_days),
                    rotated_at: None,
                },
                material: ProvisionerMaterial::StaticKey {
                    access_key_id: OLD_KEY_ID.into(),
                    secret_access_key: Secret::new(OLD_SECRET),
                },
            })
            .unwrap();
        Self {
            keys,
            events,
            sts,
            iam,
            store,
            _dir: dir,
        }
    }

    fn env(&self) -> AwsEnvironment {
        AwsEnvironment {
            endpoint_sts: Some(self.sts.url().to_string()),
            endpoint_iam: Some(self.iam.url().to_string()),
            region: Some("us-east-1".to_string()),
            ..AwsEnvironment::default()
        }
    }

    fn config(rotate_after_days: Option<u32>) -> AwsCredentialConfig {
        let mut config = AwsCredentialConfig {
            selection: CredentialSelection::Session(AwsCredentialSource::VaultStaticKey),
            role_arn: Some(ROLE.to_string()),
            ..AwsCredentialConfig::default()
        };
        if let Some(days) = rotate_after_days {
            config.rotate_after_days = days;
        }
        config
    }

    fn minter(&self, rotate_after_days: Option<u32>) -> SessionMinter {
        SessionMinter::new(
            AwsCredentialSource::VaultStaticKey,
            Self::config(rotate_after_days),
            AwsSessionContext::new("run-awp1-0001", "sess-awp1-0001").unwrap(),
            self.env(),
            Some(self.store.clone() as Arc<dyn ProvisionerStore>),
        )
        .unwrap()
        .with_rotation_options(RotationOptions {
            verify_attempts: 2,
            verify_delay: std::time::Duration::ZERO,
        })
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn iam_events(&self) -> Vec<String> {
        self.events().into_iter().filter(|e| e.starts_with("iam:")).collect()
    }

    fn vault_key_id(&self) -> String {
        self.store.load("aws-provisioner").unwrap().metadata.key_id
    }

    /// The access key id that signed the `AssumeRole` of the last mint.
    fn last_signer(&self) -> String {
        self.sts.issued().last().expect("a session was minted").signer.clone().unwrap()
    }
}

/// Captures what `tracing` events a closure emits, as text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `f` and return its result with the log it wrote.
fn with_log<T>(f: impl FnOnce() -> T) -> (T, String) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8_lossy(&capture.0.lock().unwrap()).to_string();
    (out, text)
}

fn position(events: &[String], needle: &str) -> usize {
    events
        .iter()
        .position(|e| e == needle)
        .unwrap_or_else(|| panic!("`{needle}` not in {events:?}"))
}

#[test]
fn aws_provisioner_static_key_rotates_by_age_at_mint_time() {
    let log = TestLog::new("aws_provisioner_static_key_rotates_by_age_at_mint_time");

    // ---- An old key (40 days, threshold 30 by default): rotated, then the session is minted with the NEW key. ----
    {
        let world = World::new(40);
        let new_id = world.iam.next_key_id();
        let minter = world.minter(None);
        let (session, text) = with_log(|| minter.mint().expect("the launch mints"));
        let events = world.events();
        log.line(format!("old key events: {events:?}"));
        assert!(session.access_key_id.starts_with("ASIA"), "{session:?}");
        assert!(
            matches!(minter.last_auto_rotation(), Some(AutoRotation::Rotated { ref old_key_id, ref new_key_id, old_key_deleted: true, .. })
                if old_key_id == OLD_KEY_ID && *new_key_id == new_id),
            "{:?}",
            minter.last_auto_rotation()
        );
        // Vacuity guard: the whole sequence is on the endpoints' record, in order,
        // and the AssumeRole comes after it.
        let create = position(&events, &format!("iam:CreateAccessKey:{new_id}"));
        let delete_old = position(&events, &format!("iam:DeleteAccessKey:{OLD_KEY_ID}"));
        let assume = position(&events, "sts:AssumeRole");
        assert!(
            create < delete_old && delete_old < assume,
            "rotation completes before the session is minted: {events:?}"
        );
        assert_eq!(world.vault_key_id(), new_id, "the vault holds the new key");
        assert_eq!(world.iam.user_keys(), vec![new_id.clone()]);
        assert_eq!(
            world.last_signer(),
            new_id,
            "the session is minted with the replacement key"
        );
        assert!(text.contains("rotated"), "the rotation is logged: {text}");
        assert!(!text.contains(OLD_SECRET), "no secret in the log: {text}");

        // A second mint finds a fresh key: no further rotation.
        let before = world.iam_events().len();
        let again = world.minter(None);
        again.mint().expect("mints again");
        assert_eq!(again.last_auto_rotation(), None);
        assert_eq!(
            world.iam_events().len(),
            before,
            "a just-rotated key is not rotated again"
        );
        log.line("old key: ok");
    }

    // ---- Negative control: a key younger than the parameter is not touched. ----
    for (age, threshold) in [(1_i64, None), (29, None), (3, Some(7)), (0, Some(1))] {
        let world = World::new(age);
        let minter = world.minter(threshold);
        let (_, text) = with_log(|| minter.mint().expect("mints"));
        assert_eq!(
            world.iam_events(),
            Vec::<String>::new(),
            "age {age} d, threshold {threshold:?}: no IAM call"
        );
        assert_eq!(minter.last_auto_rotation(), None);
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        assert_eq!(world.last_signer(), OLD_KEY_ID);
        assert!(!text.to_lowercase().contains("warn"), "{text}");
    }
    log.line("young keys: ok");

    // ---- The threshold is the parameter, not a constant: 31 days exceeds 30, 8 days exceeds 7. ----
    for (age, threshold) in [(31_i64, None), (8, Some(7))] {
        let world = World::new(age);
        let minter = world.minter(threshold);
        minter.mint().expect("mints");
        assert!(
            matches!(
                minter.last_auto_rotation(),
                Some(AutoRotation::Rotated { .. })
            ),
            "age {age} d, threshold {threshold:?}"
        );
        assert_ne!(world.vault_key_id(), OLD_KEY_ID);
    }
    log.line("threshold boundary: ok");

    // ---- Negative control: `rotate_after_days = 0` disables rotation, whatever the age. ----
    {
        let world = World::new(2000);
        let minter = world.minter(Some(0));
        minter.mint().expect("mints");
        assert_eq!(world.iam_events(), Vec::<String>::new());
        assert_eq!(minter.last_auto_rotation(), None);
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        assert_eq!(world.last_signer(), OLD_KEY_ID);
        log.line("disabled: ok");
    }

    // ---- A failed rotation keeps the old key, warns loudly, and the launch still mints. ----
    {
        let world = World::new(40);
        let new_id = world.iam.next_key_id();
        world.sts.refuse_identity_of(&new_id);
        let minter = world.minter(None);
        let (session, text) = with_log(|| minter.mint().expect("the launch still mints"));
        let events = world.events();
        log.line(format!("failed rotation events: {events:?}\nlog: {text}"));
        assert!(session.access_key_id.starts_with("ASIA"));
        assert_eq!(
            world.vault_key_id(),
            OLD_KEY_ID,
            "the old key stays in the vault"
        );
        assert_eq!(
            world.iam.user_keys(),
            vec![OLD_KEY_ID.to_string()],
            "the replacement was deleted again"
        );
        assert_eq!(
            world.last_signer(),
            OLD_KEY_ID,
            "the launch minted with the old key"
        );
        assert!(
            matches!(minter.last_auto_rotation(), Some(AutoRotation::Failed { ref key_id, ref error, .. })
                if key_id == OLD_KEY_ID && error.contains(&new_id)),
            "{:?}",
            minter.last_auto_rotation()
        );
        assert!(text.contains("WARN"), "a warning-level event: {text}");
        assert!(
            text.contains("rotation failed") && text.contains("AKIA…0001"),
            "the warning names the failure and the (masked) key: {text}"
        );
        assert!(
            !text.contains(OLD_KEY_ID),
            "the full key id stays out of the log: {text}"
        );
        assert!(!text.contains(OLD_SECRET), "no secret in the log: {text}");
        assert!(
            position(&events, &format!("iam:DeleteAccessKey:{new_id}"))
                < position(&events, "sts:AssumeRole"),
            "{events:?}"
        );
        // The next mint tries again: it creates another replacement (the
        // endpoint numbers them), refused the same way.
        world.sts.refuse_identity_of(&world.iam.next_key_id());
        let creates_before =
            world.events().iter().filter(|e| e.starts_with("iam:CreateAccessKey")).count();
        let retry = world.minter(None);
        let (_, _) = with_log(|| retry.mint().expect("mints"));
        assert!(
            matches!(
                retry.last_auto_rotation(),
                Some(AutoRotation::Failed { .. })
            ),
            "the next mint tries again (the replacement is still refused)"
        );
        assert_eq!(
            world.events().iter().filter(|e| e.starts_with("iam:CreateAccessKey")).count(),
            creates_before + 1,
            "the retry made a second CreateAccessKey"
        );
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        log.line("failed rotation: ok");
    }

    // ---- A user already holding two keys: rotation cannot run, the launch still mints. ----
    {
        let world = World::new(40);
        let other = "AKIAAWPAUTOOTHR0001";
        world.keys.lock().unwrap().insert(
            other.to_string(),
            KeyRecord {
                secret: "otherKeyOfTheSameUser0123456789abcdefgh".into(),
                token: None,
                arn: USER_ARN.into(),
            },
        );
        let iam = IamFake::start(
            world.keys.clone(),
            world.events.clone(),
            USER_ARN,
            &[OLD_KEY_ID, other],
        );
        let env = AwsEnvironment {
            endpoint_iam: Some(iam.url().to_string()),
            ..world.env()
        };
        let minter = SessionMinter::new(
            AwsCredentialSource::VaultStaticKey,
            World::config(None),
            AwsSessionContext::new("run-awp1-0001", "sess-awp1-0001").unwrap(),
            env,
            Some(world.store.clone() as Arc<dyn ProvisionerStore>),
        )
        .unwrap();
        let (_, text) = with_log(|| minter.mint().expect("mints with the old key"));
        assert!(
            matches!(
                minter.last_auto_rotation(),
                Some(AutoRotation::Failed { .. })
            ),
            "{:?}",
            minter.last_auto_rotation()
        );
        assert!(text.contains("WARN"), "{text}");
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        assert_eq!(iam.user_keys().len(), 2, "nothing was deleted");
        assert_eq!(world.last_signer(), OLD_KEY_ID);
        log.line("two keys: ok");
    }

    // ---- Through the launch path: the adapter's first EC2 call rotates, then signs with a session of the new key. ----
    {
        let world = World::new(40);
        let new_id = world.iam.next_key_id();
        let ec2 = Ec2Fake::start(world.keys.clone(), world.events.clone());
        let orch = AwsEc2Orchestrator::from_session_credentials(
            world.env(),
            AwsEc2Config {
                endpoint_override: Some(ec2.url().to_string()),
                credential: World::config(None),
                session: Some(AwsSessionContext::new("run-awp1-0001", "sess-awp1-0001").unwrap()),
                ..AwsEc2Config::default()
            },
            Some(world.store.clone() as Arc<dyn ProvisionerStore>),
        )
        .expect("construct");
        assert!(
            world.events().is_empty(),
            "construction rotates and mints nothing"
        );
        let _ = orch.get_vm(&"i-0awp1probe".to_string());
        let events = world.events();
        assert_eq!(
            world.vault_key_id(),
            new_id,
            "the launch rotated the vault key: {events:?}"
        );
        assert_eq!(world.last_signer(), new_id);
        let signers = ec2.signers();
        assert_eq!(signers.len(), 1);
        assert_eq!(
            signers[0].as_ref().unwrap(),
            &world.sts.issued()[0].access_key_id,
            "EC2 is signed with the session minted from the new key"
        );
        assert!(
            position(&events, &format!("iam:DeleteAccessKey:{OLD_KEY_ID}"))
                < events.iter().position(|e| e.starts_with("ec2:")).unwrap()
        );
        log.line("launch path: ok");
    }
}
