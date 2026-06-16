// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM enrollment service (Milestone M13).
//!
//! Implements the server-side endpoints that the in-VM enrollment-daemon
//! POSTs to during Phase-2 redemption, per
//! `specs/Public/Executor-Enrollment.md §3.7` and
//! `specs/Public/Cloud-VM-Bootstrap-Wire.md §§2,5`:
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
//! are RSA-signed leaf X.509 certs issued in-process by a CA keypair
//! the service holds. See the per-module docs for the wire shapes and
//! the verification contract for each method.

pub mod iid;
pub mod pickup;
pub mod svid;
pub mod tokens;

use std::sync::Arc;

use ah_local_db::Database;

use self::iid::{AwsIidVerifier, GenericIidVerifier};
use self::svid::SvidIssuer;
use self::tokens::BootstrapTokenIssuer;

/// Default TTL applied to issued SVID leaf certs (1 hour, matching the
/// "≤ 1h" budget the verification test asserts on).
pub const DEFAULT_SVID_TTL_SECS: i64 = 3600;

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
    /// Issued-SVID TTL in seconds.
    pub svid_ttl_secs: i64,
}

/// In-memory projection of one `issued_svids` row. Used by the
/// `mTLS-with-existing-SVID` rotation path. As of M14 the authoritative
/// store lives in SQLite (see `ah_local_db::IssuedSvidStore`); this
/// struct stays for the rotation API's return shape.
#[derive(Clone, Debug)]
pub struct IssuedSvidRecord {
    pub vm_id: String,
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub spiffe_id: String,
    pub issued_at_unix: i64,
    pub revoked: bool,
}

impl EnrollmentService {
    /// Build a fresh service with all subcomponents generated from a
    /// random seed. Intended for tests and for default (non-configured)
    /// production startup. A future milestone will load the CA + token
    /// secret from disk per `ServerConfig`.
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
            svid_ttl_secs: DEFAULT_SVID_TTL_SECS,
        }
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

    /// Construct a `spiffe://<trust_domain>/ah/executor/<vm_id>` URI
    /// for a freshly enrolled executor.
    pub fn spiffe_id_for_vm(&self, vm_id: &str) -> String {
        format!("spiffe://{}/ah/executor/{}", self.trust_domain, vm_id)
    }
}
