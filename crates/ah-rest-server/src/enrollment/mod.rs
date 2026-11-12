// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM enrollment service (Milestone M13).
//!
//! Implements the server-side endpoints that the in-VM enrollment-daemon
//! POSTs to during Phase-2 redemption, per
//! `specs/Executor-Enrollment.md §3.7` and
//! `specs/Cloud-VM-Bootstrap-Wire.md §§2,5`:
//!
//! - `POST /api/v1/executors/enroll` — accepts a `jwt_token` bootstrap
//!   proof, an `iid_aws` instance-identity-document proof, or an mTLS
//!   "rotate my SVID" probe (handled implicitly by the
//!   client-cert-verifier path).
//!
//! - `POST /api/v1/executors/bootstrap-pickup/{vm_id}` — second-stage
//!   fetch for payloads above the cloud's first-boot user-data ceiling.
//!
//! The signing identity is held in [`EnrollmentService`]; tokens are
//! HS256-signed (symmetric — same server mints and validates), SVIDs
//! are leaf X.509 certs issued by a CA keypair the service holds. Hosted
//! deployments load replica-stable CA material and derive a dedicated token
//! key from the hosted JWT secret; local/test deployments use ephemeral
//! identity. See the per-module docs for each verification contract.

pub mod account_limits;
pub mod iid;
pub mod managed;
pub mod persistent;
pub mod pickup;
pub mod svid;
pub mod tokens;

use std::sync::Arc;

use ah_local_db::Database;
use anyhow::Context;
use sha2::{Digest, Sha256};

use self::iid::{AwsIidVerifier, GenericIidVerifier};
use self::svid::SvidIssuer;
use self::tokens::BootstrapTokenIssuer;

pub use self::managed::ManagedHostTokenMinter;

/// Default TTL applied to minted bootstrap tokens.
///
/// The spec caps these at 15 minutes (Executor-Enrollment.md §3.7); we
/// use a slightly tighter 10 minutes by default to leave headroom for
/// clock skew between provisioner and server.
pub const DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS: i64 = 10 * 60;

/// Default TTL applied to minted pickup tokens (5 minutes per
/// Cloud-VM-Bootstrap-Wire.md §5).
pub const DEFAULT_PICKUP_TOKEN_TTL_SECS: i64 = 5 * 60;

/// All M13 server-side enrollment state.
///
/// Held inside an `Arc` on the AppState so handlers can clone the
/// reference cheaply. Internally each subordinate (`token_issuer`,
/// `svid_issuer`, `aws_iid_verifier`) is independently `Arc`-shared
/// so tests can swap one out without rebuilding the whole service.
#[derive(Clone)]
pub struct EnrollmentService {
    pub token_issuer: Arc<BootstrapTokenIssuer>,
    pub svid_issuer: Arc<SvidIssuer>,
    pub aws_iid_verifier: Arc<AwsIidVerifier>,
    /// GCP IID verifier (SC13).
    pub gcp_iid_verifier: Arc<GenericIidVerifier>,
    /// Azure IID verifier (SC13).
    pub azure_iid_verifier: Arc<GenericIidVerifier>,
    /// OCI instance-principal verifier (SC29 AF 4.1).
    pub oci_iid_verifier: Arc<GenericIidVerifier>,
    /// Kubernetes projected-service-account-token verifier (SC29 AF 4.1).
    pub k8s_token_verifier: Arc<GenericIidVerifier>,
    /// Nomad workload-identity verifier (SC29 AF 4.1).
    pub nomad_workload_verifier: Arc<GenericIidVerifier>,
    pub db: Arc<Database>,
    /// SPIFFE trust domain to use when constructing leaf SVID
    /// SAN URIs (e.g. `"example.org"` →
    /// `spiffe://example.org/ah/executor/<vm_id>`).
    pub trust_domain: String,
    /// How long an issued SVID lives, in seconds; `None` (the default) issues
    /// SVIDs that do not expire (`specs/Identity-Lifetimes.md`, operator
    /// decision 2026-11-10). Revocation ends an identity either way. Set from
    /// `platform.executor_svid_lifetime_secs`
    /// ([`Self::with_svid_lifetime_secs`]).
    pub svid_lifetime_secs: Option<i64>,
}

/// In-memory projection of one `issued_svids` row. Used by the
/// `mTLS-with-existing-SVID` rotation path. As of M14 the authoritative
/// store lives in SQLite (see `ah_local_db::IssuedSvidStore`); this
/// struct stays for the rotation API's return shape.
#[derive(Clone, Debug)]
pub struct IssuedSvidRecord {
    pub vm_id: String,
    pub org_id: String,
    pub project_id: Option<String>,
    pub spiffe_id: String,
    pub issued_at_unix: i64,
    pub revoked: bool,
}

impl EnrollmentService {
    /// Build a fresh service with all subcomponents generated from a random
    /// seed. Intended only for tests and local/single-user startup. Real hosted
    /// startup uses [`Self::new_for_hosted`] and fails closed when its shared
    /// identity configuration is absent or partial.
    pub fn new_for_tests(db: Arc<Database>) -> Self {
        Self {
            token_issuer: Arc::new(BootstrapTokenIssuer::new_ephemeral()),
            svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca("AH Enrollment Test CA")),
            aws_iid_verifier: Arc::new(AwsIidVerifier::new()),
            gcp_iid_verifier: Arc::new(GenericIidVerifier::new()),
            azure_iid_verifier: Arc::new(GenericIidVerifier::new()),
            oci_iid_verifier: Arc::new(GenericIidVerifier::new()),
            k8s_token_verifier: Arc::new(GenericIidVerifier::new()),
            nomad_workload_verifier: Arc::new(GenericIidVerifier::new()),
            db,
            trust_domain: "ah.local".to_string(),
            svid_lifetime_secs: None,
        }
    }

    /// Build the real-hosted enrollment service from deployment-managed,
    /// replica-stable identity material.
    ///
    /// The bootstrap-token key is domain-separated from the already-required
    /// hosted JWT secret. This keeps it stable across HTTP replicas without
    /// introducing another long-lived secret, while ensuring an enrollment
    /// token cannot be verified as an application JWT (or vice versa). The
    /// SVID CA is loaded from operator-managed PEM material shared by every
    /// enrollment replica and trusted by the separate executor-gateway pool.
    pub fn new_for_hosted(
        db: Arc<Database>,
        hosted_jwt_secret: &[u8],
        ca_cert_pem: &str,
        ca_key_pem: &str,
        trust_domain: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let trust_domain = trust_domain.into();
        anyhow::ensure!(
            !hosted_jwt_secret.is_empty(),
            "hosted JWT secret must not be empty"
        );
        anyhow::ensure!(
            !trust_domain.trim().is_empty(),
            "executor trust domain must not be empty"
        );

        let mut hasher = Sha256::new();
        hasher.update(b"agent-harbor/hosted-executor-bootstrap-token/v1\0");
        hasher.update(hosted_jwt_secret);
        let token_secret = hasher.finalize().to_vec();
        let svid_issuer = SvidIssuer::from_pem_materials(ca_cert_pem, ca_key_pem)
            .context("load hosted executor SVID CA")?;

        Ok(Self {
            token_issuer: Arc::new(BootstrapTokenIssuer::with_secret(token_secret)),
            svid_issuer: Arc::new(svid_issuer),
            aws_iid_verifier: Arc::new(AwsIidVerifier::new()),
            gcp_iid_verifier: Arc::new(GenericIidVerifier::new()),
            azure_iid_verifier: Arc::new(GenericIidVerifier::new()),
            oci_iid_verifier: Arc::new(GenericIidVerifier::new()),
            k8s_token_verifier: Arc::new(GenericIidVerifier::new()),
            nomad_workload_verifier: Arc::new(GenericIidVerifier::new()),
            db,
            trust_domain,
            svid_lifetime_secs: None,
        })
    }

    /// Replace the in-process [`SvidIssuer`] with a caller-provided
    /// instance.
    ///
    /// SC2 wires this in `ah server start` so the REST stack and the
    /// fleet QUIC service share the same in-process CA: any leaf SVID
    /// minted by `POST /api/v1/executors/enroll` can then be validated
    /// over QUIC against a trust bundle rooted at the same CA.
    ///
    /// The `new_for_tests` constructor seeds a fresh ephemeral CA; this
    /// method lets the daemon runtime swap in a shared CA before
    /// handing the service to [`crate::state::AppState`].
    pub fn with_svid_issuer(mut self, svid_issuer: Arc<SvidIssuer>) -> Self {
        self.svid_issuer = svid_issuer;
        self
    }

    /// Give issued SVIDs a lifetime of `lifetime_secs` (`None`: they do not
    /// expire). See [`Self::svid_lifetime_secs`].
    pub fn with_svid_lifetime_secs(mut self, lifetime_secs: Option<i64>) -> Self {
        self.svid_lifetime_secs = lifetime_secs;
        self
    }

    /// Replace the bootstrap-token issuer with a caller-provided one.
    ///
    /// Self-Hosted-Fleet M3: `ah server start` installs an issuer keyed by
    /// the hub's persistent token-signing key
    /// ([`persistent::TokenSigningKey`]), so a token minted before a restart
    /// still redeems after it.
    pub fn with_token_issuer(mut self, token_issuer: Arc<BootstrapTokenIssuer>) -> Self {
        self.token_issuer = token_issuer;
        self
    }

    /// Construct a `spiffe://<trust_domain>/ah/executor/<vm_id>` URI
    /// for a freshly enrolled executor.
    pub fn spiffe_id_for_vm(&self, vm_id: &str) -> String {
        format!("spiffe://{}/ah/executor/{}", self.trust_domain, vm_id)
    }
}

#[cfg(test)]
mod hosted_tests {
    use super::tokens::BootstrapTokenScope;
    use super::*;

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn hosted_replicas_share_token_and_svid_trust_identity() {
        let db = Arc::new(Database::open_in_memory().await.expect("open db"));
        let donor = SvidIssuer::new_self_signed_ca("shared hosted ca");
        let (ca_cert, ca_key) = donor.pem_materials_for_test();

        let replica_a = EnrollmentService::new_for_hosted(
            db.clone(),
            b"shared-hosted-jwt-secret",
            &ca_cert,
            &ca_key,
            "exec.example.test",
        )
        .expect("replica a");
        let replica_b = EnrollmentService::new_for_hosted(
            db,
            b"shared-hosted-jwt-secret",
            &ca_cert,
            &ca_key,
            "exec.example.test",
        )
        .expect("replica b");

        let minted = replica_a
            .token_issuer
            .mint(BootstrapTokenScope {
                owner_user_id: None,
                vm_id: "executor-1".to_string(),
                org_id: "tenant-1".to_string(),
                team_id: None,
                project_id: None,
                feature_set_hint: Vec::new(),
                expires_at: None,
                session: None,
                managed: None,
            })
            .expect("mint token on replica a");
        let claims = replica_b
            .token_issuer
            .validate(&minted.token)
            .expect("validate token on replica b");
        assert_eq!(claims.vm_id, "executor-1");
        assert_eq!(claims.org_id, "tenant-1");

        let leaf_a = replica_a
            .svid_issuer
            .issue_leaf(&replica_a.spiffe_id_for_vm("executor-a"), &[], 60)
            .expect("issue on replica a");
        let leaf_b = replica_b
            .svid_issuer
            .issue_leaf(&replica_b.spiffe_id_for_vm("executor-b"), &[], 60)
            .expect("issue on replica b");
        use rustls_pemfile::certs;
        use x509_parser::prelude::*;

        // Reconstructing a self-signed ECDSA certificate from the same key can
        // produce a different signature, so full PEM equality is too strict.
        // The trust-root identity is the SubjectPublicKeyInfo.
        let ca_a = certs(&mut leaf_a.ca_cert_pem.as_bytes())
            .next()
            .expect("replica a CA PEM")
            .expect("decode replica a CA");
        let ca_b = certs(&mut leaf_b.ca_cert_pem.as_bytes())
            .next()
            .expect("replica b CA PEM")
            .expect("decode replica b CA");
        let (_, ca_a) = X509Certificate::from_der(ca_a.as_ref()).expect("parse replica a CA");
        let (_, ca_b) = X509Certificate::from_der(ca_b.as_ref()).expect("parse replica b CA");
        assert_eq!(
            ca_a.subject_pki.subject_public_key.data,
            ca_b.subject_pki.subject_public_key.data
        );
        assert_ne!(leaf_a.serial_hex, leaf_b.serial_hex);
    }
}
