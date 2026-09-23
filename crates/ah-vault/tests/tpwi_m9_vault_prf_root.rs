// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M9** — vault RP-ID separation and a non-replaceable PRF root.
//!
//! The three tests the milestone names. They are integration tests on purpose:
//! everything they touch has to be reachable through `ah_vault`'s **public**
//! surface, so "the PRF output alone unlocks nothing" is demonstrated against
//! the API an attacker would actually have, not against crate internals a unit
//! test can reach and a caller cannot.
//!
//! M9 corrects an invariant `Platform-Login-and-Credential-Sync` M5 shipped:
//! `RUK = HKDF(PRF_output, "AH/vault/passkey-prf/v1")` — one factor, under the
//! ordinary RP ID. See `crates/ah-vault/src/unlock/prf.rs` for the derivation
//! and `platform/specs/Third-Party-Web-Integration.md` lines 1615-1680 for the
//! rule.

use ah_vault::unlock::{
    AUTHORIZATION_RP_ID, AppBoundPrfGuarantee, CeremonyPurpose, ClientRoot, CredentialRegistry,
    CredentialRole, DeviceSecretRequest, LOCAL_DEVICE_SECRET_LEN, LocalDeviceSecretSource,
    PasskeyPrfBackend, PasskeyUnlockContext, PrfEvaluator, PrfOutput, PrfRequest,
    PrfUnlockDisposition, RegisteredCredential, RpId, UnlockMethod, VAULT_RP_ID,
    WEB_APPLICATION_HOSTS, WebOriginDeviceSecretSource, deliver_unlocked_key, generate_prf_salt,
    passkey_prf_disposition, release_local_device_secret, unwrap_umk_with_ruk, wrap_umk_under_ruk,
};
use ah_vault::{EmergencyKit, Vault, VaultError, generate_device, new_enrollment_request};
use ah_vault_crypto::SymmetricKey;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

// ---------------------------------------------------------------------------
// Doubles
// ---------------------------------------------------------------------------

/// A deterministic authenticator: `prf = SHA-256("m9" ‖ key ‖ rp_id ‖ cred ‖ salt)`.
///
/// It stamps outputs with the request's own provenance, as an honest
/// authenticator does. `raw()` exposes the same bytes so a test can hold
/// *exactly what an exfiltrating attacker would hold*.
struct Authenticator {
    key: [u8; 32],
}

impl Authenticator {
    fn new(key: u8) -> Self {
        Self { key: [key; 32] }
    }

    fn raw(&self, request: &PrfRequest) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"m9");
        h.update(self.key);
        h.update(request.rp_id.as_str().as_bytes());
        h.update(request.credential_id.as_bytes());
        h.update(request.salt);
        h.finalize().into()
    }
}

impl PrfEvaluator for Authenticator {
    fn evaluate_prf(&self, request: &PrfRequest) -> Result<PrfOutput, VaultError> {
        Ok(PrfOutput::new(
            request.rp_id.clone(),
            request.credential_id.clone(),
            request.purpose,
            Zeroizing::new(self.raw(request)),
        ))
    }
}

/// A `local_device_secret` source standing in for **M23**'s pinned native
/// verifier.
struct NativeRootSecret {
    byte: u8,
}

impl LocalDeviceSecretSource for NativeRootSecret {
    fn client_root(&self) -> ClientRoot {
        ClientRoot::PinnedNativeVerifier {
            measurement: "test:/nix/store/m9-ah-native".into(),
        }
    }
    fn release(
        &self,
        _request: &DeviceSecretRequest,
    ) -> Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>, VaultError> {
        let mut secret = [self.byte; LOCAL_DEVICE_SECRET_LEN];
        // Not a constant block: `release_local_device_secret` refuses those.
        secret[0] ^= 0x01;
        Ok(Zeroizing::new(secret))
    }
}

fn vault_credential(id: &str) -> RegisteredCredential {
    RegisteredCredential {
        role: CredentialRole::VaultUnlock,
        rp_id: RpId::vault(),
        credential_id: id.into(),
    }
}

fn authorization_credential(id: &str) -> RegisteredCredential {
    RegisteredCredential {
        role: CredentialRole::Authorization,
        rp_id: RpId::authorization(),
        credential_id: id.into(),
    }
}

// ===========================================================================
// t_vault_prf_unreachable_from_web_origins
// ===========================================================================

/// Hostile JS served from `vault.agent-harbor.com` **and** from every RP-valid
/// subdomain either fails at the browser boundary or proves the PRF output alone
/// unlocks nothing.
///
/// The spec is explicit that testing only `agent-harbor.com` /
/// `embed.agent-harbor.com` is insufficient, because the vault RP ID is itself
/// AH-served. So the test has two halves, matching the spec's two mechanisms:
///
/// **(a) The browser boundary.** For every web application host, the vault RP ID
/// is not a registrable domain suffix of that host's effective domain, so
/// `navigator.credentials.get({ rpId: "vault.agent-harbor.com" })` never reaches
/// an authenticator. That is modelled by [`RpId::is_assertable_from`], and the
/// sweep asserts the *fixture* is RP-valid too — an origin that could not assert
/// anything would make the negative vacuous.
///
/// **(b) The second factor.** `vault.agent-harbor.com` *is* RP-valid for the
/// vault credential, so the browser lets it through and the boundary is not
/// where the defence is. The test therefore hands hostile code the real PRF
/// output — the exact bytes it would exfiltrate — and shows the vault does not
/// open, because `local_device_secret` is not released to any HTTPS web origin.
#[test]
fn t_vault_prf_unreachable_from_web_origins() {
    let vault_rp = RpId::vault();

    // ---- (a) every RP-valid web origin fails at the browser boundary --------
    let mut boundary_rows = 0usize;
    for host in WEB_APPLICATION_HOSTS {
        assert!(
            !vault_rp.is_assertable_from(host),
            "a get() from {host} must not be able to claim RP ID {VAULT_RP_ID}"
        );
        // Fixture sanity: the host really is under the authorization RP ID, so
        // the negative above is a *refusal*, not an artefact of a bogus origin.
        assert!(
            RpId::authorization().is_assertable_from(host),
            "{host} must be a real RP-valid web origin for this sweep to mean anything"
        );
        let err = vault_rp.require_assertable_from(host).expect_err("must refuse");
        assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");
        boundary_rows += 1;
    }
    assert_eq!(
        boundary_rows,
        WEB_APPLICATION_HOSTS.len(),
        "the boundary sweep must have visited every web host"
    );
    assert!(
        boundary_rows >= 3
            && WEB_APPLICATION_HOSTS.contains(&"agent-harbor.com")
            && WEB_APPLICATION_HOSTS.contains(&"embed.agent-harbor.com"),
        "the corpus must at least contain the two origins the spec names"
    );

    // ---- (b) the vault origin passes the boundary, and still unlocks nothing -
    assert!(
        vault_rp.is_assertable_from(VAULT_RP_ID),
        "the vault origin IS RP-valid for its own credential; this is the case (a) cannot cover"
    );

    // Build a real vault whose passkey path is enrolled from a non-replaceable
    // root, and seal a secret in it.
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials");
    let mut vault = Vault::open(&creds);
    vault
        .create_first_device("m9-web-origin-pass", "laptop")
        .expect("create first device");
    vault
        .seal_registry_credential("work", "codex", b"{\"token\":\"secret\"}")
        .expect("seal");

    let authenticator = Authenticator::new(0x11);
    let native = NativeRootSecret { byte: 0x22 };
    let credential = vault_credential("cred-vault");
    let honest = PasskeyUnlockContext {
        evaluator: &authenticator,
        device_secret: &native,
        credential: credential.clone(),
    };
    vault.enroll_passkey(&honest).expect("enroll two-factor passkey");
    vault.lock();

    // The hostile page holds the *actual* PRF bytes. This is the strongest form
    // of the attacker's position: not "it cannot get the PRF", but "it has it".
    let salt = generate_prf_salt();
    let exfiltrated = authenticator.raw(&PrfRequest::vault_unlock("cred-vault", salt));
    assert_ne!(
        exfiltrated, [0u8; 32],
        "the fixture must be real PRF output"
    );

    // There is no public API that turns PRF bytes into a RUK. The only entry
    // point is the backend, and it requires a device-secret source. Handing it a
    // web origin — including the vault RP ID itself — refuses.
    let mut web_rows = 0usize;
    for host in WEB_APPLICATION_HOSTS.iter().chain([&VAULT_RP_ID]) {
        let origin = format!("https://{host}");
        let hostile_source = WebOriginDeviceSecretSource::new(origin.clone());

        // The backend refuses at derivation.
        let err = PasskeyPrfBackend::new(
            &authenticator,
            &hostile_source,
            "vault-1",
            credential.clone(),
            salt,
        )
        .expect("the backend builds; the refusal is at derivation, not construction")
        .root_unlock_key()
        .expect_err("web-origin code must not derive a RUK");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "{origin}: got {err:?}"
        );

        // The seam refuses directly, too.
        let err = release_local_device_secret(
            &hostile_source,
            &DeviceSecretRequest::for_vault_unlock("vault-1", "cred-vault"),
        )
        .expect_err("no web origin gets local_device_secret");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "{origin}: got {err:?}"
        );

        // And the whole vault facade refuses.
        let hostile_ctx = PasskeyUnlockContext {
            evaluator: &authenticator,
            device_secret: &hostile_source,
            credential: credential.clone(),
        };
        let err = vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&hostile_ctx))
            .expect_err("the vault must not open for web-origin code");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "{origin}: got {err:?}"
        );
        assert!(!vault.is_unlocked(), "{origin}: the vault stayed locked");
        web_rows += 1;
    }
    assert_eq!(
        web_rows,
        WEB_APPLICATION_HOSTS.len() + 1,
        "every web host PLUS the vault origin must have been exercised"
    );

    // Positive control: the same authenticator from the non-replaceable root
    // still unlocks, and the sealed secret opens. Without this, every assertion
    // above would also pass if unlock were simply broken.
    vault
        .unlock_with_method(UnlockMethod::Passkey, Some(&honest))
        .expect("the pinned native root unlocks");
    assert_eq!(
        vault.open_object(&ah_vault::object_id("work", "codex")).expect("open"),
        b"{\"token\":\"secret\"}"
    );

    // Finally: the post-unlock half. A vault that declares a web origin as its
    // post-unlock root cannot cache a session at all, by any path.
    let mut gated = Vault::open(&creds)
        .with_post_unlock_root(ClientRoot::web_origin(format!("https://{VAULT_RP_ID}")));
    let err = gated
        .unlock("m9-web-origin-pass")
        .expect_err("replaceable post-unlock handler must not receive the UMK");
    assert!(
        matches!(err, VaultError::ReplaceableClientRoot(_)),
        "got {err:?}"
    );
    assert!(!gated.is_unlocked());

    // Positive control for the gate: a non-replaceable declared root unlocks.
    let mut ok = Vault::open(&creds).with_post_unlock_root(ClientRoot::PinnedNativeVerifier {
        measurement: "test:/nix/store/m9-ah-native".into(),
    });
    ok.unlock("m9-web-origin-pass")
        .expect("a non-replaceable post-unlock root is permitted");
    assert!(ok.is_unlocked());
}

// ===========================================================================
// t_vault_unlock_never_reads_client_extension_results (the vault-side companion)
// ===========================================================================

/// The vault-side companion to the milestone's named
/// `t_prf_extension_check_reads_authenticator_data`, which lives in
/// `platform/crates/ah-platform-api/tests/tpwi_m9_prf_extension.rs` because that
/// is where the server-side assertion verifier and the `authenticatorData`
/// parser are. Named differently on purpose: two tests with one name across two
/// workspaces make `just test-rust-single <name>` ambiguous.
///
/// What this half asserts is the property the *vault* depends on: the vault's
/// own unlock path never consults a client-reported extension object at all,
/// and there is no API through which a caller could supply one.
///
/// It is stated as a structural fact rather than a behaviour, because the
/// strongest form of "the server does not trust the forgeable object" is that
/// the object has no way in.
#[test]
fn t_vault_unlock_never_reads_client_extension_results() {
    // The whole vault unlock input surface, enumerated: a PRF request carries an
    // RP ID, a credential id, a salt and a purpose. There is no
    // `client_extension_results` member, and no constructor takes one.
    let salt = [9u8; 32];
    let request = PrfRequest::vault_unlock("cred-vault", salt);
    assert_eq!(request.rp_id, RpId::vault());
    assert_eq!(request.credential_id, "cred-vault");
    assert_eq!(request.purpose, CeremonyPurpose::VaultUnlock);
    assert_eq!(request.salt, salt);

    // A `PrfOutput`'s provenance is the *evaluator's* report of what the
    // authenticator actually did, and the vault re-checks it. A browser-side
    // claim cannot substitute for it: an output that says "authorization" is
    // refused even when the caller asked for "vault-unlock", which is the shape
    // a forged `clientExtensionResults` would take if one could be supplied.
    let forged = PrfOutput::new(
        RpId::authorization(),
        "cred-vault",
        CeremonyPurpose::Authorization,
        Zeroizing::new([0xFF; 32]),
    );
    let err = forged
        .require_matches(&request)
        .expect_err("material from another ceremony must be refused");
    assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");

    // "Stripped": an output that claims the *right* purpose but comes from the
    // wrong credential — the equivalent of deleting the `prf` property and
    // presenting the assertion as if no extension had been used.
    let stripped = PrfOutput::new(
        RpId::vault(),
        "some-other-credential",
        CeremonyPurpose::VaultUnlock,
        Zeroizing::new([0xFF; 32]),
    );
    let err = stripped
        .require_matches(&request)
        .expect_err("a swapped credential must be refused");
    assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");
    assert!(
        err.to_string().contains("some-other-credential"),
        "got: {err}"
    );

    // Positive control: the honest answer is accepted, so the refusals above are
    // selective rather than blanket.
    PrfOutput::new(
        RpId::vault(),
        "cred-vault",
        CeremonyPurpose::VaultUnlock,
        Zeroizing::new([0xFF; 32]),
    )
    .require_matches(&request)
    .expect("the matching output is accepted");

    // The cross-repo constant agreement the vault rule depends on. The platform
    // crate pins `AUTHORIZATION_RP_ID = agent-harbor.com` and
    // `VAULT_RP_ID_HOST = vault.agent-harbor.com`; the vault must agree, or the
    // two halves of the separation are separating different things.
    assert_eq!(AUTHORIZATION_RP_ID, "agent-harbor.com");
    assert_eq!(VAULT_RP_ID, "vault.agent-harbor.com");
    assert_ne!(AUTHORIZATION_RP_ID, VAULT_RP_ID);
}

// ===========================================================================
// t_no_unlock_derivable_from_authorization_flow
// ===========================================================================

/// No usable unlock is derivable from any authorization flow, and authorize-site
/// and unlock-credential remain separately consented with distinct gestures.
///
/// Three independent mechanisms have to hold, and each is asserted separately so
/// removing one is a failure rather than a redundancy:
///
/// 1. **Two credentials.** The registry refuses one credential id in both roles,
///    so there is no single passkey whose one user gesture could serve both.
/// 2. **RP-ID scoping.** The authorization credential's RP ID cannot reach the
///    vault credential, in either direction that matters.
/// 3. **Provenance.** Even holding authorization-ceremony PRF output, no
///    derivation accepts it.
#[test]
fn t_no_unlock_derivable_from_authorization_flow() {
    // ---- 1. two passkeys, two gestures --------------------------------------
    let mut registry = CredentialRegistry::new();
    registry
        .register(vault_credential("cred-vault"))
        .expect("vault credential registers");
    registry
        .register(authorization_credential("cred-authz"))
        .expect("authorization credential registers");
    assert_eq!(registry.len(), 2, "two passkeys, not one with two uses");
    assert_eq!(
        registry.for_role(CredentialRole::VaultUnlock).len(),
        1,
        "exactly one vault-unlock credential"
    );
    assert_eq!(
        registry.for_role(CredentialRole::Authorization).len(),
        1,
        "exactly one authorization credential"
    );
    assert_ne!(
        registry.for_role(CredentialRole::VaultUnlock)[0].credential_id,
        registry.for_role(CredentialRole::Authorization)[0].credential_id,
        "the two roles must not share a credential id — one credential is one gesture"
    );

    // Registering the authorization credential id for the vault role is the
    // "one passkey, two uses" model, and is refused.
    let err = registry
        .register(RegisteredCredential {
            role: CredentialRole::VaultUnlock,
            rp_id: RpId::vault(),
            credential_id: "cred-authz".into(),
        })
        .expect_err("a shared credential must be refused");
    assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");
    assert!(
        err.to_string().contains("two separate credentials"),
        "got: {err}"
    );

    // ---- 2. RP-ID scoping ---------------------------------------------------
    // The authorization ceremony runs on the web application origins, and none
    // of them can claim the vault RP ID.
    for host in WEB_APPLICATION_HOSTS {
        assert!(!RpId::vault().is_assertable_from(host), "{host}");
    }
    // The role→RP-ID mapping is pinned, so the two roles cannot be collapsed by
    // quietly pointing them at the same RP.
    assert_eq!(CredentialRole::VaultUnlock.rp_id().as_str(), VAULT_RP_ID);
    assert_eq!(
        CredentialRole::Authorization.rp_id().as_str(),
        AUTHORIZATION_RP_ID
    );
    assert_ne!(
        CredentialRole::VaultUnlock.rp_id(),
        CredentialRole::Authorization.rp_id()
    );

    // ---- 3. provenance: holding authorization PRF output buys nothing -------
    let authenticator = Authenticator::new(0x33);
    let native = NativeRootSecret { byte: 0x44 };
    let salt = generate_prf_salt();

    // What a compromised consent page would come away with from a Transport-B
    // authorization ceremony that also asked for `prf`.
    let authz_request = PrfRequest::authorization("cred-authz", salt);
    let harvested = authenticator
        .evaluate_prf(&authz_request)
        .expect("the authorization ceremony evaluates");
    assert_eq!(harvested.purpose(), CeremonyPurpose::Authorization);
    assert_eq!(harvested.rp_id().as_str(), AUTHORIZATION_RP_ID);

    // It does not satisfy a vault-unlock request.
    let vault_request = PrfRequest::vault_unlock("cred-vault", salt);
    let err = harvested
        .require_matches(&vault_request)
        .expect_err("authorization-flow PRF output must not satisfy a vault request");
    assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");

    // The legacy single-factor derivation — the weakest path that still exists —
    // refuses it too, so being stuck on the old derivation is not a way in.
    let err = ah_vault::unlock::legacy_single_factor_root_unlock_key(&harvested, &salt)
        .expect_err("even the legacy path refuses authorization-flow output");
    assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");

    // And the second factor is never released for a non-vault RP ID, so even a
    // native root cannot combine authorization material into a vault RUK.
    let err = release_local_device_secret(
        &native,
        &DeviceSecretRequest {
            vault_id: "vault-1".into(),
            rp_id: RpId::authorization(),
            credential_id: "cred-authz".into(),
        },
    )
    .expect_err("no local_device_secret for the authorization RP ID");
    assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");

    // The backend cannot even be constructed around the authorization
    // credential.
    let err = PasskeyPrfBackend::new(
        &authenticator,
        &native,
        "vault-1",
        authorization_credential("cred-authz"),
        salt,
    )
    .err()
    .expect("the authorization credential cannot back a vault unlock");
    assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");

    // Positive control: the vault credential *does* derive a RUK, and that RUK
    // unwraps a UMK wrapped under it. Every refusal above is therefore a
    // refusal, not a derivation that is simply broken.
    let umk = SymmetricKey::generate();
    let ruk = PasskeyPrfBackend::new(
        &authenticator,
        &native,
        "vault-1",
        vault_credential("cred-vault"),
        salt,
    )
    .expect("vault credential")
    .root_unlock_key()
    .expect("derives");
    let wrapped = wrap_umk_under_ruk(&ruk, &umk).expect("wrap");
    assert_eq!(
        unwrap_umk_with_ruk(&ruk, &wrapped).expect("unwrap").as_bytes(),
        umk.as_bytes()
    );
}

// ===========================================================================
// t_post_unlock_gate_covers_every_path_that_unlocks (deliverable 5)
// ===========================================================================

/// A fully-provisioned vault: every unlock backend enrolled, an Emergency Kit
/// exported, and a second device on the roster so the rotation path is
/// reachable.
///
/// One per gate row, because two of the rows (UMK rotation) mutate state the
/// others depend on, and a sweep whose rows silently interfere is a sweep whose
/// later rows prove nothing.
struct Provisioned {
    /// Held so the directory outlives the vault.
    _dir: tempfile::TempDir,
    credentials: std::path::PathBuf,
    kit: EmergencyKit,
    second_device_id: String,
}

const GATE_PASSPHRASE: &str = "m9-post-unlock-gate-pass";

fn provision(authenticator: &Authenticator, native: &NativeRootSecret) -> Provisioned {
    let dir = tempfile::tempdir().expect("tempdir");
    let credentials = dir.path().join("credentials");
    let mut vault = Vault::open(&credentials);
    vault
        .create_first_device(GATE_PASSPHRASE, "laptop")
        .expect("create first device");
    vault.enroll_os_keychain().expect("enroll os keychain");
    vault
        .enroll_passkey(&PasskeyUnlockContext {
            evaluator: authenticator,
            device_secret: native,
            credential: vault_credential("cred-vault"),
        })
        .expect("enroll two-factor passkey");
    let kit = vault.recovery_export().expect("export the Emergency Kit");

    // A second device, so `revoke_device_with_passphrase` (the UMK-rotation
    // path) is reachable — it refuses to revoke the last device.
    let gen2 = generate_device();
    let request = new_enrollment_request(&gen2, "workstation");
    let fingerprint = request.computed_fingerprint();
    vault.approve_enrollment(&request, &fingerprint).expect("approve device 2");

    Provisioned {
        _dir: dir,
        credentials,
        kit,
        second_device_id: gen2.id,
    }
}

/// **Deliverable 5, swept.** *Every* path that produces an unlocked session
/// routes through `Vault::store_unlocked` and is therefore gated on the
/// post-unlock client root — not just the passkey path, and not just the
/// passphrase path.
///
/// # Why a sweep and not one case
///
/// The milestone's claim is a universal — "a gate that covered only the passkey
/// path would be no gate at all" — and the M9 census recorded it as asserted on
/// the **passphrase path only**, which is one row of seven. A claim about every
/// path, evidenced by one path, is the "is the value actually asserted?" shape
/// the census exists to find; the fix is to assert the universal.
///
/// Each row asserts three things, and each row has a **positive control** under
/// a non-replaceable root — otherwise a gate that refused unconditionally would
/// pass every negative here:
///
/// 1. the refusal is [`VaultError::ReplaceableClientRoot`];
/// 2. its text names the shared `POST_UNLOCK_OPERATION` label, so the facade and
///    the public [`deliver_unlocked_key`] cannot describe the same refusal
///    differently;
/// 3. no session was cached.
///
/// # The one path that is not swept, stated plainly
///
/// `UnlockMethod::Tpm` shares a single `store_unlocked` call site with
/// `os-keychain` and `passkey` inside `Vault::unlock_with_method` — the same
/// line of code, reached after the method-specific RUK derivation. It is not
/// exercised here because deriving a TPM RUK needs the `tpm` feature and real
/// TPM hardware, and the derivation happens *before* the gate, so a host without
/// a TPM cannot reach it. The gate covering it is a consequence of the shared
/// call site, not of a test.
#[test]
fn t_post_unlock_gate_covers_every_path_that_unlocks() {
    ah_vault::unlock::install_mock_keystore();

    let authenticator = Authenticator::new(0x71);
    let native = NativeRootSecret { byte: 0x72 };
    let credential = vault_credential("cred-vault");
    let context = PasskeyUnlockContext {
        evaluator: &authenticator,
        device_secret: &native,
        credential: credential.clone(),
    };

    let replaceable = || ClientRoot::web_origin(format!("https://{VAULT_RP_ID}"));
    let trusted = || ClientRoot::PinnedNativeVerifier {
        measurement: "test:/nix/store/m9-ah-native".into(),
    };

    /// Assert one gated row: the refusal is the post-unlock gate's, and the
    /// session was not cached.
    fn refused(label: &str, outcome: Option<VaultError>, still_locked: bool) {
        let err = outcome
            .unwrap_or_else(|| panic!("{label}: a replaceable post-unlock root must refuse"));
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "{label}: got {err:?}"
        );
        assert!(
            err.to_string().contains("handling the unlocked User Master Key"),
            "{label}: the refusal must carry the shared POST_UNLOCK_OPERATION label, got: {err}"
        );
        assert!(still_locked, "{label}: no session may have been cached");
    }
    /// Discard the success value, so the rows read uniformly whatever their
    /// success type is (`()`, `EnrollmentUpload`, …).
    fn refusal<T>(outcome: Result<T, VaultError>) -> Option<VaultError> {
        outcome.err()
    }

    let mut rows: Vec<&'static str> = Vec::new();

    // ---- 1. Vault::create ---------------------------------------------------
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut gated =
            Vault::open(dir.path().join("credentials")).with_post_unlock_root(replaceable());
        let outcome = refusal(gated.create(GATE_PASSPHRASE));
        refused("Vault::create", outcome, !gated.is_unlocked());

        let dir = tempfile::tempdir().expect("tempdir");
        let mut ok = Vault::open(dir.path().join("credentials")).with_post_unlock_root(trusted());
        ok.create(GATE_PASSPHRASE).expect("a non-replaceable root may create");
        assert!(ok.is_unlocked(), "Vault::create: positive control");
        rows.push("Vault::create");
    }

    // ---- 2. Vault::create_first_device --------------------------------------
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut gated =
            Vault::open(dir.path().join("credentials")).with_post_unlock_root(replaceable());
        let outcome = refusal(gated.create_first_device(GATE_PASSPHRASE, "laptop"));
        refused("Vault::create_first_device", outcome, !gated.is_unlocked());

        let dir = tempfile::tempdir().expect("tempdir");
        let mut ok = Vault::open(dir.path().join("credentials")).with_post_unlock_root(trusted());
        ok.create_first_device(GATE_PASSPHRASE, "laptop")
            .expect("a non-replaceable root may create the first device");
        assert!(ok.is_unlocked(), "create_first_device: positive control");
        rows.push("Vault::create_first_device");
    }

    // ---- 3. Vault::unlock (the passphrase path) -----------------------------
    {
        let p = provision(&authenticator, &native);
        let mut gated = Vault::open(&p.credentials).with_post_unlock_root(replaceable());
        let outcome = refusal(gated.unlock(GATE_PASSPHRASE));
        refused("Vault::unlock (passphrase)", outcome, !gated.is_unlocked());

        let mut ok = Vault::open(&p.credentials).with_post_unlock_root(trusted());
        ok.unlock(GATE_PASSPHRASE).expect("passphrase unlock under a trusted root");
        assert!(ok.is_unlocked());
        rows.push("Vault::unlock (passphrase)");
    }

    // ---- 4. Vault::unlock_with_method(os-keychain) --------------------------
    {
        let p = provision(&authenticator, &native);
        let mut gated = Vault::open(&p.credentials).with_post_unlock_root(replaceable());
        let outcome = refusal(gated.unlock_with_method(UnlockMethod::OsKeychain, None));
        refused(
            "Vault::unlock_with_method(os-keychain)",
            outcome,
            !gated.is_unlocked(),
        );

        let mut ok = Vault::open(&p.credentials).with_post_unlock_root(trusted());
        ok.unlock_with_method(UnlockMethod::OsKeychain, None)
            .expect("keystore unlock under a trusted root");
        assert!(ok.is_unlocked());
        rows.push("Vault::unlock_with_method(os-keychain)");
    }

    // ---- 5. Vault::unlock_with_method(passkey) ------------------------------
    {
        let p = provision(&authenticator, &native);
        let mut gated = Vault::open(&p.credentials).with_post_unlock_root(replaceable());
        let outcome = refusal(gated.unlock_with_method(UnlockMethod::Passkey, Some(&context)));
        refused(
            "Vault::unlock_with_method(passkey)",
            outcome,
            !gated.is_unlocked(),
        );

        let mut ok = Vault::open(&p.credentials).with_post_unlock_root(trusted());
        ok.unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect("passkey unlock under a trusted root");
        assert!(ok.is_unlocked());
        rows.push("Vault::unlock_with_method(passkey)");
    }

    // ---- 6. Vault::unlock_with_recovery_key ---------------------------------
    {
        let p = provision(&authenticator, &native);
        let mut gated = Vault::open(&p.credentials).with_post_unlock_root(replaceable());
        let outcome = refusal(gated.unlock_with_recovery_key(&p.kit.recovery_key));
        refused(
            "Vault::unlock_with_recovery_key",
            outcome,
            !gated.is_unlocked(),
        );

        let mut ok = Vault::open(&p.credentials).with_post_unlock_root(trusted());
        ok.unlock_with_recovery_key(&p.kit.recovery_key)
            .expect("recovery-key unlock under a trusted root");
        assert!(ok.is_unlocked());
        rows.push("Vault::unlock_with_recovery_key");
    }

    // ---- 7. Vault::revoke_device_with_passphrase (the UMK rotation) ---------
    // This one reaches `store_unlocked` with a session *already* live, so the
    // gate is declared after the setup unlock — which is legitimate and is
    // exactly the shape a caller that learns its root late would have. The
    // "still locked" assertion is therefore not available here; the refusal is,
    // and the refusal is the gate.
    {
        let p = provision(&authenticator, &native);
        let mut setup = Vault::open(&p.credentials);
        setup.unlock(GATE_PASSPHRASE).expect("ungated setup unlock");
        let mut gated = setup.with_post_unlock_root(replaceable());
        let outcome =
            refusal(gated.revoke_device_with_passphrase(&p.second_device_id, GATE_PASSPHRASE));
        refused(
            "Vault::revoke_device_with_passphrase (UMK rotation)",
            outcome,
            true,
        );

        // Positive control on a *fresh* vault, because the refused attempt above
        // persisted the rotated roster before the gate fired.
        let p = provision(&authenticator, &native);
        let mut setup = Vault::open(&p.credentials);
        setup.unlock(GATE_PASSPHRASE).expect("ungated setup unlock");
        let mut ok = setup.with_post_unlock_root(trusted());
        ok.revoke_device_with_passphrase(&p.second_device_id, GATE_PASSPHRASE)
            .expect("UMK rotation under a trusted root");
        assert!(ok.is_unlocked());
        rows.push("Vault::revoke_device_with_passphrase (UMK rotation)");
    }

    // ---- The sweep's own row count ------------------------------------------
    // A sweep that silently visited fewer paths than it claims is the failure
    // mode this assertion exists for.
    assert_eq!(
        rows.len(),
        7,
        "every path that produces an unlocked session must be a row here, got {rows:?}"
    );
    assert_eq!(
        rows.iter().collect::<std::collections::BTreeSet<_>>().len(),
        7,
        "and no row may be counted twice"
    );
}

// ===========================================================================
// Deliverables 3 and 6 — the disposition and the migration path
// ===========================================================================

/// Deliverable 3: where neither the combiner nor a provably app-bound mechanism
/// can be guaranteed, passkey-PRF unlock is disabled for operator-private BYOS
/// and the caller is handed non-AH-replaceable alternatives.
#[test]
fn t_passkey_prf_disabled_where_no_non_replaceable_root_exists() {
    // Disabled: replaceable root, no documented app-binding.
    let d = passkey_prf_disposition(
        &ClientRoot::web_origin("https://vault.agent-harbor.com"),
        &AppBoundPrfGuarantee::None,
    );
    assert!(!d.may_claim_operator_private());
    let PrfUnlockDisposition::DisabledForOperatorPrivateByos {
        reason,
        alternatives,
    } = &d
    else {
        panic!("expected the disabled arm, got {d:?}");
    };
    assert!(reason.contains("PRF output alone"), "got: {reason}");
    assert!(
        alternatives.contains(&UnlockMethod::Password) && alternatives.contains(&UnlockMethod::Tpm),
        "passphrase+Secret Key and TPM/secure-enclave release must remain, got {alternatives:?}"
    );
    assert!(
        !alternatives.contains(&UnlockMethod::Passkey),
        "the disabled method must not be its own alternative"
    );

    // Enabled via the combiner.
    assert!(
        passkey_prf_disposition(
            &ClientRoot::PinnedNativeVerifier {
                measurement: "m".into()
            },
            &AppBoundPrfGuarantee::None,
        )
        .may_claim_operator_private(),
        "a non-replaceable root is sufficient on its own"
    );

    // Enabled via a documented app-bound mechanism even on a replaceable root.
    assert!(
        passkey_prf_disposition(
            &ClientRoot::web_origin("https://vault.agent-harbor.com"),
            &AppBoundPrfGuarantee::Documented {
                mechanism: "test-app-bound",
                citation: "test citation",
            },
        )
        .may_claim_operator_private(),
        "a documented app-bound PRF mechanism is the spec's second sufficient condition"
    );

    // The post-unlock gate, exercised through its own public entry point.
    let umk = SymmetricKey::generate();
    deliver_unlocked_key(
        &ClientRoot::OsBoundMeasuredClient {
            mechanism: "tpm2-policy-signed".into(),
        },
        umk.clone(),
    )
    .expect("a measured client may handle the key");
    assert!(
        deliver_unlocked_key(&ClientRoot::web_origin("https://agent-harbor.com"), umk).is_err(),
        "AH-served web code may not handle the unlocked key"
    );
}
